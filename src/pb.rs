//! Minimal protobuf codec for the Metrolist Listen Together protocol.
//!
//! Metrolist encodes messages with a hand-written codec, so the wire rules
//! here mirror that codec exactly: last field wins, zero values are omitted,
//! strings are strict UTF-8, and payloads are capped at the same limits.

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use std::io::{Read, Write};

pub const MAX_ENVELOPE_BYTES: usize = 256 * 1024;
pub const MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;
const MAX_FIELDS: usize = 16_384;
const COMPRESSION_THRESHOLD: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PbError;

pub type PbResult<T> = Result<T, PbError>;

impl std::fmt::Display for PbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid protobuf message")
    }
}

impl std::error::Error for PbError {}

/// Protobuf writer that mirrors the client's `ProtoWriter`: empty strings,
/// empty byte arrays, zero integers and zero-bit floats are not written.
#[derive(Default)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(32),
        }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
        }
    }

    fn varint(&mut self, mut value: u64) {
        while value & !0x7f != 0 {
            self.buf.push((value as u8 & 0x7f) | 0x80);
            value >>= 7;
        }
        self.buf.push(value as u8);
    }

    fn tag(&mut self, field: u32, wire: u8) {
        self.varint(((field as u64) << 3) | wire as u64);
    }

    pub fn uint(&mut self, field: u32, value: u64) {
        if value == 0 {
            return;
        }
        self.tag(field, 0);
        self.varint(value);
    }

    pub fn int(&mut self, field: u32, value: i64) {
        self.uint(field, value as u64);
    }

    pub fn boolean(&mut self, field: u32, value: bool) {
        self.uint(field, u64::from(value));
    }

    pub fn float(&mut self, field: u32, value: f32) {
        let bits = value.to_bits();
        if bits == 0 {
            return;
        }
        self.tag(field, 5);
        self.buf.extend_from_slice(&bits.to_le_bytes());
    }

    pub fn string(&mut self, field: u32, value: &str) {
        if value.is_empty() {
            return;
        }
        self.bytes(field, value.as_bytes());
    }

    pub fn opt_string(&mut self, field: u32, value: Option<&str>) {
        if let Some(value) = value {
            self.string(field, value);
        }
    }

    pub fn bytes(&mut self, field: u32, value: &[u8]) {
        if value.is_empty() {
            return;
        }
        self.message(field, value);
    }

    /// Length-delimited field. Unlike [`Writer::bytes`] this writes even an
    /// empty body, matching the client's `nested` helper.
    pub fn message(&mut self, field: u32, value: &[u8]) {
        self.tag(field, 2);
        self.varint(value.len() as u64);
        self.buf.extend_from_slice(value);
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}

fn read_varint(data: &[u8], pos: &mut usize) -> PbResult<u64> {
    let mut value = 0u64;
    for index in 0..10 {
        let byte = *data.get(*pos).ok_or(PbError)?;
        *pos += 1;
        if index == 9 && byte > 1 {
            return Err(PbError);
        }
        value |= u64::from(byte & 0x7f) << (index * 7);
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(PbError)
}

#[derive(Debug, Clone)]
struct Field {
    wire: u8,
    number: u64,
    bytes: Vec<u8>,
}

/// Parsed protobuf fields, addressed by field number. Repeated fields keep
/// every occurrence in wire order.
#[derive(Debug, Clone, Default)]
pub struct Fields {
    fields: Vec<(u32, Field)>,
}

impl Fields {
    pub fn parse(data: &[u8]) -> PbResult<Self> {
        let mut fields = Vec::new();
        let mut pos = 0usize;
        let mut count = 0usize;
        while pos < data.len() {
            count += 1;
            if count > MAX_FIELDS {
                return Err(PbError);
            }
            let tag = read_varint(data, &mut pos)?;
            if tag == 0 || tag > 0xffff_ffff {
                return Err(PbError);
            }
            let number = (tag >> 3) as u32;
            if number == 0 {
                return Err(PbError);
            }
            let wire = (tag & 7) as u8;
            let field = match wire {
                0 => Field {
                    wire,
                    number: read_varint(data, &mut pos)?,
                    bytes: Vec::new(),
                },
                1 => {
                    let end = pos.checked_add(8).ok_or(PbError)?;
                    let slice = data.get(pos..end).ok_or(PbError)?;
                    pos = end;
                    Field {
                        wire,
                        number: u64::from_le_bytes(slice.try_into().expect("8 bytes")),
                        bytes: Vec::new(),
                    }
                }
                2 => {
                    let length = read_varint(data, &mut pos)?;
                    let length = usize::try_from(length).map_err(|_| PbError)?;
                    let end = pos.checked_add(length).ok_or(PbError)?;
                    let slice = data.get(pos..end).ok_or(PbError)?;
                    pos = end;
                    Field {
                        wire,
                        number: 0,
                        bytes: slice.to_vec(),
                    }
                }
                5 => {
                    let end = pos.checked_add(4).ok_or(PbError)?;
                    let slice = data.get(pos..end).ok_or(PbError)?;
                    pos = end;
                    Field {
                        wire,
                        number: u64::from(u32::from_le_bytes(slice.try_into().expect("4 bytes"))),
                        bytes: Vec::new(),
                    }
                }
                _ => return Err(PbError),
            };
            fields.push((number, field));
        }
        Ok(Self { fields })
    }

    fn last(&self, id: u32, wire: u8) -> PbResult<Option<&Field>> {
        match self
            .fields
            .iter()
            .rev()
            .find(|(number, _)| *number == id)
            .map(|(_, field)| field)
        {
            Some(field) if field.wire == wire => Ok(Some(field)),
            Some(_) => Err(PbError),
            None => Ok(None),
        }
    }

    pub fn uint(&self, id: u32) -> PbResult<u64> {
        Ok(self.last(id, 0)?.map(|field| field.number).unwrap_or(0))
    }

    pub fn int(&self, id: u32) -> PbResult<i64> {
        Ok(self.uint(id)? as i64)
    }

    pub fn boolean(&self, id: u32) -> PbResult<bool> {
        Ok(self.uint(id)? != 0)
    }

    pub fn float(&self, id: u32) -> PbResult<f32> {
        Ok(self
            .last(id, 5)?
            .map(|field| f32::from_bits(field.number as u32))
            .unwrap_or(0.0))
    }

    pub fn bytes(&self, id: u32) -> PbResult<&[u8]> {
        Ok(self
            .last(id, 2)?
            .map(|field| field.bytes.as_slice())
            .unwrap_or(&[]))
    }

    pub fn string(&self, id: u32) -> PbResult<String> {
        let bytes = self.bytes(id)?;
        let text = std::str::from_utf8(bytes).map_err(|_| PbError)?;
        Ok(text.to_string())
    }

    pub fn optional_string(&self, id: u32) -> PbResult<Option<String>> {
        let value = self.string(id)?;
        Ok((!value.is_empty()).then_some(value))
    }

    fn byte_fields(&self, id: u32) -> PbResult<Vec<&[u8]>> {
        let mut out = Vec::new();
        for (number, field) in &self.fields {
            if *number != id {
                continue;
            }
            if field.wire != 2 {
                return Err(PbError);
            }
            out.push(field.bytes.as_slice());
        }
        Ok(out)
    }

    pub fn strings(&self, id: u32) -> PbResult<Vec<String>> {
        self.byte_fields(id)?
            .into_iter()
            .map(|bytes| {
                std::str::from_utf8(bytes)
                    .map(str::to_string)
                    .map_err(|_| PbError)
            })
            .collect()
    }

    pub fn repeated(&self, id: u32) -> PbResult<Vec<Fields>> {
        self.byte_fields(id)?
            .into_iter()
            .map(Fields::parse)
            .collect()
    }

    /// Concatenate every occurrence of `id` and parse the result, matching
    /// protobuf's merge semantics for repeated singular messages.
    pub fn nested(&self, id: u32) -> PbResult<Option<Fields>> {
        let parts = self.byte_fields(id)?;
        if parts.is_empty() {
            return Ok(None);
        }
        let mut joined = Vec::new();
        for part in parts {
            joined.extend_from_slice(part);
        }
        Fields::parse(&joined).map(Some)
    }
}

/// One protocol envelope: type, payload, compression flag and request id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    pub kind: String,
    pub payload: Vec<u8>,
    pub compressed: bool,
    pub request_id: u64,
}

pub fn gzip_compress(data: &[u8]) -> PbResult<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).map_err(|_| PbError)?;
    encoder.finish().map_err(|_| PbError)
}

pub fn gzip_decompress(data: &[u8], limit: usize) -> PbResult<Vec<u8>> {
    let mut decoder = GzDecoder::new(data).take(limit as u64 + 1);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).map_err(|_| PbError)?;
    if out.len() > limit {
        return Err(PbError);
    }
    Ok(out)
}

pub fn encode_envelope(
    kind: &str,
    payload: &[u8],
    compress: bool,
    request_id: u64,
) -> PbResult<Vec<u8>> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(PbError);
    }
    let (payload, compressed) = if compress && payload.len() > COMPRESSION_THRESHOLD {
        let gzip = gzip_compress(payload)?;
        if gzip.len() < payload.len() {
            (gzip, true)
        } else {
            (payload.to_vec(), false)
        }
    } else {
        (payload.to_vec(), false)
    };
    let mut writer = Writer::with_capacity(payload.len() + kind.len() + 16);
    writer.string(1, kind);
    writer.bytes(2, &payload);
    writer.boolean(3, compressed);
    writer.int(4, request_id as i64);
    let out = writer.finish();
    if out.len() > MAX_ENVELOPE_BYTES {
        return Err(PbError);
    }
    Ok(out)
}

pub fn decode_envelope(data: &[u8]) -> PbResult<Envelope> {
    if data.len() > MAX_ENVELOPE_BYTES {
        return Err(PbError);
    }
    let fields = Fields::parse(data)?;
    let kind = fields.string(1)?;
    let encoded = fields.bytes(2)?.to_vec();
    let compressed = fields.boolean(3)?;
    let payload = if compressed {
        if encoded.is_empty() {
            return Err(PbError);
        }
        gzip_decompress(&encoded, MAX_PAYLOAD_BYTES)?
    } else {
        encoded
    };
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(PbError);
    }
    Ok(Envelope {
        kind,
        payload,
        compressed,
        request_id: fields.uint(4)?,
    })
}

/// CRC-32 IEEE over the current track id (when any) and every queue track id,
/// each followed by a newline. This is the hash Metrolist reports in pings.
pub fn state_hash(current: Option<&str>, queue: &[String]) -> u64 {
    let mut crc = 0xffff_ffffu64;
    let mut update = |bytes: &[u8]| {
        for byte in bytes {
            crc ^= u64::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
    };
    if let Some(current) = current {
        update(current.as_bytes());
    }
    update(b"\n");
    for id in queue {
        update(id.as_bytes());
        update(b"\n");
    }
    crc ^ 0xffff_ffff
}

// ---------------------------------------------------------------------------
// Payload models
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackInfo {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration: i64,
    pub thumbnail: Option<String>,
    pub suggested_by: Option<String>,
}

impl TrackInfo {
    pub fn encode(&self) -> Vec<u8> {
        let mut writer = Writer::new();
        writer.string(1, &self.id);
        writer.string(2, &self.title);
        writer.string(3, &self.artist);
        writer.opt_string(4, self.album.as_deref());
        writer.int(5, self.duration);
        writer.opt_string(6, self.thumbnail.as_deref());
        writer.opt_string(7, self.suggested_by.as_deref());
        writer.finish()
    }

    pub fn decode(fields: &Fields) -> PbResult<Self> {
        Ok(Self {
            id: fields.string(1)?,
            title: fields.string(2)?,
            artist: fields.string(3)?,
            album: fields.optional_string(4)?,
            duration: fields.int(5)?,
            thumbnail: fields.optional_string(6)?,
            suggested_by: fields.optional_string(7)?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserInfo {
    pub user_id: String,
    pub username: String,
    pub is_host: bool,
    pub is_connected: bool,
}

impl UserInfo {
    fn encode_into(&self, writer: &mut Writer) {
        let mut inner = Writer::new();
        inner.string(1, &self.user_id);
        inner.string(2, &self.username);
        inner.boolean(3, self.is_host);
        inner.boolean(4, self.is_connected);
        writer.message(3, &inner.finish());
    }

    fn decode(fields: &Fields) -> PbResult<Self> {
        Ok(Self {
            user_id: fields.string(1)?,
            username: fields.string(2)?,
            is_host: fields.boolean(3)?,
            is_connected: fields.boolean(4)?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RoomState {
    pub room_code: String,
    pub host_id: String,
    pub users: Vec<UserInfo>,
    pub current_track: Option<TrackInfo>,
    pub is_playing: bool,
    pub position: i64,
    pub last_update: i64,
    pub volume: f32,
    pub queue: Vec<TrackInfo>,
    pub revision: i64,
    pub queue_title: Option<String>,
}

impl RoomState {
    pub fn encode(&self) -> Vec<u8> {
        let mut writer = Writer::new();
        writer.string(1, &self.room_code);
        writer.string(2, &self.host_id);
        for user in &self.users {
            user.encode_into(&mut writer);
        }
        if let Some(track) = &self.current_track {
            writer.message(4, &track.encode());
        }
        writer.boolean(5, self.is_playing);
        writer.int(6, self.position);
        writer.int(7, self.last_update);
        writer.float(8, self.volume);
        for track in &self.queue {
            writer.message(9, &track.encode());
        }
        writer.int(10, self.revision);
        writer.opt_string(11, self.queue_title.as_deref());
        writer.finish()
    }

    pub fn decode(fields: &Fields) -> PbResult<Self> {
        Ok(Self {
            room_code: fields.string(1)?,
            host_id: fields.string(2)?,
            users: fields
                .repeated(3)?
                .iter()
                .map(UserInfo::decode)
                .collect::<PbResult<Vec<_>>>()?,
            current_track: fields
                .nested(4)?
                .map(|f| TrackInfo::decode(&f))
                .transpose()?,
            is_playing: fields.boolean(5)?,
            position: fields.int(6)?,
            last_update: fields.int(7)?,
            volume: fields.float(8)?,
            queue: fields
                .repeated(9)?
                .iter()
                .map(TrackInfo::decode)
                .collect::<PbResult<Vec<_>>>()?,
            revision: fields.int(10)?,
            queue_title: fields.optional_string(11)?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlaybackAction {
    pub action: String,
    pub track_id: Option<String>,
    pub position: i64,
    pub track_info: Option<TrackInfo>,
    pub insert_next: bool,
    pub queue: Vec<TrackInfo>,
    pub queue_title: Option<String>,
    pub volume: f32,
    pub server_time: i64,
    pub revision: i64,
    pub captured_at_server_time: i64,
    pub replace_queue: bool,
    pub origin_user_id: Option<String>,
    pub host_sequence: i64,
}

impl PlaybackAction {
    pub fn encode(&self) -> Vec<u8> {
        let mut writer = Writer::new();
        writer.string(1, &self.action);
        writer.opt_string(2, self.track_id.as_deref());
        writer.int(3, self.position);
        if let Some(track) = &self.track_info {
            writer.message(4, &track.encode());
        }
        writer.boolean(5, self.insert_next);
        for track in &self.queue {
            writer.message(6, &track.encode());
        }
        writer.opt_string(7, self.queue_title.as_deref());
        writer.float(8, self.volume);
        writer.int(9, self.server_time);
        writer.int(10, self.revision);
        writer.int(11, self.captured_at_server_time);
        writer.boolean(12, self.replace_queue);
        writer.opt_string(13, self.origin_user_id.as_deref());
        writer.int(14, self.host_sequence);
        writer.finish()
    }

    pub fn decode(fields: &Fields) -> PbResult<Self> {
        Ok(Self {
            action: fields.string(1)?,
            track_id: fields.optional_string(2)?,
            position: fields.int(3)?,
            track_info: fields
                .nested(4)?
                .map(|f| TrackInfo::decode(&f))
                .transpose()?,
            insert_next: fields.boolean(5)?,
            queue: fields
                .repeated(6)?
                .iter()
                .map(TrackInfo::decode)
                .collect::<PbResult<Vec<_>>>()?,
            queue_title: fields.optional_string(7)?,
            volume: fields.float(8)?,
            server_time: fields.int(9)?,
            revision: fields.int(10)?,
            captured_at_server_time: fields.int(11)?,
            replace_queue: fields.boolean(12)?,
            origin_user_id: fields.optional_string(13)?,
            host_sequence: fields.int(14)?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ping {
    pub client_time: i64,
    pub sequence: i64,
    pub has_position: bool,
    pub track_id: Option<String>,
    pub position: i64,
    pub position_captured_at_server_time: i64,
    pub has_state_hash: bool,
    pub state_hash: i64,
}

impl Ping {
    pub fn decode(fields: &Fields) -> PbResult<Self> {
        Ok(Self {
            client_time: fields.int(1)?,
            sequence: fields.int(2)?,
            has_position: fields.boolean(3)?,
            track_id: fields.optional_string(4)?,
            position: fields.int(5)?,
            position_captured_at_server_time: fields.int(6)?,
            has_state_hash: fields.boolean(7)?,
            state_hash: fields.int(8)?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClientCapabilities {
    pub supports_protobuf: bool,
    pub supports_compression: bool,
    pub client_version: String,
    pub features: Vec<String>,
}

impl ClientCapabilities {
    pub fn decode(fields: &Fields) -> PbResult<Self> {
        let features = fields.strings(4)?;
        if features.len() > 32 || features.iter().any(|f| f.len() > 64) {
            return Err(PbError);
        }
        Ok(Self {
            supports_protobuf: fields.boolean(1)?,
            supports_compression: fields.boolean(2)?,
            client_version: fields.string(3)?,
            features,
        })
    }
}

/// A decoded client message.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientMessage {
    CreateRoom {
        username: String,
    },
    JoinRoom {
        room_code: String,
        username: String,
    },
    LeaveRoom,
    ApproveJoin {
        user_id: String,
    },
    RejectJoin {
        user_id: String,
        reason: Option<String>,
    },
    PlaybackAction(PlaybackAction),
    BufferReady {
        track_id: String,
        track_revision: i64,
    },
    KickUser {
        user_id: String,
        reason: Option<String>,
    },
    TransferHost {
        new_host_id: String,
    },
    Ping(Ping),
    RequestSync,
    Reconnect {
        session_token: String,
    },
    SuggestTrack {
        track_info: TrackInfo,
    },
    ApproveSuggestion {
        suggestion_id: String,
    },
    RejectSuggestion {
        suggestion_id: String,
        reason: Option<String>,
    },
    ClientCapabilities(ClientCapabilities),
}

pub const CREATE_ROOM: &str = "create_room";
pub const JOIN_ROOM: &str = "join_room";
pub const LEAVE_ROOM: &str = "leave_room";
pub const APPROVE_JOIN: &str = "approve_join";
pub const REJECT_JOIN: &str = "reject_join";
pub const PLAYBACK_ACTION: &str = "playback_action";
pub const BUFFER_READY: &str = "buffer_ready";
pub const KICK_USER: &str = "kick_user";
pub const TRANSFER_HOST: &str = "transfer_host";
pub const PING: &str = "ping";
pub const REQUEST_SYNC: &str = "request_sync";
pub const RECONNECT: &str = "reconnect";
pub const SUGGEST_TRACK: &str = "suggest_track";
pub const APPROVE_SUGGESTION: &str = "approve_suggestion";
pub const REJECT_SUGGESTION: &str = "reject_suggestion";
pub const CLIENT_CAPABILITIES: &str = "client_capabilities";

pub const SERVER_CAPABILITIES: &str = "server_capabilities";
pub const ROOM_CREATED: &str = "room_created";
pub const JOIN_REQUEST: &str = "join_request";
pub const JOIN_APPROVED: &str = "join_approved";
pub const JOIN_REJECTED: &str = "join_rejected";
pub const USER_JOINED: &str = "user_joined";
pub const USER_LEFT: &str = "user_left";
pub const SYNC_PLAYBACK: &str = "sync_playback";
pub const BUFFER_WAIT: &str = "buffer_wait";
pub const BUFFER_COMPLETE: &str = "buffer_complete";
pub const ERROR: &str = "error";
pub const PONG: &str = "pong";
pub const HOST_CHANGED: &str = "host_changed";
pub const KICKED: &str = "kicked";
pub const SYNC_STATE: &str = "sync_state";
pub const RECONNECTED: &str = "reconnected";
pub const USER_RECONNECTED: &str = "user_reconnected";
pub const USER_DISCONNECTED: &str = "user_disconnected";
pub const SUGGESTION_RECEIVED: &str = "suggestion_received";
pub const SUGGESTION_APPROVED: &str = "suggestion_approved";
pub const SUGGESTION_REJECTED: &str = "suggestion_rejected";
pub const ACK: &str = "ack";
pub const SUGGESTION_SUBMITTED: &str = "suggestion_submitted";

pub fn known_client_type(kind: &str) -> bool {
    matches!(
        kind,
        CREATE_ROOM
            | JOIN_ROOM
            | LEAVE_ROOM
            | APPROVE_JOIN
            | REJECT_JOIN
            | PLAYBACK_ACTION
            | BUFFER_READY
            | KICK_USER
            | TRANSFER_HOST
            | PING
            | REQUEST_SYNC
            | RECONNECT
            | SUGGEST_TRACK
            | APPROVE_SUGGESTION
            | REJECT_SUGGESTION
            | CLIENT_CAPABILITIES
    )
}

pub fn decode_client_message(kind: &str, payload: &[u8]) -> PbResult<ClientMessage> {
    if payload.len() > MAX_PAYLOAD_BYTES || !known_client_type(kind) {
        return Err(PbError);
    }
    if payload.is_empty() && matches!(kind, LEAVE_ROOM | REQUEST_SYNC) {
        return Ok(if kind == LEAVE_ROOM {
            ClientMessage::LeaveRoom
        } else {
            ClientMessage::RequestSync
        });
    }
    let fields = Fields::parse(payload)?;
    Ok(match kind {
        CREATE_ROOM => ClientMessage::CreateRoom {
            username: fields.string(1)?,
        },
        JOIN_ROOM => ClientMessage::JoinRoom {
            room_code: fields.string(1)?,
            username: fields.string(2)?,
        },
        LEAVE_ROOM => ClientMessage::LeaveRoom,
        REQUEST_SYNC => ClientMessage::RequestSync,
        APPROVE_JOIN => ClientMessage::ApproveJoin {
            user_id: fields.string(1)?,
        },
        REJECT_JOIN => ClientMessage::RejectJoin {
            user_id: fields.string(1)?,
            reason: fields.optional_string(2)?,
        },
        PLAYBACK_ACTION => ClientMessage::PlaybackAction(PlaybackAction::decode(&fields)?),
        BUFFER_READY => ClientMessage::BufferReady {
            track_id: fields.string(1)?,
            track_revision: fields.int(2)?,
        },
        KICK_USER => ClientMessage::KickUser {
            user_id: fields.string(1)?,
            reason: fields.optional_string(2)?,
        },
        TRANSFER_HOST => ClientMessage::TransferHost {
            new_host_id: fields.string(1)?,
        },
        PING => ClientMessage::Ping(Ping::decode(&fields)?),
        RECONNECT => ClientMessage::Reconnect {
            session_token: fields.string(1)?,
        },
        SUGGEST_TRACK => ClientMessage::SuggestTrack {
            track_info: TrackInfo::decode(&fields.nested(1)?.unwrap_or_default())?,
        },
        APPROVE_SUGGESTION => ClientMessage::ApproveSuggestion {
            suggestion_id: fields.string(1)?,
        },
        REJECT_SUGGESTION => ClientMessage::RejectSuggestion {
            suggestion_id: fields.string(1)?,
            reason: fields.optional_string(2)?,
        },
        CLIENT_CAPABILITIES => {
            ClientMessage::ClientCapabilities(ClientCapabilities::decode(&fields)?)
        }
        _ => return Err(PbError),
    })
}

// ---------------------------------------------------------------------------
// Server message encoders
// ---------------------------------------------------------------------------

pub fn server_capabilities(features: &[&str], can_host: bool) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.boolean(1, true);
    writer.boolean(2, true);
    writer.string(3, "unified-jam/2");
    for feature in features {
        writer.string(4, feature);
    }
    writer.boolean(5, can_host);
    writer.finish()
}

pub fn room_created(room_code: &str, user_id: &str, session_token: &str) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, room_code);
    writer.string(2, user_id);
    writer.string(3, session_token);
    writer.finish()
}

pub fn join_request(user_id: &str, username: &str) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, user_id);
    writer.string(2, username);
    writer.finish()
}

pub fn join_approved(
    room_code: &str,
    user_id: &str,
    session_token: &str,
    state: &RoomState,
) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, room_code);
    writer.string(2, user_id);
    writer.string(3, session_token);
    writer.message(4, &state.encode());
    writer.finish()
}

pub fn join_rejected(reason: &str) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, reason);
    writer.finish()
}

pub fn user_joined(user_id: &str, username: &str) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, user_id);
    writer.string(2, username);
    writer.finish()
}

pub fn user_left(user_id: &str, username: &str) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, user_id);
    writer.string(2, username);
    writer.finish()
}

pub fn buffer_wait(track_id: &str, waiting_for: &[String]) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, track_id);
    for user in waiting_for {
        writer.message(2, user.as_bytes());
    }
    writer.finish()
}

pub fn buffer_complete(track_id: &str) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, track_id);
    writer.finish()
}

pub fn error(code: &str, message: &str) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, code);
    writer.string(2, message);
    writer.finish()
}

#[derive(Debug, Clone, Default)]
pub struct Pong {
    pub client_time: i64,
    pub server_receive_time: i64,
    pub server_send_time: i64,
    pub sequence: i64,
    pub drift_valid: bool,
    pub drift_ms: i64,
    pub state_mismatch: bool,
}

impl Pong {
    pub fn encode(&self) -> Vec<u8> {
        let mut writer = Writer::new();
        writer.int(1, self.client_time);
        writer.int(2, self.server_receive_time);
        writer.int(3, self.server_send_time);
        writer.int(4, self.sequence);
        writer.boolean(5, self.drift_valid);
        writer.int(6, self.drift_ms);
        writer.boolean(7, self.state_mismatch);
        writer.finish()
    }
}

pub fn host_changed(new_host_id: &str, new_host_name: &str) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, new_host_id);
    writer.string(2, new_host_name);
    writer.finish()
}

pub fn kicked(reason: &str) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, reason);
    writer.finish()
}

pub fn sync_state(state: &RoomState) -> Vec<u8> {
    let mut writer = Writer::new();
    if let Some(track) = &state.current_track {
        writer.message(1, &track.encode());
    }
    writer.boolean(2, state.is_playing);
    writer.int(3, state.position);
    writer.int(4, state.last_update);
    for track in &state.queue {
        writer.message(5, &track.encode());
    }
    writer.float(6, state.volume);
    writer.int(7, state.revision);
    writer.opt_string(8, state.queue_title.as_deref());
    writer.finish()
}

#[derive(Debug, Clone, Default)]
pub struct Reconnected {
    pub room_code: String,
    pub user_id: String,
    pub state: RoomState,
    pub is_host: bool,
}

impl Reconnected {
    pub fn encode(&self) -> Vec<u8> {
        let mut writer = Writer::new();
        writer.string(1, &self.room_code);
        writer.string(2, &self.user_id);
        writer.message(3, &self.state.encode());
        writer.boolean(4, self.is_host);
        writer.finish()
    }
}

pub fn user_reconnected(user_id: &str, username: &str) -> Vec<u8> {
    user_joined(user_id, username)
}

pub fn user_disconnected(user_id: &str, username: &str) -> Vec<u8> {
    user_left(user_id, username)
}

pub fn suggestion_received(
    suggestion_id: &str,
    from_user_id: &str,
    from_username: &str,
    track: &TrackInfo,
) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, suggestion_id);
    writer.string(2, from_user_id);
    writer.string(3, from_username);
    writer.message(4, &track.encode());
    writer.finish()
}

pub fn suggestion_approved(suggestion_id: &str, track: &TrackInfo) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, suggestion_id);
    writer.message(2, &track.encode());
    writer.finish()
}

pub fn suggestion_rejected(suggestion_id: &str, reason: Option<&str>) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, suggestion_id);
    writer.opt_string(2, reason);
    writer.finish()
}

pub fn suggestion_submitted(suggestion_id: &str, track: &TrackInfo) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.string(1, suggestion_id);
    writer.message(2, &track.encode());
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_round_trip_through_fields() {
        let mut writer = Writer::new();
        writer.int(1, 300);
        writer.int(2, -1);
        writer.string(3, "hello");
        writer.float(4, 0.5);
        let bytes = writer.finish();
        let fields = Fields::parse(&bytes).unwrap();
        assert_eq!(fields.int(1).unwrap(), 300);
        assert_eq!(fields.int(2).unwrap(), -1);
        assert_eq!(fields.string(3).unwrap(), "hello");
        assert_eq!(fields.float(4).unwrap(), 0.5);
    }

    #[test]
    fn zero_values_are_omitted() {
        let mut writer = Writer::new();
        writer.int(1, 0);
        writer.string(2, "");
        writer.boolean(3, false);
        writer.float(4, 0.0);
        assert!(writer.finish().is_empty());
    }

    #[test]
    fn last_field_wins_and_wire_type_must_match() {
        let mut writer = Writer::new();
        writer.string(1, "first");
        writer.string(1, "second");
        let fields = Fields::parse(&writer.finish()).unwrap();
        assert_eq!(fields.string(1).unwrap(), "second");

        let mut writer = Writer::new();
        writer.int(1, 7);
        let fields = Fields::parse(&writer.finish()).unwrap();
        assert!(fields.string(1).is_err());
    }

    #[test]
    fn rejects_truncated_and_overflowing_varints() {
        assert!(Fields::parse(&[0x08]).is_err());
        let overflowing = [
            0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02,
        ];
        assert!(Fields::parse(&overflowing).is_err());
        // A length that runs past the buffer.
        assert!(Fields::parse(&[0x0a, 0x05, b'a']).is_err());
    }

    #[test]
    fn strict_utf8_strings() {
        let mut writer = Writer::new();
        writer.message(1, &[0xff, 0xfe]);
        let fields = Fields::parse(&writer.finish()).unwrap();
        assert!(fields.string(1).is_err());
    }

    #[test]
    fn envelope_round_trips_with_compression() {
        let payload = vec![b'x'; 400];
        let encoded = encode_envelope(PING, &payload, true, 9).unwrap();
        let envelope = decode_envelope(&encoded).unwrap();
        assert_eq!(envelope.kind, PING);
        assert_eq!(envelope.payload, payload);
        assert_eq!(envelope.request_id, 9);
        assert!(envelope.compressed);

        let encoded = encode_envelope(PING, b"short", false, 0).unwrap();
        let envelope = decode_envelope(&encoded).unwrap();
        assert_eq!(envelope.payload, b"short");
        assert!(!envelope.compressed);
    }

    #[test]
    fn envelope_rejects_oversized_and_bad_gzip() {
        let huge = vec![0u8; MAX_ENVELOPE_BYTES + 1];
        assert!(decode_envelope(&huge).is_err());

        let mut writer = Writer::new();
        writer.string(1, PING);
        writer.bytes(2, b"not gzip");
        writer.boolean(3, true);
        assert!(decode_envelope(&writer.finish()).is_err());
    }

    #[test]
    fn state_hash_matches_client_formula() {
        // CRC-32 IEEE of "abc\n" is 0x4788814e.
        assert_eq!(state_hash(Some("abc"), &[]), 0x4788_814e);
        // An empty queue still hashes the trailing newline.
        assert_eq!(state_hash(None, &[]), 0x32d7_0693);
        assert_ne!(
            state_hash(Some("a"), &["b".into()]),
            state_hash(Some("b"), &["a".into()])
        );
    }

    #[test]
    fn track_and_room_state_round_trip() {
        let track = TrackInfo {
            id: "ytid".into(),
            title: "Title".into(),
            artist: "Artist".into(),
            album: Some("Album".into()),
            duration: 1234,
            thumbnail: Some("https://example.com/x.png".into()),
            suggested_by: Some("Ann".into()),
        };
        let decoded = TrackInfo::decode(&Fields::parse(&track.encode()).unwrap()).unwrap();
        assert_eq!(decoded, track);

        let room = RoomState {
            room_code: "ABC12300".into(),
            host_id: "u1".into(),
            users: vec![UserInfo {
                user_id: "u1".into(),
                username: "Roo".into(),
                is_host: true,
                is_connected: true,
            }],
            current_track: Some(track.clone()),
            is_playing: true,
            position: 500,
            last_update: 1000,
            volume: 0.6,
            queue: vec![track],
            revision: 3,
            queue_title: Some("Mix".into()),
        };
        let decoded = RoomState::decode(&Fields::parse(&room.encode()).unwrap()).unwrap();
        assert_eq!(decoded, room);
    }

    #[test]
    fn client_messages_decode() {
        let mut writer = Writer::new();
        writer.string(1, "ABC12300");
        writer.string(2, "Ann");
        let message = decode_client_message(JOIN_ROOM, &writer.finish()).unwrap();
        assert_eq!(
            message,
            ClientMessage::JoinRoom {
                room_code: "ABC12300".into(),
                username: "Ann".into()
            }
        );

        assert_eq!(
            decode_client_message(REQUEST_SYNC, &[]).unwrap(),
            ClientMessage::RequestSync
        );

        let mut writer = Writer::new();
        writer.boolean(1, true);
        writer.boolean(2, true);
        writer.string(3, "1.2.3");
        writer.string(4, "request_id");
        let message = decode_client_message(CLIENT_CAPABILITIES, &writer.finish()).unwrap();
        match message {
            ClientMessage::ClientCapabilities(caps) => {
                assert!(caps.supports_protobuf);
                assert_eq!(caps.features, vec!["request_id"]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn repeated_nested_fields_merge() {
        let mut writer = Writer::new();
        writer.message(1, &{
            let mut w = Writer::new();
            w.string(1, "a");
            w.finish()
        });
        writer.message(1, &{
            let mut w = Writer::new();
            w.string(2, "b");
            w.finish()
        });
        let fields = Fields::parse(&writer.finish()).unwrap();
        let merged = fields.nested(1).unwrap().unwrap();
        assert_eq!(merged.string(1).unwrap(), "a");
        assert_eq!(merged.string(2).unwrap(), "b");
    }
}
