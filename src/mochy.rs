//! Mochy Music (`/l2g`) adapter.
//!
//! Mochy talks JSON over a plain WebSocket and creates rooms over a tiny HTTP
//! API. The room rules here follow Mochy's own `LocalRoom` implementation,
//! which is itself a port of the official server, so the same fixtures apply.
//! The shared [`PartyState`] is the single room model: BitChord, Mochy and
//! Metrolist listeners all live in the same JAM.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header::ORIGIN, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Map, Value};
use subtle::ConstantTimeEq;
use tokio::sync::{broadcast, mpsc, watch};

use crate::app::{plain_response, AppState};
use crate::clock;
use crate::codes;
use crate::config::Config;
use crate::hub::{Room, Shutdown};
use crate::party::{Member, MemberSpec, Origin, Party, PartyState, RoomPos, Track};
use crate::sync;

pub const PROTOCOL_VERSION: i64 = 1;
pub const HELLO_TIMEOUT_MS: i64 = 10_000;
pub const GUEST_GRACE_MS: i64 = 30_000;
pub const HOST_FAILOVER_MS: i64 = 15_000;
pub const HOST_GRACE_MS: i64 = 60_000;
pub const EMPTY_ROOM_MS: i64 = 120_000;
pub const BARRIER_MS: i64 = 6_000;
pub const START_LEAD_MS: i64 = 700;
pub const MAX_SUGGESTIONS: usize = 20;
pub const MAX_MESSAGE_CHARS: usize = 16_384;
pub const BURST_LIMIT: usize = 80;
pub const BURST_WINDOW_MS: i64 = 5_000;
pub const TICK_MS: u64 = 500;
const DIRECT_CAPACITY: usize = 32;
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_WS_BYTES: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

fn as_long(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f as i64)),
        _ => None,
    }
}

fn msg_long(msg: &Value, key: &str) -> Option<i64> {
    msg.get(key).and_then(as_long)
}

fn msg_str<'a>(msg: &'a Value, key: &str) -> Option<&'a str> {
    msg.get(key).and_then(Value::as_str)
}

fn msg_double(msg: &Value, key: &str) -> Option<f64> {
    match msg.get(key) {
        Some(Value::Number(number)) => number.as_f64(),
        _ => None,
    }
}

fn take_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn json_bytes(value: &Value) -> Bytes {
    Bytes::from(serde_json::to_vec(value).expect("json frame serializes"))
}

fn error_json(code: &str, about: Option<&str>) -> Value {
    json!({"t": "error", "code": code, "about": about})
}

fn bye_json(reason: &str) -> Value {
    json!({"t": "bye", "reason": reason})
}

/// A `bye` frame as bytes, for directed sends from shared code.
pub fn bye_frame(reason: &str) -> Bytes {
    json_bytes(&bye_json(reason))
}

/// A `host` frame carrying a rotated host key.
pub fn host_frame(host_key: &str) -> Bytes {
    json_bytes(&json!({"t": "host", "hostKey": host_key}))
}

fn is_youtube_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_isrc(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 12
        && bytes[..2].iter().all(u8::is_ascii_uppercase)
        && bytes[2..5]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && bytes[5..].iter().all(u8::is_ascii_digit)
}

fn valid_handle(handle: &str) -> bool {
    (2..=24).contains(&handle.len())
        && handle
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_')
}

// ---------------------------------------------------------------------------
// Track conversion
// ---------------------------------------------------------------------------

/// The Mochy server's `cleanTrack`: a title is required, text is cut and odd
/// fields are dropped.
pub fn clean_track(raw: &Value) -> Option<Track> {
    let object = raw.as_object()?;
    let title = object.get("title")?.as_str()?.trim();
    if title.is_empty() {
        return None;
    }
    let mut track = Track {
        title: take_chars(title, 300),
        ..Default::default()
    };
    if let Some(yt) = object
        .get("yt")
        .and_then(Value::as_str)
        .filter(|id| is_youtube_id(id))
    {
        track.video_id = yt.to_string();
    }
    let artists: Vec<String> = object
        .get("artists")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(|name| take_chars(name, 200))
                .take(10)
                .collect()
        })
        .unwrap_or_default();
    track.artist = artists.first().cloned().unwrap_or_default();
    track.artists = artists;
    if let Some(album) = object
        .get("album")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|album| !album.is_empty())
    {
        track.album = Some(take_chars(album, 300));
    }
    if let Some(duration) = object.get("durationMs").and_then(as_long) {
        if (1..86_400_000).contains(&duration) {
            track.duration_ms = Some(duration);
        }
    }
    if let Some(isrc) = object
        .get("isrc")
        .and_then(Value::as_str)
        .map(str::to_uppercase)
        .filter(|isrc| is_isrc(isrc))
    {
        track.isrc = Some(isrc);
    }
    if let Some(thumb) = object
        .get("thumb")
        .and_then(Value::as_str)
        .filter(|thumb| thumb.starts_with("https://") && thumb.len() <= 1000)
    {
        track.thumbnail_url = Some(thumb.to_string());
    }
    Some(track)
}

/// The Mochy wire shape of a track, mirroring `cleanTrack`'s output.
pub fn track_json(track: &Track) -> Value {
    let mut map = Map::new();
    if is_youtube_id(&track.video_id) {
        map.insert("yt".into(), json!(track.video_id));
    }
    map.insert("title".into(), json!(track.title));
    let artists: Vec<&String> = if track.artists.is_empty() {
        track
            .artist
            .is_empty()
            .then(Vec::new)
            .unwrap_or_else(|| vec![&track.artist])
    } else {
        track.artists.iter().collect()
    };
    map.insert(
        "artists".into(),
        Value::Array(artists.into_iter().map(|a| json!(a)).collect()),
    );
    if let Some(album) = &track.album {
        map.insert("album".into(), json!(album));
    }
    if let Some(duration) = track.duration_ms {
        if (1..86_400_000).contains(&duration) {
            map.insert("durationMs".into(), json!(duration));
        }
    }
    if let Some(isrc) = &track.isrc {
        map.insert("isrc".into(), json!(isrc));
    }
    if let Some(thumb) = &track.thumbnail_url {
        if thumb.starts_with("https://") && thumb.len() <= 1000 {
            map.insert("thumb".into(), json!(thumb));
        }
    }
    Value::Object(map)
}

fn track_json_opt(track: Option<&Track>) -> Value {
    track.map(track_json).unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

pub fn pos_json(pos: &RoomPos) -> Value {
    let mut map = Map::new();
    map.insert("x".into(), json!(pos.x));
    map.insert("z".into(), json!(pos.z));
    if let Some(yaw) = pos.yaw {
        map.insert("yaw".into(), json!(yaw));
    }
    Value::Object(map)
}

fn member_json(member: &Member) -> Value {
    let mut map = Map::new();
    map.insert("id".into(), json!(member.member_id));
    if let Some(handle) = &member.handle {
        map.insert("handle".into(), json!(handle));
    }
    map.insert("name".into(), json!(member.display_name));
    map.insert(
        "avatar".into(),
        member
            .avatar_url
            .as_ref()
            .map(|a| json!(a))
            .unwrap_or(Value::Null),
    );
    map.insert("host".into(), json!(member.is_host));
    map.insert(
        "seat".into(),
        member.seat.map(|s| json!(s)).unwrap_or(Value::Null),
    );
    // A dropped socket is "away" even before its grace timer records why.
    map.insert(
        "away".into(),
        json!(!member.connected || member.away_since_ms.is_some()),
    );
    if let Some(pos) = &member.pos {
        map.insert("pos".into(), pos_json(pos));
    }
    Value::Object(map)
}

fn member_views(state: &PartyState) -> Value {
    Value::Array(
        state
            .ordered_members()
            .into_iter()
            .filter(|m| !m.pending)
            .map(member_json)
            .collect(),
    )
}

fn seats_array(state: &PartyState) -> Value {
    if !state.room_based {
        return Value::Array(Vec::new());
    }
    let size = state.max_members;
    Value::Array(
        (0..size)
            .map(|index| {
                state
                    .members
                    .values()
                    .find(|m| !m.pending && m.seat == Some(index))
                    .map(|m| json!(m.member_id))
                    .unwrap_or(Value::Null)
            })
            .collect(),
    )
}

fn play_state_json(state: &PartyState) -> Value {
    json!({
        "rev": state.play_rev,
        "track": track_json_opt(state.playback.track.as_ref()),
        "positionMs": state.playback.position_ms,
        "at": state.playback.anchor_ms,
        "playing": state.playback.is_playing,
        "speed": state.playback.speed,
        "waiting": state.waiting,
    })
}

fn welcome_json(state: &PartyState, code: &str, member_id: Option<&str>, now: i64) -> Value {
    let you = match member_id {
        Some(id) => {
            let host = state.members.get(id).map(|m| m.is_host).unwrap_or(false);
            json!({"memberId": id, "host": host})
        }
        None => json!({"memberId": null, "host": false, "spectator": true}),
    };
    json!({
        "t": "welcome",
        "v": PROTOCOL_VERSION,
        "you": you,
        "serverNow": now,
        "room": {
            "code": code,
            "size": state.max_members,
            "roomBased": state.room_based,
            "official": state.official,
            "members": member_views(state),
            "seats": seats_array(state),
            "state": play_state_json(state),
            "next": track_json_opt(state.next_track.as_ref()),
            "suggestions": suggestions_json(state),
        }
    })
}

/// A full recovery snapshot for a Mochy socket that fell behind its ring.
pub fn resync_messages(state: &PartyState) -> Vec<Value> {
    vec![
        members_json(state),
        json!({"t": "state", "state": play_state_json(state)}),
    ]
}

fn suggestions_json(state: &PartyState) -> Value {
    Value::Array(
        state
            .suggestions
            .iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "track": track_json(&s.track),
                    "by": s.by,
                    "byName": s.by_name,
                })
            })
            .collect(),
    )
}

fn members_json(state: &PartyState) -> Value {
    json!({"t": "members", "members": member_views(state), "seats": seats_array(state)})
}

pub fn has_mochy(state: &PartyState) -> bool {
    state.members.values().any(|m| m.origin == Origin::Mochy)
        || state.room_based
        || state.password.is_some()
        || state.official
}

// ---------------------------------------------------------------------------
// Broadcasting
// ---------------------------------------------------------------------------

fn broadcast(room: &Room, value: Value) {
    if room.watched(Origin::Mochy) {
        room.broadcast_mochy(json_bytes(&value));
    }
}

pub fn publish_members(state: &PartyState, room: &Room) {
    broadcast(room, members_json(state));
}

pub fn publish_settings(state: &PartyState, room: &Room) {
    broadcast(
        room,
        json!({
            "t": "settings",
            "size": state.max_members,
            "roomBased": state.room_based,
            "members": member_views(state),
            "seats": seats_array(state),
        }),
    );
}

pub fn publish_suggestions(state: &PartyState, room: &Room) {
    broadcast(
        room,
        json!({"t": "suggestions", "items": suggestions_json(state)}),
    );
}

pub fn publish_next(state: &PartyState, room: &Room) {
    broadcast(
        room,
        json!({"t": "next", "track": track_json_opt(state.next_track.as_ref())}),
    );
}

/// Push the shared playback timeline to Mochy listeners. A new revision is
/// announced with `load`, then `start` once the barrier opens; afterwards a
/// full `state` snapshot keeps them in step.
pub fn publish_playback(state: &mut PartyState, room: &Room) {
    if !room.watched(Origin::Mochy) {
        return;
    }
    let rev = state.play_rev;
    if state.playback.track.is_some() && state.mochy_last_load != rev {
        state.mochy_last_load = rev;
        broadcast(
            room,
            json!({
                "t": "load",
                "rev": rev,
                "track": track_json_opt(state.playback.track.as_ref()),
                "positionMs": state.playback.position_ms,
            }),
        );
    }
    if !state.waiting && state.playback.track.is_some() && state.mochy_last_start != rev {
        state.mochy_last_start = rev;
        broadcast(
            room,
            json!({
                "t": "start",
                "rev": rev,
                "atServerMs": state.playback.anchor_ms,
                "positionMs": state.playback.position_ms,
            }),
        );
        return;
    }
    if !state.waiting {
        broadcast(room, json!({"t": "state", "state": play_state_json(state)}));
    }
}

// ---------------------------------------------------------------------------
// Barrier
// ---------------------------------------------------------------------------

fn barrier_participant(member: &Member) -> bool {
    !member.pending
        && member.origin != Origin::Bitchord
        && member.connected
        && member.away_since_ms.is_none()
}

pub fn check_barrier(state: &mut PartyState, room: &Room, code: &str, now: i64) {
    if !state.waiting {
        return;
    }
    let present: Vec<String> = state
        .members
        .values()
        .filter(|m| barrier_participant(m))
        .map(|m| m.member_id.clone())
        .collect();
    if present.is_empty() {
        return;
    }
    if present.iter().all(|id| state.barrier_ready.contains(id)) {
        start_barrier(state, room, code, now);
    }
}

pub fn start_barrier(state: &mut PartyState, room: &Room, code: &str, now: i64) {
    state.waiting = false;
    state.barrier_since_ms = None;
    state.barrier_ready.clear();
    state.playback.is_playing = state.playback.track.is_some();
    state.playback.anchor_ms = now + START_LEAD_MS;
    state.mochy_last_start = state.play_rev;
    state.mochy_last_load = state.mochy_last_load.max(state.play_rev);
    broadcast(
        room,
        json!({
            "t": "start",
            "rev": state.play_rev,
            "atServerMs": state.playback.anchor_ms,
            "positionMs": state.playback.position_ms,
        }),
    );
    // The other protocols move to the same timeline.
    sync::playback_after(state, room, code, Origin::Mochy, false);
}

// ---------------------------------------------------------------------------
// Room lifecycle
// ---------------------------------------------------------------------------

pub fn mark_empty(state: &mut PartyState, now: i64) {
    if state.empty_since_ms.is_none()
        && state
            .members
            .values()
            .filter(|m| !m.pending)
            .all(|m| m.away_since_ms.is_some())
    {
        state.empty_since_ms = Some(now);
    }
}

/// Hand the host seat to the next online listener, or end the room.
/// Returns `Some(reason)` when the room ended.
fn failover_or_end(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    departed: &str,
    close_departed: Option<&str>,
    now: i64,
) -> Option<String> {
    let candidate = state
        .ordered_members()
        .into_iter()
        .filter(|m| {
            m.member_id != departed
                && !m.is_host
                && !m.pending
                && m.away_since_ms.is_none()
                && m.connected
        })
        .map(|m| m.member_id.clone())
        .next();

    if let Some(reason) = close_departed {
        room.send(departed, json_bytes(&bye_json(reason)));
        room.close_with(departed, 1000, reason);
    }
    state.members.remove(departed);

    match candidate {
        Some(next) => {
            if let Err(err) = state.set_host(&next) {
                tracing::warn!(%err, "could not promote a Mochy host");
                return Some("host_left".into());
            }
            if state
                .members
                .get(&next)
                .is_some_and(|m| m.origin == Origin::Mochy)
            {
                let key = state.host_key.clone();
                room.send(&next, host_frame(&key));
            }
            publish_members(state, room);
            check_barrier(state, room, code, now);
            sync::host_changed(state, room, code, Origin::Mochy);
            None
        }
        None => Some("host_left".into()),
    }
}

/// End the room: tell every protocol, close the sockets, drop the party.
pub fn end_room(app: &AppState, party: &Party, reason: &str, except: Option<&str>) {
    let room = app.hub.room(party.code());
    sync::end_room(&room, party.code(), reason, except);
    app.store.drop_party(party.code());
}

// ---------------------------------------------------------------------------
// Connection peers
// ---------------------------------------------------------------------------

pub struct Peer {
    pub member_id: Option<String>,
    pub spectator: bool,
    /// Key this connection is registered under. Members use their member id;
    /// spectators get a synthetic one so room-wide farewells still reach them.
    pub conn_key: Option<String>,
    pub conn_id: Option<u64>,
    pub burst: VecDeque<i64>,
    pub opened_at: i64,
    pub hello_done: bool,
}

/// What the socket must do after one message was handled.
#[derive(Debug, Clone)]
pub enum Close {
    /// Finish this socket only.
    Socket { code: u16, reason: String },
    /// Finish this socket and end the room for everyone else.
    Room {
        code: u16,
        reason: String,
        end: String,
    },
}

impl Close {
    fn socket(code: u16, reason: &str) -> Self {
        Self::Socket {
            code,
            reason: reason.to_string(),
        }
    }
}

impl Peer {
    pub fn new(opened_at: i64) -> Self {
        Self {
            member_id: None,
            spectator: false,
            conn_key: None,
            conn_id: None,
            burst: VecDeque::new(),
            opened_at,
            hello_done: false,
        }
    }
}

/// Everything one WebSocket task owns.
pub struct Link {
    pub direct_tx: mpsc::Sender<Bytes>,
    pub shutdown_tx: watch::Sender<Shutdown>,
}

// ---------------------------------------------------------------------------
// Message handling
// ---------------------------------------------------------------------------

/// Handle one raw Mochy text message. Returns a close code and reason when the
/// socket must finish. Direct messages to this socket are pushed to `direct`;
/// shared messages are broadcast through `room`.
#[allow(clippy::too_many_arguments)]
pub fn handle_message(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    peer: &mut Peer,
    link: &Link,
    raw: &str,
    now: i64,
    config: &Config,
    direct: &mut Vec<Value>,
    fanout: &mut broadcast::Receiver<Bytes>,
) -> Option<Close> {
    while peer
        .burst
        .front()
        .is_some_and(|at| now - *at >= BURST_WINDOW_MS)
    {
        peer.burst.pop_front();
    }
    peer.burst.push_back(now);
    if peer.burst.len() > BURST_LIMIT || raw.encode_utf16().count() > MAX_MESSAGE_CHARS {
        direct.push(bye_json("too_fast"));
        return Some(Close::socket(4008, "too_fast"));
    }

    let msg: Value = match serde_json::from_str(raw) {
        Ok(Value::Object(map)) => Value::Object(map),
        _ => {
            direct.push(error_json("bad_message", None));
            return None;
        }
    };
    let Some(kind) = msg_str(&msg, "t").map(str::to_string) else {
        direct.push(error_json("bad_message", None));
        return None;
    };

    if kind == "ping" {
        direct.push(json!({"t": "pong", "t0": msg_long(&msg, "t0").unwrap_or(0), "ts": now}));
        return None;
    }

    if peer.member_id.is_none() && !peer.spectator {
        if kind != "hello" {
            direct.push(error_json("say_hello_first", None));
            return None;
        }
        return hello(
            state, room, code, peer, link, &msg, now, config, direct, fanout,
        );
    }

    if peer.spectator {
        direct.push(error_json("spectator", Some(&kind)));
        return None;
    }

    let member_id = peer.member_id.clone().unwrap_or_default();
    let Some(member) = state.members.get(&member_id) else {
        direct.push(bye_json("gone"));
        return Some(Close::socket(4004, "gone"));
    };
    let is_host = member.is_host;
    let member_name = member.display_name.clone();

    match kind.as_str() {
        "seat" => {
            seat(
                state,
                room,
                &member_id,
                msg.get("seat").or_else(|| msg.get("index")),
                direct,
            );
            return None;
        }
        "pos" => {
            move_pos(state, room, &member_id, &msg, direct);
            return None;
        }
        "ready" => {
            ready(state, room, code, &member_id, msg_long(&msg, "rev"), now);
            return None;
        }
        "suggest" => {
            suggest(
                state,
                room,
                code,
                &member_id,
                &member_name,
                msg.get("track"),
                config,
                direct,
            );
            return None;
        }
        "leave" => return leave(state, room, code, &member_id, now),
        _ => {}
    }

    // Playback is unified across protocols; moderation stays host-only.
    let playback_command = matches!(kind.as_str(), "play" | "state" | "next");
    let allowed = if playback_command {
        state.may_control(&member_id)
    } else {
        is_host
    };
    if !allowed {
        direct.push(error_json("not_host", Some(&kind)));
        return None;
    }

    match kind.as_str() {
        "play" => play(state, room, code, &member_id, &msg, now, config, direct),
        "state" => host_state(state, room, code, &msg, now, direct),
        "next" => {
            state.next_track = msg
                .get("track")
                .filter(|value| !value.is_null())
                .and_then(clean_track);
            publish_next(state, room);
        }
        "settings" => settings(state, room, code, &msg, config, direct),
        "transfer" => transfer(state, room, code, msg_str(&msg, "memberId"), direct),
        "kick" => kick(
            state,
            room,
            code,
            &member_id,
            msg_str(&msg, "memberId"),
            now,
        ),
        "unsuggest" => unsuggest(state, room, msg_str(&msg, "id")),
        "end" => {
            direct.push(bye_json("ended"));
            return Some(Close::Room {
                code: 1000,
                reason: "ended".into(),
                end: "ended".into(),
            });
        }
        _ => direct.push(error_json("unknown", Some(&kind))),
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn hello(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    peer: &mut Peer,
    link: &Link,
    msg: &Value,
    now: i64,
    config: &Config,
    direct: &mut Vec<Value>,
    fanout: &mut broadcast::Receiver<Bytes>,
) -> Option<Close> {
    let version = msg_long(msg, "v").unwrap_or(0);
    if version != PROTOCOL_VERSION {
        direct.push(error_json("old_protocol", Some("hello")));
        direct.push(bye_json("old_protocol"));
        return Some(Close::socket(4003, "old_protocol"));
    }
    if let Some(password) = &state.password {
        let given = msg_str(msg, "password").unwrap_or("");
        if !bool::from(given.as_bytes().ct_eq(password.as_bytes())) {
            direct.push(error_json("bad_password", Some("hello")));
            direct.push(bye_json("bad_password"));
            return Some(Close::socket(4003, "bad_password"));
        }
    }
    if msg.get("spectate").and_then(Value::as_bool) == Some(true) {
        peer.spectator = true;
        peer.hello_done = true;
        let key = format!("spec-{}", codes::random_hex(4).unwrap_or_default());
        let conn_id = room.register(
            key.clone(),
            Origin::Mochy,
            link.direct_tx.clone(),
            link.shutdown_tx.clone(),
        );
        peer.conn_key = Some(key);
        peer.conn_id = Some(conn_id);
        direct.push(welcome_json(state, code, None, now));
        return None;
    }

    let name = msg_str(msg, "name")
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| take_chars(name, 32))
        .unwrap_or_else(|| "Guest".into());
    let handle = msg_str(msg, "handle")
        .map(|h| h.trim().to_lowercase())
        .filter(|h| valid_handle(h));
    let avatar = msg_str(msg, "avatar")
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .filter(|a| a.len() <= 1000 && (a.starts_with("http://") || a.starts_with("https://")))
        .map(str::to_string);
    let provided_key = msg_str(msg, "hostKey").unwrap_or("");
    let is_host = !state.host_key.is_empty() && provided_key == state.host_key;
    let rejoin_id = msg_str(msg, "memberId");

    let existing = if is_host {
        state.host().map(|m| m.member_id.clone())
    } else {
        rejoin_id.and_then(|id| {
            state
                .members
                .values()
                .find(|m| {
                    m.member_id == id && m.origin == Origin::Mochy && !m.is_host && !m.pending
                })
                .map(|m| m.member_id.clone())
        })
    };

    let member_id = if let Some(id) = existing {
        room.send(&id, json_bytes(&bye_json("replaced")));
        room.close_with(&id, 1000, "replaced");
        if let Some(member) = state.members.get_mut(&id) {
            member.display_name = name;
            member.handle = handle;
            member.avatar_url = avatar;
            member.away_since_ms = None;
            member.connected = true;
            member.last_seen_ms = now;
        }
        id
    } else {
        if state.occupied() >= state.max_members {
            direct.push(error_json("room_full", Some("hello")));
            direct.push(bye_json("room_full"));
            return Some(Close::socket(4003, "room_full"));
        }
        let make_host = is_host || state.host().is_none();
        let mut spec = MemberSpec::new(Origin::Mochy, name);
        spec.handle = handle;
        spec.avatar_url = avatar;
        spec.is_host = make_host;
        if make_host {
            spec.host_key = Some(state.host_key.clone());
        }
        match state.add_member(
            spec,
            config.control_rate_per_second,
            config.frame_rate_per_second,
        ) {
            Ok(id) => {
                if make_host && !is_host {
                    direct.push(json!({"t": "host", "hostKey": state.host_key}));
                }
                id
            }
            Err(err) => {
                direct.push(error_json(err.code, Some("hello")));
                direct.push(bye_json(err.code));
                return Some(Close::socket(4003, err.code));
            }
        }
    };

    peer.member_id = Some(member_id.clone());
    peer.hello_done = true;
    state.empty_since_ms = None;
    state.touch();

    let conn_id = room.register(
        member_id.clone(),
        Origin::Mochy,
        link.direct_tx.clone(),
        link.shutdown_tx.clone(),
    );
    peer.conn_key = Some(member_id.clone());
    peer.conn_id = Some(conn_id);

    direct.push(welcome_json(state, code, Some(&member_id), now));
    publish_members(state, room);
    // Drop anything broadcast before this join; the welcome is the client's
    // first room message.
    while fanout.try_recv().is_ok() {}
    sync::after_member_join(state, room, code, Origin::Mochy);
    None
}

fn seat(
    state: &mut PartyState,
    room: &Room,
    member_id: &str,
    raw: Option<&Value>,
    direct: &mut Vec<Value>,
) {
    if !state.room_based {
        direct.push(error_json("not_room_based", Some("seat")));
        return;
    }
    let index = match raw {
        None | Some(Value::Null) => None,
        Some(value) => match as_long(value) {
            Some(index) if index >= 0 && (index as usize) < state.max_members => {
                Some(index as usize)
            }
            _ => {
                direct.push(error_json("bad_seat", Some("seat")));
                return;
            }
        },
    };
    if let Some(index) = index {
        if state
            .members
            .values()
            .any(|m| m.member_id != member_id && m.seat == Some(index))
        {
            direct
                .push(json!({"t": "error", "code": "seat_taken", "about": "seat", "index": index}));
            return;
        }
    }
    if let Some(member) = state.members.get_mut(member_id) {
        member.seat = index;
        member.pos = None;
    }
    publish_members(state, room);
}

fn move_pos(
    state: &mut PartyState,
    room: &Room,
    member_id: &str,
    msg: &Value,
    direct: &mut Vec<Value>,
) {
    if !state.room_based {
        direct.push(error_json("not_room_based", Some("pos")));
        return;
    }
    let (Some(x), Some(z)) = (msg_double(msg, "x"), msg_double(msg, "z")) else {
        direct.push(error_json("bad_pos", Some("pos")));
        return;
    };
    if !x.is_finite() || !z.is_finite() {
        direct.push(error_json("bad_pos", Some("pos")));
        return;
    }
    let x = (x.clamp(-1.0, 1.0) * 1000.0).round() / 1000.0;
    let z = (z.clamp(-1.0, 1.0) * 1000.0).round() / 1000.0;
    let yaw = msg_double(msg, "yaw")
        .filter(|yaw| yaw.is_finite())
        .map(|yaw| (yaw.clamp(-180.0, 180.0) * 10.0).round() / 10.0);
    let pos = RoomPos { x, z, yaw };
    if let Some(member) = state.members.get_mut(member_id) {
        member.pos = Some(pos);
    }
    broadcast(
        room,
        json!({"t": "pos", "memberId": member_id, "pos": pos_json(&pos)}),
    );
}

fn ready(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    member_id: &str,
    rev: Option<i64>,
    now: i64,
) {
    if !state.waiting {
        return;
    }
    if rev != Some(state.play_rev) {
        return;
    }
    state.barrier_ready.insert(member_id.to_string());
    check_barrier(state, room, code, now);
}

#[allow(clippy::too_many_arguments)]
fn play(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    member_id: &str,
    msg: &Value,
    now: i64,
    config: &Config,
    direct: &mut Vec<Value>,
) {
    let Some(track) = msg.get("track").and_then(clean_track) else {
        direct.push(error_json("bad_track", Some("play")));
        return;
    };
    let position = msg_long(msg, "positionMs").unwrap_or(0).max(0);
    let member_name = state.members.get(member_id).map(|m| m.display_name.clone());
    state.playback.set_track(
        Some(member_id),
        Some(track),
        position,
        false,
        None,
        member_name.as_deref(),
        config,
    );
    state.play_rev += 1;
    state.waiting = true;
    state.barrier_since_ms = Some(now);
    state.barrier_ready.clear();
    publish_playback(state, room);
    sync::playback_after(state, room, code, Origin::Mochy, false);
}

fn host_state(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    msg: &Value,
    now: i64,
    direct: &mut Vec<Value>,
) {
    if msg_long(msg, "rev") != Some(state.play_rev) {
        direct.push(error_json("old_rev", Some("state")));
        return;
    }
    if state.waiting {
        return;
    }
    let speed = msg_double(msg, "speed").unwrap_or(state.playback.speed);
    let position = msg_long(msg, "positionMs").unwrap_or(0).max(0);
    let playing = msg.get("playing").and_then(Value::as_bool) == Some(true);
    state.playback.reanchor(position, playing, speed, now);
    publish_playback(state, room);
    sync::playback_after(state, room, code, Origin::Mochy, false);
}

fn settings(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    msg: &Value,
    config: &Config,
    direct: &mut Vec<Value>,
) {
    if let Some(wanted) = msg_long(msg, "size") {
        let floor = 2i64.max(state.occupied() as i64);
        if wanted < floor || wanted > config.mochy_max_room_size as i64 {
            direct.push(error_json("bad_size", Some("settings")));
            return;
        }
        state.max_members = wanted as usize;
    }
    if let Some(room_based) = msg.get("roomBased").and_then(Value::as_bool) {
        state.room_based = room_based;
    }
    let size = state.max_members;
    let room_based = state.room_based;
    for member in state.members.values_mut() {
        if !room_based || member.seat.is_some_and(|seat| seat >= size) {
            member.seat = None;
        }
        if !room_based {
            member.pos = None;
        }
    }
    publish_settings(state, room);
    sync::after_settings(state, room, code);
}

#[allow(clippy::too_many_arguments)]
fn suggest(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    member_id: &str,
    member_name: &str,
    raw: Option<&Value>,
    config: &Config,
    direct: &mut Vec<Value>,
) {
    let Some(track) = raw.and_then(clean_track) else {
        direct.push(error_json("bad_track", Some("suggest")));
        return;
    };
    // A BitChord host has no suggestion screen; queue it for them.
    if state.host_origin() == Origin::Bitchord
        && sync::auto_queue(state, room, code, track.clone(), config)
    {
        return;
    }
    if state.suggestions.len() >= MAX_SUGGESTIONS {
        direct.push(error_json("suggestions_full", Some("suggest")));
        return;
    }
    let id = codes::random_hex(8).unwrap_or_default();
    state.suggestions.push(crate::party::Suggestion {
        id: id.clone(),
        track: track.clone(),
        by: member_id.to_string(),
        by_name: member_name.to_string(),
    });
    publish_suggestions(state, room);
    // A Metrolist host reviews suggestions through its own message flow.
    if state.host_origin() == Origin::Metrolist {
        if let Some(host) = state.host().map(|m| m.member_id.clone()) {
            room.send(
                &host,
                crate::metrolist::envelope(
                    crate::pb::SUGGESTION_RECEIVED,
                    &crate::pb::suggestion_received(
                        &id,
                        member_id,
                        member_name,
                        &crate::metrolist::track_info(&track),
                    ),
                    0,
                ),
            );
        }
    }
}

fn unsuggest(state: &mut PartyState, room: &Room, id: Option<&str>) {
    let Some(id) = id else { return };
    let before = state.suggestions.len();
    state.suggestions.retain(|s| s.id != id);
    if state.suggestions.len() != before {
        publish_suggestions(state, room);
    }
}

fn transfer(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    target: Option<&str>,
    direct: &mut Vec<Value>,
) {
    let Some(target) = target else {
        return;
    };
    let valid = state
        .members
        .get(target)
        .is_some_and(|m| !m.is_host && !m.pending && m.away_since_ms.is_none());
    if !valid {
        direct.push(json!({"t": "error", "code": "no_such_member", "about": "transfer"}));
        return;
    }
    if let Err(err) = state.set_host(target) {
        tracing::warn!(%err, "Mochy transfer failed");
        return;
    }
    let key = state.host_key.clone();
    if state
        .members
        .get(target)
        .is_some_and(|m| m.origin == Origin::Mochy)
    {
        room.send(target, host_frame(&key));
    }
    publish_members(state, room);
    sync::host_changed(state, room, code, Origin::Mochy);
}

fn kick(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    from: &str,
    target: Option<&str>,
    now: i64,
) {
    let Some(target) = target else { return };
    if target == from {
        return;
    }
    let Some(member) = state.members.get(target) else {
        return;
    };
    if member.is_host {
        return;
    }
    let origin = member.origin;
    state.members.remove(target);
    match origin {
        Origin::Mochy => {
            room.send(target, bye_frame("kicked"));
            room.close_with(target, 4003, "kicked");
        }
        Origin::Bitchord => {
            room.send(
                target,
                crate::wire::bye_frame_bytes(
                    "kicked",
                    Some("The host removed you from this party."),
                ),
            );
            room.close(target);
        }
        Origin::Metrolist => {
            room.send(
                target,
                crate::metrolist::envelope(
                    crate::pb::KICKED,
                    &crate::pb::kicked("You have been kicked from the room"),
                    0,
                ),
            );
            room.close_with(target, 1000, "kicked");
        }
    }
    mark_empty(state, now);
    publish_members(state, room);
    sync::member_removed_after(state, room, code, Origin::Mochy);
}

/// A Mochy socket went away: keep the member's seat for the grace period.
pub fn disconnected(state: &mut PartyState, room: &Room, code: &str, member_id: &str, now: i64) {
    if let Some(member) = state.members.get_mut(member_id) {
        member.connected = false;
        member.away_since_ms = Some(now);
    }
    mark_empty(state, now);
    publish_members(state, room);
    check_barrier(state, room, code, now);
    sync::members_after(state, room, code, Origin::Mochy);
}

fn leave(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    member_id: &str,
    now: i64,
) -> Option<Close> {
    let is_host = state
        .members
        .get(member_id)
        .map(|m| m.is_host)
        .unwrap_or(false);
    if is_host {
        return match failover_or_end(state, room, code, member_id, Some("left"), now) {
            Some(reason) => Some(Close::Room {
                code: 1000,
                reason: "left".into(),
                end: reason,
            }),
            None => Some(Close::socket(1000, "left")),
        };
    }
    state.members.remove(member_id);
    mark_empty(state, now);
    publish_members(state, room);
    check_barrier(state, room, code, now);
    sync::member_removed_after(state, room, code, Origin::Mochy);
    Some(Close::socket(1000, "left"))
}

// ---------------------------------------------------------------------------
// Room tick
// ---------------------------------------------------------------------------

/// Advance Mochy timers for one party. Returns a reason when the room ended.
pub fn tick_party(state: &mut PartyState, room: &Room, code: &str, now: i64) -> Option<String> {
    let mut changed = false;

    let expired: Vec<String> = state
        .members
        .values()
        .filter(|m| {
            m.origin == Origin::Mochy
                && !m.is_host
                && m.away_since_ms
                    .is_some_and(|away| now - away >= GUEST_GRACE_MS)
        })
        .map(|m| m.member_id.clone())
        .collect();
    for id in expired {
        state.members.remove(&id);
        sync::member_removed_after(state, room, code, Origin::Mochy);
        changed = true;
    }

    let host_info = state
        .host()
        .map(|m| (m.member_id.clone(), m.away_since_ms, m.origin));
    if let Some((host_id, Some(away), Origin::Mochy)) = host_info {
        let candidate = state
            .members
            .values()
            .any(|m| !m.is_host && !m.pending && m.connected && m.away_since_ms.is_none());
        let timeout = if candidate {
            HOST_FAILOVER_MS
        } else {
            HOST_GRACE_MS
        };
        if now - away >= timeout {
            let ended = failover_or_end(state, room, code, &host_id, None, now);
            if let Some(reason) = ended {
                return Some(reason);
            }
        }
    }

    if state.waiting
        && state
            .barrier_since_ms
            .is_some_and(|since| now - since >= BARRIER_MS)
    {
        start_barrier(state, room, code, now);
    }

    if changed {
        publish_members(state, room);
        check_barrier(state, room, code, now);
    }

    // Metrolist sessions keep a room for up to 15 minutes so they can
    // reconnect; its own tick owns that timeout.
    if state.origin_count(Origin::Metrolist) == 0
        && state
            .empty_since_ms
            .is_some_and(|since| now - since >= EMPTY_ROOM_MS)
    {
        return Some("idle".into());
    }
    None
}

/// Tick every party that has Mochy listeners or Mochy room metadata.
pub fn tick_all(app: &AppState) {
    let now = clock::now_ms();
    for party in app.store.all() {
        let room = app.hub.room(party.code());
        let code = party.code().to_string();
        let reason = {
            let mut state = party.lock();
            if !has_mochy(&state) {
                None
            } else {
                tick_party(&mut state, &room, &code, now)
            }
        };
        if let Some(reason) = reason {
            end_room(app, &party, &reason, None);
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

fn json_response(status: StatusCode, value: Value) -> Response {
    (
        status,
        [(
            axum::http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )],
        serde_json::to_vec(&value).unwrap_or_default(),
    )
        .into_response()
}

fn socket_url(config: &Config, headers: &HeaderMap, path: &str) -> String {
    if let Some(origin) = &config.public_origin {
        if let Ok(url) = url::Url::parse(origin) {
            let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
            if let Some(host) = url.host_str() {
                let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
                return format!("{scheme}://{host}{port}{path}");
            }
        }
    }
    let forwarded_proto = config
        .trust_proxy
        .then(|| {
            headers
                .get("x-forwarded-proto")
                .and_then(|v| v.to_str().ok())
        })
        .flatten();
    let forwarded_host = config
        .trust_proxy
        .then(|| {
            headers
                .get("x-forwarded-host")
                .and_then(|v| v.to_str().ok())
        })
        .flatten();
    let host = forwarded_host
        .or_else(|| {
            headers
                .get(axum::http::header::HOST)
                .and_then(|v| v.to_str().ok())
        })
        .map(str::to_string)
        .unwrap_or_else(|| format!("localhost:{}", config.port));
    let secure = forwarded_proto.is_some_and(|p| p.eq_ignore_ascii_case("https"))
        || headers
            .get(ORIGIN)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|origin| origin.starts_with("https://"));
    format!("{}://{host}{path}", if secure { "wss" } else { "ws" })
}

pub async fn health(State(state): State<Arc<AppState>>) -> Response {
    json_response(
        StatusCode::OK,
        json!({
            "name": "Unified JAM Server",
            "protocol": PROTOCOL_VERSION,
            "mode": "rooms",
            "needsPassword": false,
            "maxRoomSize": state.config.mochy_max_room_size,
            "officialOnly": false,
            "appVerified": true,
        }),
    )
}

fn room_password(headers: &HeaderMap, body: Option<&Value>) -> Option<String> {
    headers
        .get("x-room-password")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| {
            body.and_then(|b| msg_str(b, "password"))
                .map(str::to_string)
        })
        .filter(|p| !p.is_empty())
}

pub async fn create_room(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ip = crate::routes::client_ip(&state, &headers, addr);
    if !state.create_limiter.allow(&ip) {
        return json_response(
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error": "rate_limited"}),
        );
    }
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(value @ Value::Object(_)) => value,
        _ => {
            return json_response(StatusCode::BAD_REQUEST, json!({"error": "bad_request"}));
        }
    };
    let size = msg_long(&parsed, "size").unwrap_or(4);
    if !(1..=state.config.mochy_max_room_size as i64).contains(&size) {
        return json_response(StatusCode::BAD_REQUEST, json!({"error": "bad_size"}));
    }
    let room_based = parsed
        .get("roomBased")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let password = room_password(&headers, Some(&parsed));

    let party = match state
        .store
        .create_with_limits(state.config.max_parties, size as usize)
    {
        Ok(party) => party,
        Err(err) => {
            return json_response(StatusCode::SERVICE_UNAVAILABLE, json!({"error": err.code}))
        }
    };
    let host_key = {
        let mut party_state = party.lock();
        party_state.room_based = room_based;
        party_state.password = password;
        party_state.max_members = size as usize;
        party_state.rotate_host_key()
    };
    let socket = socket_url(
        &state.config,
        &headers,
        &format!("/l2g/rooms/{}/ws", party.code()),
    );
    json_response(
        StatusCode::OK,
        json!({"code": party.code(), "socket": socket, "hostKey": host_key}),
    )
}

pub async fn get_room(
    State(state): State<Arc<AppState>>,
    Path(code): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(party) = state.store.get(&code) else {
        return json_response(StatusCode::NOT_FOUND, json!({"error": "no_such_room"}));
    };
    let (size, room_based, password) = {
        let party_state = party.lock();
        (
            party_state.max_members,
            party_state.room_based,
            party_state.password.clone(),
        )
    };
    if let Some(expected) = password {
        let given = headers
            .get("x-room-password")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !bool::from(given.as_bytes().ct_eq(expected.as_bytes())) {
            return json_response(StatusCode::FORBIDDEN, json!({"error": "bad_password"}));
        }
    }
    let socket = socket_url(
        &state.config,
        &headers,
        &format!("/l2g/rooms/{}/ws", party.code()),
    );
    json_response(
        StatusCode::OK,
        json!({"size": size, "roomBased": room_based, "socket": socket}),
    )
}

// ---------------------------------------------------------------------------
// WebSocket
// ---------------------------------------------------------------------------

pub async fn ws_handler(
    State(state): State<Arc<AppState>>,
    Path(code): Path<String>,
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
    let Some(party) = state.store.get(&code) else {
        return json_response(StatusCode::NOT_FOUND, json!({"error": "no_such_room"}));
    };
    ws.max_message_size(MAX_WS_BYTES)
        .max_frame_size(MAX_WS_BYTES)
        .on_upgrade(move |socket| run(socket, state, party))
        .into_response()
}

async fn send_json(sender: &mut Sink, value: &Value) -> Result<(), ()> {
    let text = serde_json::to_string(value).map_err(|_| ())?;
    let text = Utf8Bytes::from(text);
    write_text(sender, text).await
}

async fn write_text(sender: &mut Sink, text: Utf8Bytes) -> Result<(), ()> {
    use futures_util::SinkExt;
    let write = async { sender.send(Message::Text(text)).await.map_err(|_| ()) };
    match tokio::time::timeout(WRITE_TIMEOUT, write).await {
        Ok(result) => result,
        Err(_) => Err(()),
    }
}

async fn send_close(sender: &mut Sink, code: u16, reason: &str) {
    use futures_util::SinkExt;
    let frame = CloseFrame {
        code,
        reason: Utf8Bytes::from(reason.to_string()),
    };
    let _ = tokio::time::timeout(WRITE_TIMEOUT, sender.send(Message::Close(Some(frame)))).await;
}

type Sink = futures_util::stream::SplitSink<WebSocket, Message>;

async fn run(socket: WebSocket, state: Arc<AppState>, party: Arc<Party>) {
    use futures_util::StreamExt;
    let room = state.hub.room(party.code());
    let (mut sender, mut receiver) = socket.split();
    let (direct_tx, mut direct_rx) = mpsc::channel::<Bytes>(DIRECT_CAPACITY);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(Shutdown::default());
    let mut fanout = room.subscribe_mochy();
    let mut peer = Peer::new(clock::now_ms());
    let link = Link {
        direct_tx,
        shutdown_tx,
    };
    let hello_timeout = tokio::time::sleep(Duration::from_millis(HELLO_TIMEOUT_MS as u64));
    tokio::pin!(hello_timeout);

    loop {
        tokio::select! {
            biased;

            maybe = direct_rx.recv() => {
                match maybe {
                    Some(frame) => {
                        let Ok(text) = Utf8Bytes::try_from(frame) else { break };
                        if write_text(&mut sender, text).await.is_err() { break; }
                    }
                    None => break,
                }
            }

            changed = shutdown_rx.changed() => {
                let _ = changed;
                let shutdown = shutdown_rx.borrow().clone();
                if let Some(code) = shutdown.code {
                    send_close(&mut sender, code, &shutdown.reason).await;
                }
                break;
            }

            _ = &mut hello_timeout, if !peer.hello_done => {
                let direct = vec![bye_json("no_hello")];
                for value in direct { let _ = send_json(&mut sender, &value).await; }
                send_close(&mut sender, 4001, "no_hello").await;
                break;
            }

            received = fanout.recv() => {
                match received {
                    Ok(frame) => {
                        let Ok(text) = Utf8Bytes::try_from(frame) else { break };
                        if write_text(&mut sender, text).await.is_err() { break; }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // Fell behind the ring: re-state the room in full.
                        let snapshot = {
                            let party_state = party.lock();
                            resync_messages(&party_state)
                        };
                        for value in snapshot {
                            if send_json(&mut sender, &value).await.is_err() { return; }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }

            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let mut direct = Vec::new();
                        let close = {
                            let mut party_state = party.lock();
                            handle_message(
                                &mut party_state,
                                &room,
                                party.code(),
                                &mut peer,
                                &link,
                                text.as_str(),
                                clock::now_ms(),
                                &state.config,
                                &mut direct,
                                &mut fanout,
                            )
                        };
                        for value in direct {
                            if send_json(&mut sender, &value).await.is_err() { return; }
                        }
                        match close {
                            Some(Close::Socket { code, reason }) => {
                                send_close(&mut sender, code, &reason).await;
                                break;
                            }
                            Some(Close::Room { code, reason, end }) => {
                                send_close(&mut sender, code, &reason).await;
                                end_room(
                                    &state,
                                    &party,
                                    &end,
                                    peer.member_id.as_deref(),
                                );
                                break;
                            }
                            None => {}
                        }
                    }
                    Some(Ok(Message::Binary(_))) => {}
                    Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                }
            }
        }
    }

    if let (Some(conn_key), Some(conn_id)) = (peer.conn_key.clone(), peer.conn_id) {
        if room.detach(&conn_key, conn_id) {
            if let Some(member_id) = peer.member_id.clone() {
                let now = clock::now_ms();
                let mut party_state = party.lock();
                disconnected(&mut party_state, &room, party.code(), &member_id, now);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Hub;
    use crate::party::Party;
    use std::collections::HashMap;

    struct Client {
        peer: Peer,
        link: Link,
        direct_rx: mpsc::Receiver<Bytes>,
        shutdown_rx: watch::Receiver<Shutdown>,
        fanout: broadcast::Receiver<Bytes>,
        inbox: Vec<Value>,
        closed_code: Option<u16>,
        open: bool,
    }

    impl Client {
        fn new(room: &Room, now: i64) -> Self {
            let (direct_tx, direct_rx) = mpsc::channel(32);
            let (shutdown_tx, shutdown_rx) = watch::channel(Shutdown::default());
            Self {
                peer: Peer::new(now),
                link: Link {
                    direct_tx,
                    shutdown_tx,
                },
                direct_rx,
                shutdown_rx,
                fanout: room.subscribe_mochy(),
                inbox: Vec::new(),
                closed_code: None,
                open: true,
            }
        }

        fn drain(&mut self) {
            if !self.open {
                return;
            }
            while let Ok(frame) = self.direct_rx.try_recv() {
                if let Ok(value) = serde_json::from_slice(&frame) {
                    self.inbox.push(value);
                }
            }
            while let Ok(frame) = self.fanout.try_recv() {
                if let Ok(value) = serde_json::from_slice(&frame) {
                    self.inbox.push(value);
                }
            }
            if self.closed_code.is_none() {
                if let Some(code) = self.shutdown_rx.borrow().code {
                    self.closed_code = Some(code);
                }
            }
        }
    }

    fn drain_all(clients: &mut HashMap<String, Client>) {
        for client in clients.values_mut() {
            client.drain();
        }
    }

    fn json_eq(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
            (Value::String(x), Value::String(y)) => x == y,
            (Value::Bool(x), Value::Bool(y)) => x == y,
            (Value::Null, Value::Null) => true,
            (Value::Array(x), Value::Array(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(a, b)| json_eq(a, b))
            }
            (Value::Object(x), Value::Object(y)) => {
                x.len() == y.len()
                    && x.iter()
                        .all(|(k, v)| y.get(k).is_some_and(|other| json_eq(v, other)))
            }
            _ => false,
        }
    }

    fn matches(
        expected: &Value,
        actual: Option<&Value>,
        vars: &mut HashMap<String, Value>,
        now: i64,
    ) -> bool {
        let Some(actual) = actual else {
            return expected.is_null();
        };
        if let Value::String(word) = expected {
            if word == "$any" {
                return true;
            }
            if let Some(name) = word.strip_prefix("$save:") {
                vars.insert(name.to_string(), actual.clone());
                return true;
            }
            if let Some(rest) = word.strip_prefix("$now") {
                let offset = rest
                    .strip_prefix('+')
                    .and_then(|n| n.parse::<i64>().ok())
                    .unwrap_or(0);
                let value = actual
                    .as_i64()
                    .or_else(|| actual.as_f64().map(|f| f as i64));
                return value == Some(now + offset);
            }
            if let Some(saved) = vars.get(&word[1..]) {
                return json_eq(saved, actual);
            }
        }
        match expected {
            Value::Object(map) => {
                let Some(actual_map) = actual.as_object() else {
                    return false;
                };
                map.iter()
                    .all(|(key, value)| match (value, actual_map.get(key)) {
                        (Value::Null, None) => true,
                        (value, Some(actual)) => matches(value, Some(actual), vars, now),
                        _ => false,
                    })
            }
            Value::Array(items) => {
                let Some(actual_items) = actual.as_array() else {
                    return false;
                };
                actual_items.len() == items.len()
                    && items
                        .iter()
                        .zip(actual_items)
                        .all(|(e, a)| matches(e, Some(a), vars, now))
            }
            Value::Null => actual.is_null(),
            Value::String(text) => actual.as_str() == Some(text.as_str()),
            Value::Bool(value) => actual.as_bool() == Some(*value),
            Value::Number(number) => actual.as_f64() == number.as_f64(),
        }
    }

    fn fill(value: &Value, vars: &HashMap<String, Value>) -> Value {
        match value {
            Value::String(text) => {
                if let Some(rest) = text.strip_prefix('$') {
                    if let Some(saved) = vars.get(rest) {
                        return saved.clone();
                    }
                }
                value.clone()
            }
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| fill(item, vars)).collect())
            }
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), fill(value, vars)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn fixture_files() -> Vec<std::path::PathBuf> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/l2g");
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .expect("fixture directory")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .filter(|path| {
                // Official rooms depend on Discord-style sign-in, which this
                // deployment does not provide.
                path.file_name().and_then(|n| n.to_str()) != Some("09-official-members.json")
            })
            .collect();
        files.sort();
        files
    }

    fn run_fixture(path: &std::path::Path) {
        let raw = std::fs::read(path).unwrap();
        let fixture: Value = serde_json::from_slice(&raw).unwrap();
        let name = fixture["name"].as_str().unwrap_or("fixture");
        let setup = &fixture["room"];
        let size = setup["size"].as_i64().unwrap_or(4) as usize;
        let room_based = setup["roomBased"].as_bool().unwrap_or(false);
        let password = setup["password"].as_str().map(str::to_string);

        let party = Party::new("123456".into(), size);
        let hub = Hub::new(16);
        let room = hub.room("123456");
        let config = Config::default();
        let mut now = 1_000_000i64;
        let mut vars: HashMap<String, Value> = HashMap::new();
        let mut clients: HashMap<String, Client> = HashMap::new();
        let mut ended = false;

        let mut state = party.lock();
        state.host_key = "HOSTKEY".into();
        state.room_based = room_based;
        state.password = password;
        // The fixtures describe Mochy's native room, where only the host
        // drives playback. Unified JAM expresses that with the host lock, so
        // the fixtures run locked; the unlocked default is covered by the
        // socket tests in tests/unified.rs.
        state.host_only_control = true;

        for (index, step) in fixture["steps"].as_array().unwrap().iter().enumerate() {
            let step = step.as_object().unwrap();
            let where_ = format!("{name} step {}", index + 1);
            if let Some(client_name) = step.get("open").and_then(Value::as_str) {
                clients.insert(client_name.to_string(), Client::new(&room, now));
            } else if let Some(client_name) = step.get("send").and_then(Value::as_str) {
                let raw = fill(step.get("msg").unwrap(), &vars).to_string();
                let client = clients.get_mut(client_name).unwrap();
                let mut direct = Vec::new();
                let close = {
                    let Client {
                        peer,
                        link,
                        fanout,
                        inbox,
                        ..
                    } = client;
                    let close = handle_message(
                        &mut state,
                        &room,
                        "123456",
                        peer,
                        link,
                        &raw,
                        now,
                        &config,
                        &mut direct,
                        fanout,
                    );
                    for value in direct {
                        inbox.push(value);
                    }
                    close
                };
                match close {
                    Some(Close::Socket { code, .. }) => client.closed_code = Some(code),
                    Some(Close::Room { code, end, .. }) => {
                        client.closed_code = Some(code);
                        sync::end_room(&room, "123456", &end, client.peer.member_id.as_deref());
                        ended = true;
                    }
                    None => {}
                }
                drain_all(&mut clients);
            } else if let Some(client_name) = step.get("expect").and_then(Value::as_str) {
                let expected = step.get("msg").unwrap();
                let client = clients.get_mut(client_name).unwrap();
                let mut found = None;
                for (index, actual) in client.inbox.iter().enumerate() {
                    let mut scratch = vars.clone();
                    if matches(expected, Some(actual), &mut scratch, now) {
                        found = Some((index, scratch));
                        break;
                    }
                }
                match found {
                    Some((index, scratch)) => {
                        vars = scratch;
                        client.inbox.drain(..=index);
                    }
                    None => panic!(
                        "{where_}: no message matched {expected}\ninbox: {:?}",
                        client.inbox
                    ),
                }
            } else if let Some(client_name) = step.get("none").and_then(Value::as_str) {
                let kind = step.get("t").and_then(Value::as_str).unwrap();
                let client = clients.get(client_name).unwrap();
                assert!(
                    client
                        .inbox
                        .iter()
                        .all(|m| m.get("t").and_then(Value::as_str) != Some(kind)),
                    "{where_}: unexpected {kind} in {client_name}: {:?}",
                    client.inbox
                );
            } else if let Some(client_name) = step.get("close").and_then(Value::as_str) {
                let client = clients.get_mut(client_name).unwrap();
                client.open = false;
                let member_id = client.peer.member_id.clone();
                let conn_key = client.peer.conn_key.clone();
                let conn_id = client.peer.conn_id;
                if let (Some(conn_key), Some(conn_id)) = (conn_key, conn_id) {
                    room.detach(&conn_key, conn_id);
                }
                if let Some(member_id) = member_id {
                    disconnected(&mut state, &room, "123456", &member_id, now);
                }
                drain_all(&mut clients);
            } else if let Some(client_name) = step.get("closed").and_then(Value::as_str) {
                let code = step["code"].as_i64().unwrap_or(0) as u16;
                let client = clients.get(client_name).unwrap();
                assert_eq!(
                    client.closed_code,
                    Some(code),
                    "{where_}: wrong close code for {client_name}"
                );
            } else if let Some(advance) = step.get("advance") {
                now += advance.as_i64().unwrap();
                for _ in 0..20 {
                    if ended {
                        break;
                    }
                    if let Some(reason) = tick_party(&mut state, &room, "123456", now) {
                        sync::end_room(&room, "123456", &reason, None);
                        ended = true;
                        break;
                    }
                }
                drain_all(&mut clients);
            } else {
                panic!("{where_}: unknown step {step:?}");
            }
        }
    }

    #[test]
    fn mochy_protocol_fixtures() {
        for path in fixture_files() {
            run_fixture(&path);
        }
    }

    #[test]
    fn code_aliases_resolve_to_one_room() {
        assert_eq!(crate::party::PartyStore::resolve("12345600"), "123456");
        assert_eq!(crate::party::PartyStore::resolve("123-456"), "123456");
        assert_eq!(crate::party::PartyStore::resolve("123456"), "123456");
    }

    #[test]
    fn track_cleaning_matches_the_client() {
        let raw = serde_json::json!({
            "yt": "dQw4w9WgXcQ",
            "title": "  Song  ",
            "artists": [" A ", "", "B"],
            "durationMs": 0,
            "thumb": "http://insecure",
        });
        let track = clean_track(&raw).unwrap();
        assert_eq!(track.video_id, "dQw4w9WgXcQ");
        assert_eq!(track.title, "Song");
        assert_eq!(track.artists, vec!["A".to_string(), "B".to_string()]);
        assert_eq!(track.artist, "A");
        assert_eq!(track.duration_ms, None);
        assert_eq!(track.thumbnail_url, None);

        assert!(clean_track(&serde_json::json!({"title": "   "})).is_none());
        assert!(clean_track(&serde_json::json!({"artists": []})).is_none());
    }
}
