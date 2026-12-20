//! The WebSocket hot path.
//!
//! One task per socket owns both directions. The party mutex is only ever held
//! while reading or mutating in-memory state and building [`Bytes`] frames; it
//! is never held across a socket write. Broadcast frames are serialized once by
//! the sender and shared by reference count with every listener.

use std::future::Future;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use axum::extract::ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{
    header::{ORIGIN, SEC_WEBSOCKET_PROTOCOL},
    HeaderMap, StatusCode,
};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use smallvec::SmallVec;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::timeout;

use crate::app::{plain_response, AppState};
use crate::clock;
use crate::hub::{Frames, Room};
use crate::party::{Origin, Party, PartyState, Track};
use crate::protocol;
use crate::routes::parse_bearer;
use crate::wire;

/// A slow client is disconnected rather than allowed to pin a task forever.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Per-socket queue for directed frames (welcome, bye, errors). Kept small:
/// a client that cannot drain a handful of frames is already gone.
const DIRECT_CAPACITY: usize = 32;

type WsSender = SplitSink<WebSocket, Message>;

/// Read the token from `Authorization: Bearer ...` (native apps) or from an
/// offered `bitchord.token.<token>` subprotocol (browsers).
fn socket_token(headers: &HeaderMap) -> String {
    let bearer = parse_bearer(headers);
    if !bearer.is_empty() {
        return bearer;
    }
    for value in headers.get_all(SEC_WEBSOCKET_PROTOCOL).iter() {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for offered in value.split(',') {
            let offered = offered.trim();
            if let Some(token) = offered.strip_prefix(protocol::SOCKET_TOKEN_PREFIX) {
                let token = token.trim();
                if !token.is_empty() {
                    return token.to_string();
                }
            }
        }
    }
    String::new()
}

pub async fn handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(_addr): ConnectInfo<std::net::SocketAddr>,
    Path(code): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    // A native client sends no Origin; a browser must be on the allow-list.
    // An empty allow-list therefore accepts no browser at all.
    let origin = headers
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !origin.is_empty() && !state.config.is_allowed_origin(origin) {
        return plain_response(StatusCode::FORBIDDEN, "origin not allowed\n");
    }

    let token = socket_token(&headers);
    if token.is_empty() {
        return plain_response(StatusCode::UNAUTHORIZED, "missing token\n");
    }

    let Some(party) = state.store.get(&code) else {
        return plain_response(StatusCode::NOT_FOUND, "no such party\n");
    };
    let member_id = {
        let party_state = party.lock();
        match party_state.authenticate(&token) {
            Ok(member_id) => member_id,
            Err(_) => return plain_response(StatusCode::UNAUTHORIZED, "bad token\n"),
        }
    };

    let max_bytes = state.config.websocket_max_bytes;
    ws.max_message_size(max_bytes)
        .max_frame_size(max_bytes)
        .protocols([protocol::SOCKET_PROTOCOL])
        .on_upgrade(move |socket| run(socket, state, party, member_id))
        .into_response()
}

async fn run(socket: WebSocket, state: Arc<AppState>, party: Arc<Party>, member_id: String) {
    let code = party.code().to_string();
    let room = state.hub.room(&code);

    let (direct_tx, mut direct_rx) = mpsc::channel::<Bytes>(DIRECT_CAPACITY);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(crate::hub::Shutdown::default());
    // Subscribe before registering: any frame broadcast between registration
    // and the welcome write is buffered and still delivered after it.
    let mut fanout = room.subscribe();
    let conn_id = room.register(member_id.clone(), Origin::Bitchord, direct_tx, shutdown_tx);

    // Mark connected and publish the member snapshot under one hold of the
    // party lock. Publishing here, rather than after unlocking, means a
    // concurrent join or leave cannot overtake this snapshot and leave clients
    // with a stale member list. `broadcast` is a non-blocking ring insert, not
    // a socket write.
    let welcome = {
        let mut party_state = party.lock();
        if !party_state.mark_connected(&member_id, true) {
            None
        } else {
            let now = clock::now_ms();
            let welcome = wire::welcome_frame_bytes(&party_state, &code, &member_id, now);
            if welcome.is_some() {
                room.broadcast(wire::members_frame_bytes(&party_state, now));
                // Mochy and Metrolist listeners see the same member list.
                crate::sync::members_after(&mut party_state, &room, &code, Origin::Bitchord);
            }
            welcome
        }
    };
    let Some(welcome) = welcome else {
        // The member vanished between authentication and upgrade.
        room.detach(&member_id, conn_id);
        return;
    };

    let (mut sender, mut receiver) = socket.split();

    if send_frame(&mut sender, welcome).await.is_err() {
        cleanup(&state, &party, &room, &member_id, conn_id).await;
        return;
    }

    let idle_duration = Duration::from_millis(state.config.connection_idle_ms.max(1_000) as u64);
    let idle = tokio::time::sleep(idle_duration);
    tokio::pin!(idle);

    loop {
        tokio::select! {
            // Directed frames go first so a kick's bye is never overtaken by
            // the queue/state broadcasts that follow it.
            biased;

            maybe = direct_rx.recv() => {
                match maybe {
                    Some(frame) => {
                        if send_frame(&mut sender, frame).await.is_err() {
                            break;
                        }
                    }
                    // The room no longer holds us: replaced or closed.
                    None => break,
                }
            }

            changed = shutdown_rx.changed() => {
                let _ = changed;
                break;
            }

            received = fanout.recv() => {
                match received {
                    Ok(frames) => {
                        if send_frames(&mut sender, frames).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        // A client that fell behind gets a fresh snapshot
                        // instead of silently missing a control.
                        tracing::debug!(member_id = %member_id, skipped, "websocket lagged; resyncing");
                        let frames = {
                            let party_state = party.lock();
                            let now = clock::now_ms();
                            Frames::many(vec![
                                wire::state_frame_bytes(&party_state, now),
                                wire::queue_frame_bytes(&party_state, now),
                                wire::members_frame_bytes(&party_state, now),
                            ])
                        };
                        if send_frames(&mut sender, frames).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }

            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        idle.as_mut().reset(tokio::time::Instant::now() + idle_duration);
                        if handle_incoming(&state, &party, &room, &member_id, &mut sender, text.as_str().as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Binary(data))) => {
                        idle.as_mut().reset(tokio::time::Instant::now() + idle_duration);
                        if handle_incoming(&state, &party, &room, &member_id, &mut sender, &data).await.is_err() {
                            break;
                        }
                    }
                    // Tungstenite queues the pong itself; nothing to do.
                    Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                }
            }

            _ = &mut idle => break,
        }
    }

    cleanup(&state, &party, &room, &member_id, conn_id).await;
}

async fn cleanup(_state: &AppState, party: &Party, room: &Room, member_id: &str, conn_id: u64) {
    // Only the connection that is still current may mark the member offline.
    // During a reconnect the new socket is already registered, and the old
    // task must not stamp its member disconnected behind it.
    if !room.detach(member_id, conn_id) {
        return;
    }
    let mut party_state = party.lock();
    if !party_state.mark_connected(member_id, false) {
        return;
    }
    // Publish under the same lock so a concurrent reconnect cannot have its
    // newer members frame overtaken by this one.
    room.broadcast(wire::members_frame_bytes(&party_state, clock::now_ms()));
    // BitChord was served; show the same member state to the other protocols.
    crate::sync::members_after(&mut party_state, room, party.code(), Origin::Bitchord);
}

async fn send_frame(sender: &mut WsSender, frame: Bytes) -> Result<(), ()> {
    let text = Utf8Bytes::try_from(frame).map_err(|_| ())?;
    let write = async { sender.send(Message::Text(text)).await.map_err(|_| ()) };
    poll_once_or_timeout(write).await
}

/// Write a batch of frames, feeding them all before one flush so a control's
/// queue/state/activity trio costs one wakeup and usually one write syscall.
async fn send_frames(sender: &mut WsSender, frames: Frames) -> Result<(), ()> {
    let mut messages: SmallVec<[Message; 4]> = SmallVec::with_capacity(frames.len());
    for frame in frames {
        let text = Utf8Bytes::try_from(frame).map_err(|_| ())?;
        messages.push(Message::Text(text));
    }

    if messages.len() == 1 {
        let message = messages.into_iter().next().expect("one message");
        let write = async { sender.send(message).await.map_err(|_| ()) };
        return poll_once_or_timeout(write).await;
    }

    let write = async {
        for message in messages {
            sender.feed(message).await.map_err(|_| ())?;
        }
        sender.flush().await.map_err(|_| ())
    };
    poll_once_or_timeout(write).await
}

/// Poll a write once, and only arm the timeout if it actually blocks. A
/// writable socket therefore never pays for a timer registration per frame.
async fn poll_once_or_timeout<F>(future: F) -> Result<(), ()>
where
    F: Future<Output = Result<(), ()>>,
{
    tokio::pin!(future);
    match futures_util::poll!(future.as_mut()) {
        Poll::Ready(result) => result,
        Poll::Pending => match timeout(WRITE_TIMEOUT, future).await {
            Ok(result) => result,
            Err(_) => Err(()),
        },
    }
}

struct ControlError {
    code: &'static str,
    message: String,
}

impl ControlError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

struct Kick {
    target: String,
    origin: Origin,
}

async fn handle_incoming(
    state: &AppState,
    party: &Party,
    room: &Room,
    member_id: &str,
    sender: &mut WsSender,
    raw: &[u8],
) -> Result<(), ()> {
    if let Some(frame) = build_outgoing(state, party, room, member_id, raw)? {
        send_frame(sender, frame).await?;
    }
    Ok(())
}

/// Parse one client frame, apply it, and return the one frame addressed to
/// this socket. Shared frames are published inside the party lock; only the
/// returned frame is written after it is released.
fn build_outgoing(
    state: &AppState,
    party: &Party,
    room: &Room,
    member_id: &str,
    raw: &[u8],
) -> Result<Option<Bytes>, ()> {
    let value: Value = serde_json::from_slice(raw).map_err(|_| ())?;
    let frame = match value {
        Value::Object(frame) => frame,
        // A JSON `null` payload is a no-op, not a protocol error.
        Value::Null => return Ok(None),
        _ => return Err(()),
    };
    let Some(kind) = frame.get("type").and_then(Value::as_str) else {
        return Ok(None);
    };
    if kind.is_empty() {
        return Ok(None);
    }

    let mut out = None;
    let mut party_state = party.lock();

    if !party_state.spend_frame_budget(member_id, state.config.frame_rate_per_second) {
        return Ok(Some(wire::error_frame_bytes(
            "rate_limited",
            "Too many messages at once.",
        )));
    }
    party_state.note_seen(member_id);

    match kind {
        protocol::FRAME_PING => {
            let client_ms = frame.get("clientMs").cloned().unwrap_or(Value::Null);
            out = Some(wire::pong_frame_bytes(client_ms, clock::now_ms()));
        }

        protocol::FRAME_SYNC => {
            out = Some(wire::state_frame_bytes(&party_state, clock::now_ms()));
        }

        protocol::FRAME_SYNC_QUEUE => {
            out = Some(wire::queue_frame_bytes(&party_state, clock::now_ms()));
        }

        protocol::FRAME_REPORT => {
            if let (Some(position), true) = (
                frame.get("positionMs").and_then(Value::as_f64),
                party_state.playback.is_playing,
            ) {
                let drift = position as i64 - party_state.playback.position_at(clock::now_ms());
                if drift.abs() > 1_500 {
                    tracing::info!(
                        party = party.code(),
                        member = member_id,
                        drift_ms = drift,
                        "reported playhead drift"
                    );
                }
            }
        }

        protocol::FRAME_CONTROL => {
            if !party_state.spend_control_budget(member_id, state.config.control_rate_per_second) {
                out = Some(wire::error_frame_bytes(
                    "rate_limited",
                    "Too many controls at once.",
                ));
            } else {
                let action = frame.get("action").and_then(Value::as_str).unwrap_or("");
                let queue_before = party_state.playback.queue_seq;
                let track_before = party_state
                    .playback
                    .track
                    .as_ref()
                    .map(|track| track.video_id.clone());
                match apply_control(&mut party_state, &state.config, member_id, action, &frame) {
                    Ok(kick) => {
                        if let Some(kick) = kick {
                            // Queue the bye before the members broadcast and
                            // close the target's task. Both calls are
                            // non-blocking; doing it under the party lock keeps
                            // the kick ordered with the snapshot below.
                            match kick.origin {
                                Origin::Bitchord => {
                                    room.send(
                                        &kick.target,
                                        wire::bye_frame_bytes(
                                            "kicked",
                                            Some("The host removed you from this party."),
                                        ),
                                    );
                                    room.close(&kick.target);
                                }
                                Origin::Mochy => {
                                    room.send(&kick.target, crate::mochy::bye_frame("kicked"));
                                    room.close_with(&kick.target, 4003, "kicked");
                                }
                                Origin::Metrolist => {
                                    room.send(
                                        &kick.target,
                                        crate::metrolist::envelope(
                                            crate::pb::KICKED,
                                            &crate::pb::kicked(
                                                "You have been kicked from the room",
                                            ),
                                            0,
                                        ),
                                    );
                                    room.close_with(&kick.target, 1000, "kicked");
                                }
                            }
                        }
                        // A track change made by a BitChord control opens a
                        // fresh revision for the Mochy/Metrolist timelines.
                        let track_after = party_state
                            .playback
                            .track
                            .as_ref()
                            .map(|track| track.video_id.clone());
                        if track_after != track_before {
                            party_state.play_rev += 1;
                            party_state.waiting = false;
                            party_state.barrier_since_ms = None;
                            party_state.barrier_ready.clear();
                        }
                        party_state.touch();
                        let now = clock::now_ms();
                        // Publish one ordered batch. Ring insertion does not
                        // touch a socket, so it can share the party lock.
                        let mut frames: SmallVec<[Bytes; 4]> = SmallVec::new();
                        let queue_changed = party_state.playback.queue_seq != queue_before;
                        if queue_changed {
                            frames.push(wire::queue_frame_bytes(&party_state, now));
                        }
                        frames.push(wire::state_frame_bytes(&party_state, now));
                        let members_changed = matches!(
                            action,
                            protocol::ACTION_KICK
                                | protocol::ACTION_SET_MAX_MEMBERS
                                | protocol::ACTION_SET_HOST_ONLY_CONTROL
                        );
                        if members_changed {
                            frames.push(wire::members_frame_bytes(&party_state, now));
                        }
                        frames.push(wire::activity_frame_bytes(
                            &party_state,
                            member_id,
                            action,
                            &frame,
                            now,
                        ));
                        room.broadcast_many(frames);

                        // BitChord listeners were just served; translate the
                        // change for Mochy and Metrolist listeners.
                        crate::sync::playback_after(
                            &mut party_state,
                            room,
                            party.code(),
                            Origin::Bitchord,
                            queue_changed,
                        );
                        if queue_changed {
                            crate::sync::queue_after(
                                &mut party_state,
                                room,
                                party.code(),
                                Origin::Bitchord,
                            );
                        }
                        if members_changed {
                            crate::sync::members_after(
                                &mut party_state,
                                room,
                                party.code(),
                                Origin::Bitchord,
                            );
                        }
                        if action == protocol::ACTION_SET_MAX_MEMBERS {
                            crate::mochy::publish_settings(&party_state, room);
                        }
                    }
                    Err(err) => out = Some(wire::error_frame_bytes(err.code, &err.message)),
                }
            }
        }

        _ => {}
    }

    Ok(out)
}

fn apply_control(
    party: &mut PartyState,
    config: &crate::config::Config,
    member_id: &str,
    action: &str,
    frame: &serde_json::Map<String, Value>,
) -> Result<Option<Kick>, ControlError> {
    if protocol::is_control_action(action) && !party.may_control(member_id) {
        return Err(ControlError::new(
            "host_only",
            "Only the host can control the music in this party.",
        ));
    }

    let position = frame
        .get("positionMs")
        .and_then(Value::as_f64)
        .map(|value| value as i64);

    match action {
        protocol::ACTION_PLAY => {
            party.playback.play(Some(member_id), position, config);
            Ok(None)
        }

        protocol::ACTION_PAUSE => {
            party.playback.pause(Some(member_id), position);
            Ok(None)
        }

        protocol::ACTION_SEEK => {
            let Some(position) = position else {
                return Err(ControlError::new(
                    "missing_position",
                    "seek requires positionMs",
                ));
            };
            party.playback.seek(Some(member_id), position, config);
            Ok(None)
        }

        protocol::ACTION_SET_TRACK => {
            let Some(raw) = frame.get("track").and_then(Value::as_object) else {
                return Err(ControlError::new(
                    "invalid_track",
                    "Track must include videoId",
                ));
            };
            let Some(track) = Track::from_json(raw) else {
                return Err(ControlError::new(
                    "invalid_track",
                    "Track must include videoId",
                ));
            };
            let position = position.unwrap_or(0);
            let is_playing = frame
                .get("isPlaying")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let queue_index = frame
                .get("queueIndex")
                .and_then(Value::as_f64)
                .map(|value| value as i64);
            let member_name = party
                .members
                .get(member_id)
                .map(|member| member.display_name.clone());
            party.playback.set_track(
                Some(member_id),
                Some(track),
                position,
                is_playing,
                queue_index,
                member_name.as_deref(),
                config,
            );
            Ok(None)
        }

        protocol::ACTION_SET_QUEUE => {
            let mut queue = Vec::new();
            if let Some(items) = frame.get("queue").and_then(Value::as_array) {
                for item in items {
                    if let Some(raw) = item.as_object() {
                        if let Some(track) = Track::from_json(raw) {
                            queue.push(track);
                        }
                    }
                }
            }
            let queue_index = frame
                .get("queueIndex")
                .and_then(Value::as_f64)
                .map(|value| value as i64)
                .unwrap_or(-1);
            party
                .playback
                .set_queue_with_index(Some(member_id), queue, queue_index, config);
            Ok(None)
        }

        protocol::ACTION_QUEUE_ADD => {
            let mut tracks = Vec::new();
            if let Some(raw) = frame.get("track").and_then(Value::as_object) {
                if let Some(track) = Track::from_json(raw) {
                    tracks.push(track);
                }
            } else if let Some(items) = frame.get("tracks").and_then(Value::as_array) {
                for item in items {
                    if let Some(raw) = item.as_object() {
                        if let Some(track) = Track::from_json(raw) {
                            tracks.push(track);
                        }
                    }
                }
            }
            let play_next = frame
                .get("playNext")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let (added, reason) =
                party
                    .playback
                    .add_upcoming(Some(member_id), tracks, play_next, config);
            if added {
                Ok(None)
            } else if reason == "queue_full" {
                Err(ControlError::new(
                    "queue_full",
                    format!(
                        "Queue is full (maximum {} upcoming songs).",
                        config.max_upcoming_queue
                    ),
                ))
            } else {
                Err(ControlError::new(reason, "Could not add track to queue."))
            }
        }

        protocol::ACTION_QUEUE_REMOVE => {
            let mut video_id = frame
                .get("videoId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if video_id.is_empty() {
                if let Some(index) = frame.get("index").and_then(Value::as_f64) {
                    let index = index as i64;
                    if index >= 0 && (index as usize) < party.playback.queue.len() {
                        video_id = party.playback.queue[index as usize].video_id.clone();
                    }
                }
            }
            if video_id.is_empty() {
                return Err(ControlError::new(
                    "missing_track",
                    "queueRemove requires videoId or index",
                ));
            }
            if !party.playback.remove_upcoming(Some(member_id), &video_id) {
                return Err(ControlError::new(
                    "not_found",
                    "Track is not in the upcoming queue",
                ));
            }
            Ok(None)
        }

        protocol::ACTION_QUEUE_CLEAR => {
            if !party.playback.clear_upcoming(Some(member_id)) {
                return Err(ControlError::new(
                    "no_upcoming",
                    "No upcoming tracks to clear",
                ));
            }
            Ok(None)
        }

        protocol::ACTION_QUEUE_MOVE => {
            let (Some(from), Some(to)) = (
                frame.get("fromIndex").and_then(Value::as_f64),
                frame.get("toIndex").and_then(Value::as_f64),
            ) else {
                return Err(ControlError::new(
                    "missing_indices",
                    "queueMove requires fromIndex and toIndex",
                ));
            };
            let video_id = frame.get("videoId").and_then(Value::as_str).unwrap_or("");
            if !party
                .playback
                .move_upcoming(Some(member_id), from as i64, to as i64, video_id)
            {
                return Err(ControlError::new(
                    "invalid_move",
                    "Invalid queue move indices",
                ));
            }
            Ok(None)
        }

        protocol::ACTION_NEXT => {
            let member_name = party
                .members
                .get(member_id)
                .map(|member| member.display_name.clone());
            if !party
                .playback
                .step(Some(member_id), 1, member_name.as_deref(), config)
            {
                return Err(ControlError::new(
                    "end_of_queue",
                    "Already at the end of the queue.",
                ));
            }
            Ok(None)
        }

        protocol::ACTION_PREVIOUS => {
            let member_name = party
                .members
                .get(member_id)
                .map(|member| member.display_name.clone());
            if !party
                .playback
                .step(Some(member_id), -1, member_name.as_deref(), config)
            {
                return Err(ControlError::new(
                    "start_of_queue",
                    "Already at the beginning of the queue.",
                ));
            }
            Ok(None)
        }

        protocol::ACTION_SET_MAX_MEMBERS => {
            let Some(value) = frame.get("maxMembers").and_then(Value::as_f64) else {
                return Err(ControlError::new(
                    "invalid_capacity",
                    "Choose a party size between 2 and 10.",
                ));
            };
            party
                .set_max_members(member_id, value as i64)
                .map_err(|err| ControlError::new(err.code, err.message))?;
            Ok(None)
        }

        protocol::ACTION_SET_AUTOPLAY => {
            let Some(enabled) = frame.get("enabled").and_then(Value::as_bool) else {
                return Err(ControlError::new(
                    "invalid_autoplay",
                    "AutoPlay must be enabled or disabled.",
                ));
            };
            party.playback.set_autoplay(Some(member_id), enabled);
            Ok(None)
        }

        protocol::ACTION_SET_HOST_ONLY_CONTROL => {
            let Some(enabled) = frame.get("enabled").and_then(Value::as_bool) else {
                return Err(ControlError::new(
                    "invalid_control_policy",
                    "Host-only control must be enabled or disabled.",
                ));
            };
            party
                .set_host_only_control(member_id, enabled)
                .map_err(|err| ControlError::new(err.code, err.message))?;
            Ok(None)
        }

        protocol::ACTION_KICK => {
            let target = frame.get("memberId").and_then(Value::as_str).unwrap_or("");
            let is_host = party
                .members
                .get(member_id)
                .map(|member| member.is_host)
                .unwrap_or(false);
            if !is_host {
                return Err(ControlError::new(
                    "host_only",
                    "Only the host can remove listeners.",
                ));
            }
            if target.is_empty() || target == member_id {
                return Err(ControlError::new(
                    "invalid_member",
                    "Choose another listener to remove.",
                ));
            }
            let Some(removed) = party.remove(target) else {
                return Err(ControlError::new(
                    "not_found",
                    "That listener is no longer in this party.",
                ));
            };
            Ok(Some(Kick {
                target: target.to_string(),
                origin: removed.origin,
            }))
        }

        _ => Err(ControlError::new(
            "unknown_action",
            format!("Unknown control action '{action}'"),
        )),
    }
}
