//! Serialization of the exact camelCase wire format used by the Android app.
//!
//! Frames are serialized once per party, never once per socket, and travel as
//! [`bytes::Bytes`] so a fan-out is a refcount bump rather than a copy.

use std::borrow::Cow;

use bytes::Bytes;
use serde::Serialize;
use serde_json::Value;

use crate::party::{Member, PartyState, PlaybackState, Track};
use crate::protocol;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackWire<'a> {
    pub seq: i64,
    pub track: Option<&'a Track>,
    pub queue_seq: i64,
    pub queue_index: i64,
    pub queue_length: usize,
    pub is_playing: bool,
    pub position_ms: i64,
    pub anchor_ms: i64,
    pub effective_position_ms: i64,
    pub updated_by: Option<&'a str>,
    pub started_by: Option<&'a str>,
    pub started_by_name: Option<&'a str>,
    pub autoplay_enabled: bool,
    pub updated_at_ms: i64,
}

impl<'a> PlaybackWire<'a> {
    fn new(playback: &'a PlaybackState, server_ms: i64) -> Self {
        Self {
            seq: playback.seq,
            track: playback.track.as_ref(),
            queue_seq: playback.queue_seq,
            queue_index: playback.queue_index,
            queue_length: playback.queue.len(),
            is_playing: playback.is_playing,
            position_ms: playback.position_ms,
            anchor_ms: playback.anchor_ms,
            effective_position_ms: playback.position_at(server_ms),
            updated_by: playback.updated_by.as_deref(),
            started_by: playback.started_by.as_deref(),
            started_by_name: playback.started_by_name.as_deref(),
            autoplay_enabled: playback.autoplay_enabled,
            updated_at_ms: playback.updated_at_ms,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueWire<'a> {
    pub seq: i64,
    pub index: i64,
    pub items: &'a [Track],
}

impl<'a> QueueWire<'a> {
    fn new(playback: &'a PlaybackState) -> Self {
        Self {
            seq: playback.queue_seq,
            index: playback.queue_index,
            items: &playback.queue,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberWire<'a> {
    pub member_id: &'a str,
    pub user_id: &'a str,
    pub display_name: &'a str,
    pub avatar_url: Option<&'a str>,
    pub is_host: bool,
    pub connected: bool,
    pub joined_at_ms: i64,
    pub last_seen_ms: i64,
}

impl<'a> MemberWire<'a> {
    pub fn new(member: &'a Member) -> Self {
        Self {
            member_id: &member.member_id,
            user_id: &member.user_id,
            display_name: &member.display_name,
            avatar_url: member.avatar_url.as_deref(),
            is_host: member.is_host,
            connected: member.connected,
            joined_at_ms: member.joined_at_ms,
            last_seen_ms: member.last_seen_ms,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartyWire<'a> {
    pub code: &'a str,
    pub created_at_ms: i64,
    pub max_members: usize,
    pub host_only_control: bool,
    pub members: Vec<MemberWire<'a>>,
    pub playback: PlaybackWire<'a>,
    pub queue: QueueWire<'a>,
    pub server_ms: i64,
}

impl<'a> PartyWire<'a> {
    pub fn new(state: &'a PartyState, code: &'a str, server_ms: i64) -> Self {
        let mut members: Vec<&Member> = state.members.values().collect();
        members.sort_by(|a, b| {
            a.joined_at_ms
                .cmp(&b.joined_at_ms)
                .then_with(|| a.member_id.cmp(&b.member_id))
        });
        Self {
            code,
            created_at_ms: state.created_at_ms,
            max_members: state.max_members,
            host_only_control: state.host_only_control,
            members: members.into_iter().map(MemberWire::new).collect(),
            playback: PlaybackWire::new(&state.playback, server_ms),
            queue: QueueWire::new(&state.playback),
            server_ms,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateFrame<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub playback: PlaybackWire<'a>,
    pub server_ms: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueFrame<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub queue: QueueWire<'a>,
    pub server_ms: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MembersFrame<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub members: Vec<MemberWire<'a>>,
    pub max_members: usize,
    pub host_only_control: bool,
    pub server_ms: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WelcomeFrame<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub you: MemberWire<'a>,
    pub party: PartyWire<'a>,
    pub server_ms: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateResponse<'a> {
    pub code: &'a str,
    pub token: &'a str,
    pub you: MemberWire<'a>,
    pub party: PartyWire<'a>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PongFrame {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub client_ms: Value,
    pub server_ms: i64,
}

#[derive(Debug, Serialize)]
pub struct ErrorFrame<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub error: &'a str,
    pub message: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ByeFrame<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub reason: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<&'a str>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityFrame<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub action: &'a str,
    pub by: &'a str,
    pub detail: Cow<'a, str>,
    pub at_ms: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview<'a> {
    pub code: &'a str,
    pub host_name: &'a str,
    pub member_count: usize,
    pub max_members: usize,
    pub is_full: bool,
    pub members: Vec<PreviewMember<'a>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewMember<'a> {
    pub display_name: &'a str,
    pub avatar_url: Option<&'a str>,
    pub is_host: bool,
}

/// Serialize a frame. The types above cannot fail to serialize.
#[inline]
pub fn encode<T: Serialize>(value: &T) -> Bytes {
    encode_capacity(value, 256)
}

/// Serialize into a buffer sized for the expected frame. A state or queue
/// frame that grows past the guess still works, it just reallocates once.
#[inline]
fn encode_capacity<T: Serialize>(value: &T, capacity: usize) -> Bytes {
    let mut buf = Vec::with_capacity(capacity);
    serde_json::to_writer(&mut buf, value).expect("wire frame is serializable");
    Bytes::from(buf)
}

pub fn state_frame_bytes(state: &PartyState, server_ms: i64) -> Bytes {
    encode_capacity(
        &StateFrame {
            kind: protocol::FRAME_STATE,
            playback: PlaybackWire::new(&state.playback, server_ms),
            server_ms,
        },
        768,
    )
}

pub fn queue_frame_bytes(state: &PartyState, server_ms: i64) -> Bytes {
    encode_capacity(
        &QueueFrame {
            kind: protocol::FRAME_QUEUE,
            queue: QueueWire::new(&state.playback),
            server_ms,
        },
        128 + state.playback.queue.len() * 192,
    )
}

pub fn members_frame_bytes(state: &PartyState, server_ms: i64) -> Bytes {
    let mut members: Vec<&Member> = state.members.values().collect();
    members.sort_by(|a, b| {
        a.joined_at_ms
            .cmp(&b.joined_at_ms)
            .then_with(|| a.member_id.cmp(&b.member_id))
    });
    encode_capacity(
        &MembersFrame {
            kind: protocol::FRAME_MEMBERS,
            members: members.into_iter().map(MemberWire::new).collect(),
            max_members: state.max_members,
            host_only_control: state.host_only_control,
            server_ms,
        },
        128 + state.members.len() * 320,
    )
}

pub fn welcome_frame_bytes(
    state: &PartyState,
    code: &str,
    member_id: &str,
    server_ms: i64,
) -> Option<Bytes> {
    let member = state.members.get(member_id)?;
    Some(encode_capacity(
        &WelcomeFrame {
            kind: protocol::FRAME_WELCOME,
            you: MemberWire::new(member),
            party: PartyWire::new(state, code, server_ms),
            server_ms,
        },
        512 + state.playback.queue.len() * 192 + state.members.len() * 320,
    ))
}

pub fn pong_frame_bytes(client_ms: Value, server_ms: i64) -> Bytes {
    encode_capacity(
        &PongFrame {
            kind: protocol::FRAME_PONG,
            client_ms,
            server_ms,
        },
        96,
    )
}

pub fn error_frame_bytes(code: &str, message: &str) -> Bytes {
    encode_capacity(
        &ErrorFrame {
            kind: protocol::FRAME_ERROR,
            error: code,
            message,
        },
        128 + code.len() + message.len(),
    )
}

pub fn bye_frame_bytes(reason: &str, message: Option<&str>) -> Bytes {
    encode_capacity(
        &ByeFrame {
            kind: protocol::FRAME_BYE,
            reason,
            message,
        },
        96 + message.map(str::len).unwrap_or(0),
    )
}

pub fn activity_frame_bytes(
    state: &PartyState,
    member_id: &str,
    action: &str,
    input: &serde_json::Map<String, Value>,
    server_ms: i64,
) -> Bytes {
    let by = state
        .members
        .get(member_id)
        .map(|m| m.display_name.as_str())
        .unwrap_or("");
    let detail = activity_detail(action, input);
    let capacity = 160 + by.len() + detail.len();
    encode_capacity(
        &ActivityFrame {
            kind: protocol::FRAME_ACTIVITY,
            action,
            by,
            detail,
            at_ms: server_ms,
        },
        capacity,
    )
}

fn track_title(raw: Option<&Value>) -> Option<&str> {
    raw.and_then(Value::as_object)
        .and_then(|object| object.get("title"))
        .and_then(Value::as_str)
        .filter(|title| !title.is_empty())
}

fn activity_detail<'a>(action: &'a str, frame: &'a serde_json::Map<String, Value>) -> Cow<'a, str> {
    match action {
        protocol::ACTION_SET_TRACK => track_title(frame.get("track"))
            .map(|title| Cow::Owned(format!("Changed the song to \"{title}\"")))
            .unwrap_or(Cow::Borrowed(action)),
        protocol::ACTION_QUEUE_ADD => {
            let tracks = frame.get("tracks").and_then(Value::as_array);
            match tracks
                .and_then(|items| items.first())
                .and_then(|value| track_title(Some(value)))
            {
                Some(title) => {
                    let count = tracks.map(|items| items.len()).unwrap_or(0);
                    if count == 1 {
                        Cow::Owned(format!("Added \"{title}\" to the queue"))
                    } else {
                        Cow::Owned(format!(
                            "Added \"{title}\" and {} more to the queue",
                            count - 1
                        ))
                    }
                }
                None => Cow::Borrowed(action),
            }
        }
        protocol::ACTION_SET_QUEUE => {
            let count = frame
                .get("queue")
                .and_then(Value::as_array)
                .map(|q| q.len())
                .unwrap_or(0);
            Cow::Owned(format!("Replaced the queue with {count} tracks"))
        }
        protocol::ACTION_QUEUE_REMOVE => Cow::Borrowed("Removed a track from the queue"),
        protocol::ACTION_QUEUE_CLEAR => Cow::Borrowed("Cleared upcoming tracks"),
        protocol::ACTION_QUEUE_MOVE => Cow::Borrowed("Reordered the upcoming queue"),
        protocol::ACTION_NEXT => Cow::Borrowed("Skipped to the next song"),
        protocol::ACTION_PREVIOUS => Cow::Borrowed("Went back to the previous song"),
        protocol::ACTION_PLAY => Cow::Borrowed("Started playback"),
        protocol::ACTION_PAUSE => Cow::Borrowed("Paused playback"),
        protocol::ACTION_SEEK => Cow::Borrowed("Changed the playback position"),
        protocol::ACTION_KICK => Cow::Borrowed("Removed a listener from the party"),
        protocol::ACTION_SET_MAX_MEMBERS => Cow::Borrowed("Changed the party size"),
        protocol::ACTION_SET_AUTOPLAY => Cow::Borrowed("Changed AutoPlay"),
        _ => Cow::Borrowed(action),
    }
}
