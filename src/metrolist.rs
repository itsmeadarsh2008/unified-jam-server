//! Metrolist (`/ws`) adapter: protobuf envelopes over one WebSocket.
//!
//! Metrolist clients negotiate capabilities first, then create, join or
//! reconnect to a room. The shared [`PartyState`] is the same room BitChord and
//! Mochy clients use, so a Metrolist listener sees (and can be seen by) every
//! other protocol. Wire rules follow the client codec and the upstream
//! `metroserver` reference implementation.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{header::ORIGIN, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::app::{plain_response, AppState};
use crate::clock;
use crate::codes;
use crate::config::Config;
use crate::hub::{Room, Shutdown};
use crate::party::{MemberSpec, Origin, Party, PartyState, Track};
use crate::pb::{self, ClientMessage, PlaybackAction, RoomState, TrackInfo, UserInfo};
use crate::sync;

pub const RECONNECT_GRACE_MS: i64 = 900_000;
pub const HOST_FAILOVER_MS: i64 = 30_000;
pub const EMPTY_ROOM_MS: i64 = 300_000;
pub const PENDING_JOIN_MS: i64 = 300_000;
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const PING_INTERVAL: Duration = Duration::from_secs(30);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_MESSAGES_PER_SECOND: usize = 60;
const DIRECT_CAPACITY: usize = 32;
const FANOUT_CAPACITY: usize = 64;
const DEFAULT_KICK_REASON: &str = "You have been kicked from the room";
const DEFAULT_JOIN_REJECTION: &str = "Join request rejected by host";
const ROOM_CLOSED_REASON: &str = "Room closed: nobody left can host it";
const MAX_USERNAME: usize = 50;
const MAX_TRACK_TITLE: usize = 200;
const MAX_TRACK_ID: usize = 200;
const MAX_DRIFT_SAMPLE_AGE_MS: i64 = 10_000;
const SYNC_RESPONSE_MS: i64 = 1_000;

const SERVER_FEATURES: [&str; 9] = [
    "request_id",
    "origin_tag",
    "drift_report",
    "desync_canary",
    "server_restarting",
    "suggestion_ack",
    "replace_queue",
    "host_sequence",
    "track_revision",
];

pub fn room_alias(code: &str) -> String {
    format!("{code}00")
}

// ---------------------------------------------------------------------------
// Conversions
// ---------------------------------------------------------------------------

pub fn track_info(track: &Track) -> TrackInfo {
    TrackInfo {
        id: track.video_id.clone(),
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: track.album.clone(),
        duration: track.duration_ms.unwrap_or(0),
        thumbnail: track.thumbnail_url.clone(),
        suggested_by: None,
    }
}

pub fn shared_track(info: &TrackInfo) -> Track {
    Track {
        video_id: info.id.clone(),
        title: info.title.clone(),
        artist: info.artist.clone(),
        thumbnail_url: info.thumbnail.clone(),
        duration_ms: (info.duration > 0).then_some(info.duration),
        album: info.album.clone(),
        ..Default::default()
    }
}

fn queue_info(tracks: &[Track]) -> Vec<TrackInfo> {
    tracks.iter().map(track_info).collect()
}

/// The queue Metrolist shows: everything after the current track.
pub fn upcoming(state: &PartyState) -> Vec<Track> {
    let index = state.playback.queue_index;
    if index >= 0 && (index as usize) < state.playback.queue.len() {
        state.playback.queue[index as usize + 1..].to_vec()
    } else {
        state.playback.queue.clone()
    }
}

fn set_upcoming(state: &mut PartyState, tracks: Vec<Track>) {
    let index = state.playback.queue_index;
    if index >= 0 && (index as usize) < state.playback.queue.len() {
        state.playback.queue.truncate(index as usize + 1);
        state.playback.queue.extend(tracks);
    } else {
        state.playback.queue = tracks;
        state.playback.queue_index = -1;
    }
    state.playback.queue_seq += 1;
}

pub fn live_position(state: &PartyState, at: i64) -> i64 {
    state.playback.position_at(at)
}

pub fn room_state(code: &str, state: &PartyState, now: i64) -> RoomState {
    RoomState {
        room_code: room_alias(code),
        host_id: state
            .host()
            .map(|m| m.member_id.clone())
            .unwrap_or_default(),
        users: state
            .ordered_members()
            .into_iter()
            .filter(|m| !m.pending)
            .map(|m| UserInfo {
                user_id: m.member_id.clone(),
                username: m.display_name.clone(),
                is_host: m.is_host,
                is_connected: m.connected && m.away_since_ms.is_none(),
            })
            .collect(),
        current_track: state.playback.track.as_ref().map(track_info),
        is_playing: state.playback.is_playing,
        position: live_position(state, now),
        last_update: now,
        volume: state.volume,
        queue: queue_info(&upcoming(state)),
        revision: state.metrolist_revision,
        queue_title: state.queue_title.clone(),
    }
}

pub fn state_hash(state: &PartyState) -> u64 {
    pb::state_hash(
        state.playback.track.as_ref().map(|t| t.video_id.as_str()),
        &upcoming(state)
            .iter()
            .map(|t| t.video_id.clone())
            .collect::<Vec<_>>(),
    )
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

pub fn envelope(kind: &str, payload: &[u8], request_id: u64) -> Bytes {
    match pb::encode_envelope(kind, payload, false, request_id) {
        Ok(bytes) => Bytes::from(bytes),
        Err(_) => Bytes::new(),
    }
}

fn broadcast(room: &Room, kind: &str, payload: &[u8]) {
    if !room.watched(Origin::Metrolist) {
        return;
    }
    let frame = envelope(kind, payload, 0);
    if !frame.is_empty() {
        room.broadcast_metrolist(frame);
    }
}

/// Record the current user list as already announced. Call after sending a
/// full room state or an explicit join/leave.
pub fn remember_users(state: &mut PartyState) {
    state.metrolist_known_users = state
        .ordered_members()
        .into_iter()
        .filter(|m| !m.pending)
        .map(|m| (m.member_id.clone(), m.display_name.clone()))
        .collect();
}

pub fn publish_sync_state(state: &mut PartyState, room: &Room, code: &str) {
    if !room.watched(Origin::Metrolist) {
        return;
    }
    let now = clock::now_ms();
    let snapshot = room_state(code, state, now);
    // The client's user list is only driven by user_joined/user_left, so
    // announcement of foreign members has to be synthesized here.
    let current: std::collections::HashMap<String, String> = snapshot
        .users
        .iter()
        .map(|u| (u.user_id.clone(), u.username.clone()))
        .collect();
    let known = std::mem::take(&mut state.metrolist_known_users);
    for (id, name) in &known {
        if !current.contains_key(id) {
            broadcast(room, pb::USER_LEFT, &pb::user_left(id, name));
        }
    }
    for (id, name) in &current {
        if !known.contains_key(id) {
            broadcast(room, pb::USER_JOINED, &pb::user_joined(id, name));
        }
    }
    state.metrolist_known_users = current;
    broadcast(room, pb::SYNC_STATE, &pb::sync_state(&snapshot));
}

pub fn publish_host_changed(room: &Room, new_host_id: &str, name: &str) {
    broadcast(room, pb::HOST_CHANGED, &pb::host_changed(new_host_id, name));
}

pub fn publish_user_joined(room: &Room, user_id: &str, username: &str) {
    broadcast(room, pb::USER_JOINED, &pb::user_joined(user_id, username));
}

pub fn publish_user_left(room: &Room, user_id: &str, username: &str) {
    broadcast(room, pb::USER_LEFT, &pb::user_left(user_id, username));
}

pub fn publish_user_reconnected(room: &Room, user_id: &str, username: &str) {
    broadcast(
        room,
        pb::USER_RECONNECTED,
        &pb::user_reconnected(user_id, username),
    );
}

pub fn publish_user_disconnected(room: &Room, user_id: &str, username: &str) {
    broadcast(
        room,
        pb::USER_DISCONNECTED,
        &pb::user_disconnected(user_id, username),
    );
}

/// Tell every connected Metrolist listener the room is over.
pub fn farewell(room: &Room, reason: &str) {
    broadcast(room, pb::KICKED, &pb::kicked(reason));
}

// ---------------------------------------------------------------------------
// Connection state
// ---------------------------------------------------------------------------

struct Metro {
    member_id: Option<String>,
    conn_id: Option<u64>,
    party: Option<Arc<Party>>,
    room: Option<Arc<Room>>,
    compress: bool,
    last_pong_seq: i64,
    last_sync_ms: i64,
    rate: VecDeque<i64>,
    direct_tx: mpsc::Sender<Bytes>,
    shutdown_tx: watch::Sender<Shutdown>,
}

impl Metro {
    fn new(direct_tx: mpsc::Sender<Bytes>, shutdown_tx: watch::Sender<Shutdown>) -> Self {
        Self {
            member_id: None,
            conn_id: None,
            party: None,
            room: None,
            compress: false,
            last_pong_seq: 0,
            last_sync_ms: 0,
            rate: VecDeque::new(),
            direct_tx,
            shutdown_tx,
        }
    }

    fn attached(&self) -> Option<(&Arc<Party>, &Arc<Room>, &str)> {
        match (&self.party, &self.room, &self.member_id) {
            (Some(party), Some(room), Some(member_id)) => Some((party, room, member_id)),
            _ => None,
        }
    }

    fn attach(&mut self, party: Arc<Party>, room: Arc<Room>, member_id: String, conn_id: u64) {
        self.party = Some(party);
        self.room = Some(room);
        self.member_id = Some(member_id);
        self.conn_id = Some(conn_id);
    }

    fn allow_rate(&mut self, now: i64) -> bool {
        while self.rate.front().is_some_and(|at| now - *at >= 1_000) {
            self.rate.pop_front();
        }
        self.rate.push_back(now);
        self.rate.len() <= MAX_MESSAGES_PER_SECOND
    }
}

type Reply = (String, Vec<u8>, u64);

/// What a handled message asks the socket to do.
enum MetroClose {
    Socket {
        code: u16,
        reason: String,
    },
    EndRoom {
        code: u16,
        reason: String,
        end: String,
    },
}

fn error_reply(code: &str, message: &str, request_id: u64) -> Reply {
    (pb::ERROR.to_string(), pb::error(code, message), request_id)
}

fn sanitize_username(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed.chars().take(MAX_USERNAME).collect()
}

fn sanitize_track_info(mut info: TrackInfo) -> Option<TrackInfo> {
    info.id = info.id.trim().chars().take(MAX_TRACK_ID).collect();
    info.title = info.title.trim().chars().take(MAX_TRACK_TITLE).collect();
    if info.id.is_empty() || info.title.is_empty() {
        return None;
    }
    info.artist = info.artist.trim().chars().take(MAX_TRACK_TITLE).collect();
    if let Some(album) = info.album.take() {
        let album = album.trim().to_string();
        info.album = (!album.is_empty()).then_some(album);
    }
    if let Some(thumb) = info.thumbnail.take() {
        let thumb = thumb.trim().to_string();
        info.thumbnail = (!thumb.is_empty()).then_some(thumb);
    }
    Some(info)
}

// ---------------------------------------------------------------------------
// In-room message handling
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn handle_room_message(
    state: &mut PartyState,
    room: &Room,
    config: &Config,
    party: &Party,
    metro: &mut Metro,
    member_id: String,
    message: ClientMessage,
    request_id: u64,
    now: i64,
    replies: &mut Vec<Reply>,
) -> Option<MetroClose> {
    let Some(member) = state.members.get(&member_id) else {
        replies.push(error_reply(
            "not_in_room",
            "You are not in a room",
            request_id,
        ));
        return None;
    };
    if member.pending {
        replies.push(error_reply(
            "join_pending",
            "Your join request is still pending",
            request_id,
        ));
        return None;
    }
    let is_host = member.is_host;
    let username = member.display_name.clone();
    let code = party.code().to_string();

    match message {
        ClientMessage::Ping(ping) => {
            let mut pong = pb::Pong {
                client_time: ping.client_time,
                server_receive_time: now,
                server_send_time: clock::now_ms(),
                sequence: ping.sequence,
                ..Default::default()
            };
            if ping.sequence <= metro.last_pong_seq {
                // Still answer, but never let an old sequence move the clock.
            } else {
                metro.last_pong_seq = ping.sequence;
            }
            if ping.has_position {
                if let Some(track) = &state.playback.track {
                    if ping.track_id.as_deref() == Some(track.video_id.as_str()) {
                        let captured = if ping.position_captured_at_server_time > 0 {
                            ping.position_captured_at_server_time
                        } else {
                            now
                        };
                        let age = now.saturating_sub(captured);
                        if captured >= state.playback.updated_at_ms
                            && (-MAX_DRIFT_SAMPLE_AGE_MS..=MAX_DRIFT_SAMPLE_AGE_MS).contains(&age)
                        {
                            pong.drift_valid = true;
                            pong.drift_ms = ping
                                .position
                                .wrapping_sub(playback_position_at(state, captured));
                        }
                    }
                }
            }
            if ping.has_state_hash && ping.state_hash as u64 != state_hash(state) {
                pong.state_mismatch = true;
            }
            replies.push((pb::PONG.to_string(), pong.encode(), request_id));
            if pong.state_mismatch && now - metro.last_sync_ms >= SYNC_RESPONSE_MS {
                metro.last_sync_ms = now;
                let snapshot = room_state(&code, state, clock::now_ms());
                replies.push((pb::SYNC_STATE.to_string(), pb::sync_state(&snapshot), 0));
            }
        }
        ClientMessage::RequestSync => {
            if now - metro.last_sync_ms < SYNC_RESPONSE_MS {
                replies.push(error_reply(
                    "sync_rate_limited",
                    "Retry after 1000 ms",
                    request_id,
                ));
            } else {
                metro.last_sync_ms = now;
                let snapshot = room_state(&code, state, clock::now_ms());
                replies.push((
                    pb::SYNC_STATE.to_string(),
                    pb::sync_state(&snapshot),
                    request_id,
                ));
            }
        }
        ClientMessage::PlaybackAction(action) => {
            if !state.may_control(&member_id) {
                replies.push(error_reply(
                    "not_host",
                    "Only the host can control playback",
                    request_id,
                ));
                return None;
            }
            if action.host_sequence > 0 && action.host_sequence <= state.metrolist_host_sequence {
                replies.push(error_reply(
                    "stale_action",
                    "Playback action is older than one already applied",
                    request_id,
                ));
                return None;
            }
            match apply_playback(state, &action, &member_id, &username, now, config) {
                Ok(Some(echo)) => {
                    if action.host_sequence > 0 {
                        state.metrolist_host_sequence = action.host_sequence;
                    }
                    state.touch();
                    broadcast(room, pb::SYNC_PLAYBACK, &echo.encode());
                    if action.action == "change_track" {
                        // Keep the Mochy timeline in step: a fresh revision is
                        // announced with `load`, and the barrier is open until
                        // the host starts it.
                        state.play_rev += 1;
                        state.waiting = true;
                        state.barrier_since_ms = Some(now);
                        state.barrier_ready.clear();
                        mochy::publish_playback(state, room);
                    } else {
                        mochy::publish_playback(state, room);
                    }
                    let queue_changed = matches!(
                        action.action.as_str(),
                        "change_track"
                            | "queue_add"
                            | "queue_remove"
                            | "queue_clear"
                            | "sync_queue"
                    );
                    // BitChord expects the queue before a state that points
                    // into it, so publish the queue first.
                    if queue_changed {
                        sync::queue_after(state, room, &code, Origin::Metrolist);
                    }
                    sync::playback_after(state, room, &code, Origin::Metrolist, queue_changed);
                }
                Ok(None) => {
                    mochy::publish_playback(state, room);
                    sync::playback_after(state, room, &code, Origin::Metrolist, false);
                }
                Err((code, message)) => replies.push(error_reply(&code, &message, request_id)),
            }
        }
        ClientMessage::BufferReady {
            track_id,
            track_revision,
        } => {
            if track_id.is_empty() {
                replies.push(error_reply(
                    "missing_track_id",
                    "Track ID is required",
                    request_id,
                ));
                return None;
            }
            let matches = state
                .playback
                .track
                .as_ref()
                .is_some_and(|t| t.video_id == track_id);
            // Only readiness for a revision the server has not reached yet is
            // stale; an older revision still names the same track.
            if !matches || track_revision > state.metrolist_revision {
                replies.push(error_reply(
                    "stale_track",
                    "Buffer readiness targets a stale track",
                    request_id,
                ));
                return None;
            }
            if !is_host {
                let mut payload = PlaybackAction {
                    action: "seek".into(),
                    track_id: Some(track_id.clone()),
                    position: live_position(state, now),
                    server_time: now,
                    revision: state.metrolist_revision,
                    ..Default::default()
                };
                room.send(
                    &member_id,
                    envelope(pb::SYNC_PLAYBACK, &payload.encode(), 0),
                );
                payload.action = if state.playback.is_playing {
                    "play".into()
                } else {
                    "pause".into()
                };
                room.send(
                    &member_id,
                    envelope(pb::SYNC_PLAYBACK, &payload.encode(), 0),
                );
            }
            if state.waiting {
                state.barrier_ready.insert(member_id.clone());
                mochy::check_barrier(state, room, &code, now);
            }
            replies.push((
                pb::BUFFER_COMPLETE.to_string(),
                pb::buffer_complete(&track_id),
                request_id,
            ));
        }
        ClientMessage::KickUser { user_id, reason } => {
            if !is_host {
                replies.push(error_reply(
                    "not_host",
                    "Only the host can kick users",
                    request_id,
                ));
                return None;
            }
            if user_id == member_id {
                replies.push(error_reply(
                    "cannot_kick_self",
                    "You cannot kick yourself",
                    request_id,
                ));
                return None;
            }
            let Some(target) = state
                .member_by_user_id(&user_id)
                .map(|m| (m.member_id.clone(), m.display_name.clone(), m.origin))
            else {
                replies.push(error_reply(
                    "user_not_found",
                    "User not found in room",
                    request_id,
                ));
                return None;
            };
            let reason = reason
                .filter(|r| !r.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_KICK_REASON.to_string());
            state.members.remove(&target.0);
            match target.2 {
                Origin::Metrolist => {
                    room.send(&target.0, envelope(pb::KICKED, &pb::kicked(&reason), 0));
                    room.close_with(&target.0, 1000, "kicked");
                }
                Origin::Mochy => {
                    room.send(&target.0, crate::mochy::bye_frame("kicked"));
                    room.close_with(&target.0, 4003, "kicked");
                }
                Origin::Bitchord => {
                    room.send(
                        &target.0,
                        crate::wire::bye_frame_bytes(
                            "kicked",
                            Some("The host removed you from this party."),
                        ),
                    );
                    room.close(&target.0);
                }
            }
            publish_user_left(room, &target.0, &target.1);
            remember_users(state);
            publish_sync_state(state, room, &code);
            sync::member_removed_after(state, room, &code, Origin::Metrolist);
        }
        ClientMessage::TransferHost { new_host_id } => {
            if !is_host {
                replies.push(error_reply(
                    "not_host",
                    "Only the host can transfer ownership",
                    request_id,
                ));
                return None;
            }
            if new_host_id == member_id {
                replies.push(error_reply(
                    "cannot_transfer_to_self",
                    "You are already the host",
                    request_id,
                ));
                return None;
            }
            let valid = state
                .members
                .get(&new_host_id)
                .is_some_and(|m| !m.pending && m.connected && m.can_host);
            if !valid {
                replies.push(error_reply(
                    "user_not_found",
                    "Target user not found in room",
                    request_id,
                ));
                return None;
            }
            if let Err(err) = state.set_host(&new_host_id) {
                replies.push(error_reply(err.code, &err.message, request_id));
                return None;
            }
            let name = state
                .members
                .get(&new_host_id)
                .map(|m| m.display_name.clone())
                .unwrap_or_default();
            publish_host_changed(room, &new_host_id, &name);
            sync::host_changed(state, room, &code, Origin::Metrolist);
        }
        ClientMessage::SuggestTrack { track_info } => {
            let Some(track) = sanitize_track_info(track_info) else {
                replies.push(error_reply(
                    "invalid_track_info",
                    "Track must have ID and title",
                    request_id,
                ));
                return None;
            };
            // A BitChord host has no suggestion screen; queue it for them.
            if state.host_origin() == Origin::Bitchord {
                sync::auto_queue(state, room, &code, shared_track(&track), config);
                replies.push((
                    pb::SUGGESTION_SUBMITTED.to_string(),
                    pb::suggestion_submitted(&codes::random_hex(8).unwrap_or_default(), &track),
                    request_id,
                ));
                return None;
            }
            let id = codes::random_hex(8).unwrap_or_default();
            state.suggestions.push(crate::party::Suggestion {
                id: id.clone(),
                track: shared_track(&track),
                by: member_id.clone(),
                by_name: username.clone(),
            });
            // Keep a Mochy host's suggestion list in step.
            crate::mochy::publish_suggestions(state, room);
            if state.host_origin() == Origin::Metrolist {
                if let Some(host) = state.host().map(|m| m.member_id.clone()) {
                    room.send(
                        &host,
                        envelope(
                            pb::SUGGESTION_RECEIVED,
                            &pb::suggestion_received(&id, &member_id, &username, &track),
                            0,
                        ),
                    );
                }
            }
            replies.push((
                pb::SUGGESTION_SUBMITTED.to_string(),
                pb::suggestion_submitted(&id, &track),
                request_id,
            ));
        }
        ClientMessage::ApproveSuggestion { suggestion_id } => {
            if !is_host {
                replies.push(error_reply(
                    "not_host",
                    "Only the host can approve suggestions",
                    request_id,
                ));
                return None;
            }
            let Some(index) = state.suggestions.iter().position(|s| s.id == suggestion_id) else {
                replies.push(error_reply(
                    "suggestion_not_found",
                    "Suggestion not found",
                    request_id,
                ));
                return None;
            };
            let suggestion = state.suggestions.remove(index);
            let info = track_info(&suggestion.track);
            let insert_at = if state.playback.queue_index >= 0 {
                (state.playback.queue_index as usize + 1).min(state.playback.queue.len())
            } else {
                state.playback.queue.len()
            };
            if state.playback.queue.len() < config.max_queue_length {
                state
                    .playback
                    .queue
                    .insert(insert_at, suggestion.track.clone());
                state.playback.queue_seq += 1;
            }
            broadcast(
                room,
                pb::SUGGESTION_APPROVED,
                &pb::suggestion_approved(&suggestion_id, &info),
            );
            crate::mochy::publish_suggestions(state, room);
            sync::queue_after(state, room, &code, Origin::Metrolist);
        }
        ClientMessage::RejectSuggestion {
            suggestion_id,
            reason,
        } => {
            if !is_host {
                replies.push(error_reply(
                    "not_host",
                    "Only the host can reject suggestions",
                    request_id,
                ));
                return None;
            }
            let before = state.suggestions.len();
            state.suggestions.retain(|s| s.id != suggestion_id);
            if state.suggestions.len() == before {
                replies.push(error_reply(
                    "suggestion_not_found",
                    "Suggestion not found",
                    request_id,
                ));
                return None;
            }
            broadcast(
                room,
                pb::SUGGESTION_REJECTED,
                &pb::suggestion_rejected(&suggestion_id, reason.as_deref()),
            );
            crate::mochy::publish_suggestions(state, room);
        }
        ClientMessage::ApproveJoin { user_id } => {
            if !is_host {
                replies.push(error_reply(
                    "not_host",
                    "Only the host can approve join requests",
                    request_id,
                ));
                return None;
            }
            let Some(join_id) = state
                .members
                .values()
                .find(|m| m.pending && m.member_id == user_id)
                .map(|m| m.member_id.clone())
            else {
                replies.push(error_reply(
                    "join_request_not_found",
                    "Join request not found",
                    request_id,
                ));
                return None;
            };
            if state.occupied() >= state.max_members {
                replies.push(error_reply("room_full", "Room is full", request_id));
                return None;
            }
            approve_member(state, room, &join_id, &code);
        }
        ClientMessage::RejectJoin { user_id, reason } => {
            if !is_host {
                replies.push(error_reply(
                    "not_host",
                    "Only the host can reject join requests",
                    request_id,
                ));
                return None;
            }
            let Some(join_id) = state
                .members
                .values()
                .find(|m| m.pending && m.member_id == user_id)
                .map(|m| m.member_id.clone())
            else {
                replies.push(error_reply(
                    "join_request_not_found",
                    "Join request not found",
                    request_id,
                ));
                return None;
            };
            let reason = reason
                .filter(|r| !r.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_JOIN_REJECTION.to_string());
            room.send(
                &join_id,
                envelope(pb::JOIN_REJECTED, &pb::join_rejected(&reason), 0),
            );
            state.members.remove(&join_id);
            room.close_with(&join_id, 1000, "rejected");
        }
        ClientMessage::LeaveRoom => {
            let ended = remove_member_on_leave(state, room, &code, &member_id, now);
            return Some(if ended {
                MetroClose::EndRoom {
                    code: 1000,
                    reason: "left".into(),
                    end: "host_left".into(),
                }
            } else {
                MetroClose::Socket {
                    code: 1000,
                    reason: "left".into(),
                }
            });
        }
        ClientMessage::CreateRoom { .. }
        | ClientMessage::JoinRoom { .. }
        | ClientMessage::Reconnect { .. }
        | ClientMessage::ClientCapabilities(_) => {
            replies.push(error_reply(
                "already_in_room",
                "Leave the current room first",
                request_id,
            ));
        }
    }
    None
}

fn playback_position_at(state: &PartyState, at: i64) -> i64 {
    state.playback.position_at(at)
}

fn apply_playback(
    state: &mut PartyState,
    action: &PlaybackAction,
    member_id: &str,
    username: &str,
    now: i64,
    config: &Config,
) -> Result<Option<PlaybackAction>, (String, String)> {
    if action.action.is_empty() {
        return Err(("missing_action".into(), "Action is required".into()));
    }
    if action.position < 0 {
        return Err((
            "invalid_position".into(),
            "Position cannot be negative".into(),
        ));
    }
    let mut echo = PlaybackAction {
        action: action.action.clone(),
        server_time: now,
        origin_user_id: Some(member_id.to_string()),
        insert_next: action.insert_next,
        replace_queue: action.replace_queue,
        ..Default::default()
    };

    match action.action.as_str() {
        "play" => {
            if state.playback.track.is_none() {
                return Err(("no_track".into(), "Cannot play without a track".into()));
            }
            state
                .playback
                .play(Some(member_id), Some(action.position), config);
            state.waiting = false;
            state.barrier_since_ms = None;
        }
        "pause" => {
            state.playback.pause(Some(member_id), Some(action.position));
        }
        "seek" => {
            state
                .playback
                .seek(Some(member_id), action.position, config);
        }
        "change_track" => {
            let Some(info) = action.track_info.clone() else {
                return Err((
                    "missing_track_info".into(),
                    "Track info is required for track change".into(),
                ));
            };
            let Some(track) = sanitize_track_info(info) else {
                return Err((
                    "invalid_track_info".into(),
                    "Track must have ID and title".into(),
                ));
            };
            let shared = shared_track(&track);
            state.playback.set_track(
                Some(member_id),
                Some(shared),
                0,
                false,
                None,
                Some(username),
                config,
            );
            if action.replace_queue || !action.queue.is_empty() {
                let tracks: Vec<Track> = action
                    .queue
                    .iter()
                    .filter_map(|info| sanitize_track_info(info.clone()))
                    .map(|info| shared_track(&info))
                    .collect();
                set_upcoming(state, tracks);
                state.queue_title = action.queue_title.clone();
            }
            echo.track_info = Some(track);
            echo.queue_title = state.queue_title.clone();
        }
        "skip_next" => {
            if !state
                .playback
                .step(Some(member_id), 1, Some(username), config)
            {
                return Ok(None);
            }
        }
        "skip_prev" => {
            if !state
                .playback
                .step(Some(member_id), -1, Some(username), config)
            {
                return Ok(None);
            }
        }
        "queue_add" => {
            let Some(info) = action.track_info.clone().and_then(sanitize_track_info) else {
                return Err((
                    "missing_track_info".into(),
                    "Track info is required for queue add".into(),
                ));
            };
            let track = shared_track(&info);
            if state.playback.queue.len() >= config.max_queue_length {
                return Err(("queue_full".into(), "Queue is full".into()));
            }
            let insert_at = if action.insert_next {
                if state.playback.queue_index >= 0 {
                    (state.playback.queue_index as usize + 1).min(state.playback.queue.len())
                } else {
                    0
                }
            } else {
                state.playback.queue.len()
            };
            state.playback.queue.insert(insert_at, track);
            state.playback.queue_seq += 1;
            echo.track_info = Some(info);
        }
        "queue_remove" => {
            let Some(track_id) = action.track_id.clone() else {
                return Err((
                    "missing_track_id".into(),
                    "Track ID is required for queue remove".into(),
                ));
            };
            let index = state.playback.queue_index;
            let mut removed = false;
            state.playback.queue = state
                .playback
                .queue
                .iter()
                .enumerate()
                .filter(|(i, t)| {
                    let keep = *i as i64 == index || t.video_id != track_id;
                    if !keep {
                        removed = true;
                    }
                    keep
                })
                .map(|(_, t)| t.clone())
                .collect();
            if removed {
                state.playback.queue_seq += 1;
            }
        }
        "queue_clear" => {
            state.playback.clear_upcoming(Some(member_id));
        }
        "sync_queue" => {
            let tracks: Vec<Track> = action
                .queue
                .iter()
                .filter_map(|info| sanitize_track_info(info.clone()))
                .map(|info| shared_track(&info))
                .collect();
            set_upcoming(state, tracks);
            state.queue_title = action.queue_title.clone();
            echo.queue_title = state.queue_title.clone();
        }
        "set_volume" => {
            let volume = action.volume;
            if !volume.is_finite() || !(0.0..=1.0).contains(&volume) {
                return Err((
                    "invalid_volume".into(),
                    "Volume must be between 0 and 1".into(),
                ));
            }
            state.volume = volume;
        }
        other => {
            return Err(("unknown_action".into(), format!("Unknown action: {other}")));
        }
    }

    echo.track_id = action
        .track_id
        .clone()
        .or_else(|| state.playback.track.as_ref().map(|t| t.video_id.clone()));
    echo.position = live_position(state, now);
    echo.volume = state.volume;
    echo.queue_title = echo
        .queue_title
        .clone()
        .or_else(|| state.queue_title.clone());
    if matches!(
        action.action.as_str(),
        "change_track" | "queue_add" | "queue_remove" | "queue_clear" | "sync_queue"
    ) {
        echo.queue = queue_info(&upcoming(state));
    }
    state.metrolist_revision += 1;
    echo.revision = state.metrolist_revision;
    Ok(Some(echo))
}

/// Approve a pending join: issue a session token, tell the joiner and the room.
fn approve_member(state: &mut PartyState, room: &Room, member_id: &str, code: &str) {
    let token = codes::random_hex(32).unwrap_or_default();
    let username = {
        let Some(member) = state.members.get_mut(member_id) else {
            return;
        };
        if !member.pending {
            return;
        }
        member.pending = false;
        member.session_token = Some(token.clone());
        member.connected = true;
        member.away_since_ms = None;
        member.display_name.clone()
    };
    state.empty_since_ms = None;
    state.touch();
    let snapshot = room_state(code, state, clock::now_ms());
    room.send(
        member_id,
        envelope(
            pb::JOIN_APPROVED,
            &pb::join_approved(&room_alias(code), member_id, &token, &snapshot),
            0,
        ),
    );
    publish_user_joined(room, member_id, &username);
    remember_users(state);
    publish_sync_state(state, room, code);
    sync::members_after(state, room, code, Origin::Metrolist);
}

fn remove_member_on_leave(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    member_id: &str,
    now: i64,
) -> bool {
    let Some(member) = state.members.get(member_id) else {
        return false;
    };
    let username = member.display_name.clone();
    let was_host = member.is_host;
    if was_host {
        let deputy = state
            .members
            .values()
            .filter(|m| m.member_id != member_id && !m.pending && m.connected && m.can_host)
            .map(|m| m.member_id.clone())
            .next();
        state.members.remove(member_id);
        match deputy {
            Some(next) => {
                let _ = state.set_host(&next);
                let name = state
                    .members
                    .get(&next)
                    .map(|m| m.display_name.clone())
                    .unwrap_or_default();
                publish_host_changed(room, &next, &name);
                publish_sync_state(state, room, code);
            }
            None => {
                // The caller ends the room after releasing the lock.
                return true;
            }
        }
    } else {
        state.members.remove(member_id);
    }
    crate::mochy::mark_empty(state, now);
    publish_user_left(room, member_id, &username);
    remember_users(state);
    publish_sync_state(state, room, code);
    sync::member_removed_after(state, room, code, Origin::Metrolist);
    false
}

// ---------------------------------------------------------------------------
// Mochy translation helpers
// ---------------------------------------------------------------------------

use crate::mochy;

// ---------------------------------------------------------------------------
// WebSocket
// ---------------------------------------------------------------------------

pub async fn ws_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let origin = headers
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !origin.is_empty() && !state.config.is_allowed_origin(origin) {
        return plain_response(StatusCode::FORBIDDEN, "origin not allowed\n");
    }
    ws.max_message_size(pb::MAX_ENVELOPE_BYTES)
        .max_frame_size(pb::MAX_ENVELOPE_BYTES)
        .on_upgrade(move |socket| run(socket, state))
        .into_response()
}

type Sink = SplitSink<WebSocket, Message>;

async fn write_frame(sender: &mut Sink, frame: Bytes) -> Result<(), ()> {
    let write = async { sender.send(Message::Binary(frame)).await.map_err(|_| ()) };
    match tokio::time::timeout(WRITE_TIMEOUT, write).await {
        Ok(result) => result,
        Err(_) => Err(()),
    }
}

async fn send_reply(sender: &mut Sink, reply: Reply, compress: bool) {
    if let Ok(frame) = pb::encode_envelope(&reply.0, &reply.1, compress, reply.2) {
        let _ = write_frame(sender, Bytes::from(frame)).await;
    }
}

fn start_forwarder(room: &Room, tx: mpsc::Sender<Bytes>) -> JoinHandle<()> {
    let mut fanout = room.subscribe_metrolist();
    tokio::spawn(async move {
        loop {
            match fanout.recv().await {
                Ok(frame) => {
                    if tx.send(frame).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

async fn run(socket: WebSocket, app: Arc<AppState>) {
    let (mut sender, mut receiver) = socket.split();
    let (direct_tx, mut direct_rx) = mpsc::channel::<Bytes>(DIRECT_CAPACITY);
    let (fanout_tx, mut fanout_rx) = mpsc::channel::<Bytes>(FANOUT_CAPACITY);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(Shutdown::default());
    let mut metro = Metro::new(direct_tx, shutdown_tx);
    let mut forwarder: Option<JoinHandle<()>> = None;

    let read_timeout = tokio::time::sleep(READ_TIMEOUT);
    tokio::pin!(read_timeout);
    let mut ping = tokio::time::interval(PING_INTERVAL);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ping.tick().await;

    loop {
        tokio::select! {
            biased;

            maybe = direct_rx.recv() => {
                match maybe {
                    Some(frame) => { if write_frame(&mut sender, frame).await.is_err() { break; } }
                    None => break,
                }
            }

            changed = shutdown_rx.changed() => {
                let _ = changed;
                let shutdown = shutdown_rx.borrow().clone();
                if let Some(code) = shutdown.code {
                    let frame = CloseFrame { code, reason: Utf8Bytes::from(shutdown.reason.clone()) };
                    let _ = tokio::time::timeout(WRITE_TIMEOUT, sender.send(Message::Close(Some(frame)))).await;
                }
                break;
            }

            frame = fanout_rx.recv() => {
                match frame {
                    Some(frame) => {
                        if write_frame(&mut sender, frame).await.is_err() { break; }
                    }
                    // The room's forwarder is gone, so the room is too.
                    None => break,
                }
            }

            _ = &mut read_timeout => break,

            _ = ping.tick() => {
                if tokio::time::timeout(WRITE_TIMEOUT, sender.send(Message::Ping(Bytes::new()))).await.is_err() { break; }
            }

            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Binary(data))) => {
                        read_timeout.as_mut().reset(tokio::time::Instant::now() + READ_TIMEOUT);
                        let mut replies = Vec::new();
                        let close = handle_incoming(&app, &mut metro, &mut forwarder, &fanout_tx, &data, &mut replies);
                        let compress = metro.compress;
                        for reply in replies { send_reply(&mut sender, reply, compress).await; }
                        if let Some((code, reason)) = close {
                            let frame = CloseFrame { code, reason: Utf8Bytes::from(reason) };
                            let _ = tokio::time::timeout(WRITE_TIMEOUT, sender.send(Message::Close(Some(frame)))).await;
                            break;
                        }
                    }
                    Some(Ok(Message::Text(_))) => {}
                    Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                }
            }
        }
    }

    if let Some(handle) = forwarder {
        handle.abort();
    }
    cleanup(&metro);
}

fn cleanup(metro: &Metro) {
    let Some((party, room, member_id)) = metro.attached() else {
        return;
    };
    let Some(conn_id) = metro.conn_id else {
        return;
    };
    if !room.detach(member_id, conn_id) {
        return;
    }
    let now = clock::now_ms();
    let mut state = party.lock();
    let Some(existing) = state.members.get(member_id) else {
        return;
    };
    let pending = existing.pending;
    let username = existing.display_name.clone();
    if pending {
        state.members.remove(member_id);
    } else if let Some(member) = state.members.get_mut(member_id) {
        member.connected = false;
        member.away_since_ms = Some(now);
    }
    let code = party.code().to_string();
    crate::mochy::mark_empty(&mut state, now);
    if !pending {
        publish_user_disconnected(room, member_id, &username);
        publish_sync_state(&mut state, room, &code);
        sync::members_after(&mut state, room, &code, Origin::Metrolist);
    }
}

fn handle_incoming(
    app: &AppState,
    metro: &mut Metro,
    forwarder: &mut Option<JoinHandle<()>>,
    fanout_tx: &mpsc::Sender<Bytes>,
    data: &[u8],
    replies: &mut Vec<Reply>,
) -> Option<(u16, String)> {
    let now = clock::now_ms();
    if !metro.allow_rate(now) {
        replies.push(error_reply("rate_limited", "Too many messages", 0));
        return None;
    }
    let envelope = match pb::decode_envelope(data) {
        Ok(envelope) => envelope,
        Err(_) => {
            replies.push(error_reply(
                "invalid_message",
                "Invalid Listen Together message",
                0,
            ));
            return None;
        }
    };
    let request_id = envelope.request_id;
    let message = match pb::decode_client_message(&envelope.kind, &envelope.payload) {
        Ok(message) => message,
        Err(_) => {
            replies.push(error_reply(
                "invalid_payload",
                "Invalid Listen Together payload",
                request_id,
            ));
            return None;
        }
    };

    // The client pings as soon as the transport is up, before it has a room.
    if let ClientMessage::Ping(ping) = &message {
        if metro.party.is_none() {
            let pong = pb::Pong {
                client_time: ping.client_time,
                server_receive_time: now,
                server_send_time: clock::now_ms(),
                sequence: ping.sequence,
                ..Default::default()
            };
            replies.push((pb::PONG.to_string(), pong.encode(), request_id));
            return None;
        }
    }

    match message {
        ClientMessage::ClientCapabilities(caps) => {
            metro.compress = caps.supports_compression;
            replies.push((
                pb::SERVER_CAPABILITIES.to_string(),
                pb::server_capabilities(&SERVER_FEATURES, true),
                request_id,
            ));
            None
        }
        ClientMessage::CreateRoom { username } => {
            create_room(
                app, metro, forwarder, fanout_tx, &username, request_id, replies,
            );
            None
        }
        ClientMessage::JoinRoom {
            room_code,
            username,
        } => {
            join_room(
                app, metro, forwarder, fanout_tx, &room_code, &username, request_id, replies,
            );
            None
        }
        ClientMessage::Reconnect { session_token } => {
            reconnect(
                app,
                metro,
                forwarder,
                fanout_tx,
                &session_token,
                request_id,
                replies,
            );
            None
        }
        other => {
            let Some((party, room, member_id)) = metro.attached() else {
                replies.push(error_reply(
                    "not_in_room",
                    "You are not in a room",
                    request_id,
                ));
                return None;
            };
            let party = party.clone();
            let room = room.clone();
            let member_id = member_id.to_string();
            let outcome = {
                let mut state = party.lock();
                handle_room_message(
                    &mut state,
                    &room,
                    &app.config,
                    &party,
                    metro,
                    member_id.clone(),
                    other,
                    request_id,
                    now,
                    replies,
                )
            };
            match outcome {
                Some(MetroClose::Socket { code, reason }) => Some((code, reason)),
                Some(MetroClose::EndRoom { code, reason, end }) => {
                    crate::mochy::end_room(app, &party, &end, Some(&member_id));
                    Some((code, reason))
                }
                None => None,
            }
        }
    }
}

fn attach_room(
    metro: &mut Metro,
    forwarder: &mut Option<JoinHandle<()>>,
    fanout_tx: &mpsc::Sender<Bytes>,
    party: Arc<Party>,
    room: Arc<Room>,
    member_id: String,
    conn_id: u64,
) {
    metro.attach(party, room.clone(), member_id, conn_id);
    if forwarder.is_none() {
        *forwarder = Some(start_forwarder(&room, fanout_tx.clone()));
    }
}

#[allow(clippy::too_many_arguments)]
fn create_room(
    app: &AppState,
    metro: &mut Metro,
    forwarder: &mut Option<JoinHandle<()>>,
    fanout_tx: &mpsc::Sender<Bytes>,
    username: &str,
    request_id: u64,
    replies: &mut Vec<Reply>,
) {
    if metro.party.is_some() {
        replies.push(error_reply(
            "already_in_room",
            "Leave the current room first",
            request_id,
        ));
        return;
    }
    let username = sanitize_username(username);
    if username.is_empty() {
        replies.push(error_reply(
            "missing_username",
            "Username is required",
            request_id,
        ));
        return;
    }
    let party = match app
        .store
        .create_with_limits(app.config.max_parties, app.config.max_members)
    {
        Ok(party) => party,
        Err(err) => {
            replies.push(error_reply(err.code, &err.message, request_id));
            return;
        }
    };
    let room = app.hub.room(party.code());
    let token = codes::random_hex(32).unwrap_or_default();
    let (member_id, conn_id) = {
        let mut state = party.lock();
        let mut spec = MemberSpec::new(Origin::Metrolist, username);
        spec.is_host = true;
        spec.session_token = Some(token.clone());
        spec.can_host = true;
        let member_id = match state.add_member(
            spec,
            app.config.control_rate_per_second,
            app.config.frame_rate_per_second,
        ) {
            Ok(id) => id,
            Err(err) => {
                replies.push(error_reply(err.code, &err.message, request_id));
                app.store.drop_party(party.code());
                return;
            }
        };
        let conn_id = room.register(
            member_id.clone(),
            Origin::Metrolist,
            metro.direct_tx.clone(),
            metro.shutdown_tx.clone(),
        );
        remember_users(&mut state);
        (member_id, conn_id)
    };
    replies.push((
        pb::ROOM_CREATED.to_string(),
        pb::room_created(&room_alias(party.code()), &member_id, &token),
        request_id,
    ));
    attach_room(metro, forwarder, fanout_tx, party, room, member_id, conn_id);
}

#[allow(clippy::too_many_arguments)]
fn join_room(
    app: &AppState,
    metro: &mut Metro,
    forwarder: &mut Option<JoinHandle<()>>,
    fanout_tx: &mpsc::Sender<Bytes>,
    room_code: &str,
    username: &str,
    request_id: u64,
    replies: &mut Vec<Reply>,
) {
    if metro.party.is_some() {
        replies.push(error_reply(
            "already_in_room",
            "Leave the current room first",
            request_id,
        ));
        return;
    }
    let username = sanitize_username(username);
    if username.is_empty() {
        replies.push(error_reply(
            "missing_username",
            "Username is required",
            request_id,
        ));
        return;
    }
    let Some(party) = app.store.get(room_code) else {
        replies.push(error_reply("room_not_found", "Room not found", request_id));
        return;
    };
    let room = app.hub.room(party.code());
    let code = party.code().to_string();
    let (member_id, conn_id) = {
        let mut state = party.lock();
        if state.occupied() >= state.max_members {
            replies.push(error_reply("room_full", "Room is full", request_id));
            return;
        }
        let mut spec = MemberSpec::new(Origin::Metrolist, username.clone());
        spec.pending = true;
        spec.can_host = true;
        let member_id = match state.add_member(
            spec,
            app.config.control_rate_per_second,
            app.config.frame_rate_per_second,
        ) {
            Ok(id) => id,
            Err(err) => {
                replies.push(error_reply(err.code, &err.message, request_id));
                return;
            }
        };
        let conn_id = room.register(
            member_id.clone(),
            Origin::Metrolist,
            metro.direct_tx.clone(),
            metro.shutdown_tx.clone(),
        );
        let host_is_metro = state.host_origin() == Origin::Metrolist;
        if host_is_metro {
            if let Some(host) = state.host().map(|m| m.member_id.clone()) {
                room.send(
                    &host,
                    envelope(
                        pb::JOIN_REQUEST,
                        &pb::join_request(&member_id, &username),
                        0,
                    ),
                );
            }
        } else {
            approve_member(&mut state, &room, &member_id, &code);
        }
        (member_id, conn_id)
    };
    attach_room(metro, forwarder, fanout_tx, party, room, member_id, conn_id);
}

#[allow(clippy::too_many_arguments)]
fn reconnect(
    app: &AppState,
    metro: &mut Metro,
    forwarder: &mut Option<JoinHandle<()>>,
    fanout_tx: &mpsc::Sender<Bytes>,
    token: &str,
    request_id: u64,
    replies: &mut Vec<Reply>,
) {
    if metro.party.is_some() {
        replies.push(error_reply(
            "already_in_room",
            "Leave the current room first",
            request_id,
        ));
        return;
    }
    if token.is_empty() {
        replies.push(error_reply(
            "missing_session_token",
            "Session token is required",
            request_id,
        ));
        return;
    }
    let mut found = None;
    for party in app.store.all() {
        let state = party.lock();
        if let Some(member) = state.member_by_session(token) {
            found = Some((party.clone(), member.member_id.clone()));
            break;
        }
    }
    let Some((party, member_id)) = found else {
        replies.push(error_reply(
            "session_not_found",
            "Session not found or expired",
            request_id,
        ));
        return;
    };
    let room = app.hub.room(party.code());
    let code = party.code().to_string();
    let (conn_id, payload) = {
        let mut state = party.lock();
        if let Some(member) = state.members.get_mut(&member_id) {
            member.connected = true;
            member.away_since_ms = None;
            member.last_seen_ms = clock::now_ms();
        }
        state.empty_since_ms = None;
        let conn_id = room.register(
            member_id.clone(),
            Origin::Metrolist,
            metro.direct_tx.clone(),
            metro.shutdown_tx.clone(),
        );
        // A host that comes back still has join requests waiting for it.
        let is_now_host = state.members.get(&member_id).is_some_and(|m| m.is_host);
        if is_now_host && state.host_origin() == Origin::Metrolist {
            let pending: Vec<(String, String)> = state
                .members
                .values()
                .filter(|m| m.pending)
                .map(|m| (m.member_id.clone(), m.display_name.clone()))
                .collect();
            for (id, name) in pending {
                room.send(
                    &member_id,
                    envelope(pb::JOIN_REQUEST, &pb::join_request(&id, &name), 0),
                );
            }
        }
        let is_host = state
            .members
            .get(&member_id)
            .map(|m| m.is_host)
            .unwrap_or(false);
        let username = state
            .members
            .get(&member_id)
            .map(|m| m.display_name.clone())
            .unwrap_or_default();
        let snapshot = room_state(&code, &state, clock::now_ms());
        publish_user_reconnected(&room, &member_id, &username);
        remember_users(&mut state);
        publish_sync_state(&mut state, &room, &code);
        sync::members_after(&mut state, &room, &code, Origin::Metrolist);
        let payload = pb::Reconnected {
            room_code: room_alias(&code),
            user_id: member_id.clone(),
            state: snapshot,
            is_host,
        }
        .encode();
        (conn_id, payload)
    };
    replies.push((pb::RECONNECTED.to_string(), payload, request_id));
    attach_room(metro, forwarder, fanout_tx, party, room, member_id, conn_id);
}

// ---------------------------------------------------------------------------
// Background tick
// ---------------------------------------------------------------------------

/// Advance Metrolist host failover, reconnection grace and empty-room
/// cleanup. Called from the heartbeat task.
pub fn tick_all(app: &AppState) {
    let now = clock::now_ms();
    for party in app.store.all() {
        let room = app.hub.room(party.code());
        let code = party.code().to_string();
        let mut end = None;
        {
            let mut state = party.lock();
            if state.origin_count(Origin::Metrolist) == 0 {
                continue;
            }

            // Pending join requests that were never decided.
            let stale: Vec<String> = state
                .members
                .values()
                .filter(|m| m.pending && now - m.joined_at_ms >= PENDING_JOIN_MS)
                .map(|m| m.member_id.clone())
                .collect();
            for id in stale {
                state.members.remove(&id);
                room.close_with(&id, 1000, "timeout");
            }

            // Reconnection grace for disconnected listeners.
            let expired: Vec<String> = state
                .members
                .values()
                .filter(|m| {
                    m.origin == Origin::Metrolist
                        && !m.is_host
                        && m.away_since_ms
                            .is_some_and(|away| now - away >= RECONNECT_GRACE_MS)
                })
                .map(|m| m.member_id.clone())
                .collect();
            for id in expired {
                let name = state
                    .members
                    .get(&id)
                    .map(|m| m.display_name.clone())
                    .unwrap_or_default();
                state.members.remove(&id);
                publish_user_left(&room, &id, &name);
                remember_users(&mut state);
                sync::member_removed_after(&mut state, &room, &code, Origin::Metrolist);
            }

            // Host failover after 30 seconds away.
            let host_away = state
                .host()
                .filter(|m| m.origin == Origin::Metrolist)
                .and_then(|m| m.away_since_ms)
                .map(|away| now - away);
            if host_away.is_some_and(|away| away >= HOST_FAILOVER_MS) {
                let deputy = state
                    .members
                    .values()
                    .filter(|m| {
                        !m.is_host
                            && !m.pending
                            && m.connected
                            && m.can_host
                            && m.away_since_ms.is_none()
                    })
                    .map(|m| m.member_id.clone())
                    .next();
                match deputy {
                    Some(next) => {
                        let _ = state.set_host(&next);
                        let name = state
                            .members
                            .get(&next)
                            .map(|m| m.display_name.clone())
                            .unwrap_or_default();
                        publish_host_changed(&room, &next, &name);
                        publish_sync_state(&mut state, &room, &code);
                        sync::host_changed(&mut state, &room, &code, Origin::Metrolist);
                    }
                    None => {
                        if state.members.values().filter(|m| !m.pending).count() <= 1 {
                            farewell(&room, ROOM_CLOSED_REASON);
                            end = Some("host_left".to_string());
                        }
                    }
                }
            }

            if state
                .empty_since_ms
                .is_some_and(|since| now - since >= EMPTY_ROOM_MS)
                && state.origin_count(Origin::Metrolist) > 0
            {
                farewell(&room, ROOM_CLOSED_REASON);
                end = Some("idle".to_string());
            }
        }
        if let Some(reason) = end {
            crate::mochy::end_room(app, &party, &reason, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::party::Party;

    fn party() -> Arc<Party> {
        Party::new("TESTMJ".into(), 5)
    }

    #[test]
    fn alias_round_trips() {
        assert_eq!(room_alias("123456"), "12345600");
        assert_eq!(crate::party::PartyStore::resolve("123-456-00"), "123456");
    }

    #[test]
    fn upcoming_excludes_the_current_track() {
        let party = party();
        let mut state = party.lock();
        let tracks: Vec<Track> = ["a", "b", "c"]
            .iter()
            .map(|id| Track {
                video_id: (*id).into(),
                ..Default::default()
            })
            .collect();
        state.playback.queue = tracks.clone();
        state.playback.queue_index = 1;
        assert_eq!(
            upcoming(&state)
                .iter()
                .map(|t| t.video_id.as_str())
                .collect::<Vec<_>>(),
            vec!["c"]
        );
        set_upcoming(&mut state, vec![tracks[2].clone()]);
        assert_eq!(state.playback.queue.len(), 3);
        assert_eq!(state.playback.queue_index, 1);
    }
}
