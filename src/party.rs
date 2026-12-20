//! Core domain: party, member, playback anchor and shared queue.
//!
//! Everything here is intentionally synchronous and allocation-light. Callers
//! hold a party guard for microseconds, build the frames they need, and only
//! then touch the network. See `ws.rs` for that boundary.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use parking_lot::{Mutex, MutexGuard, RwLock};
use serde::Serialize;
use subtle::ConstantTimeEq;

use crate::clock;
use crate::codes;
use crate::config::Config;

/// Which client protocol a member speaks. The shared party model is the same
/// for all of them; only the wire adapters differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Bitchord,
    Mochy,
    Metrolist,
}

impl Origin {
    #[inline]
    pub fn is_bitchord(self) -> bool {
        self == Origin::Bitchord
    }
}

/// A listener's place on a room-based stage: x left-to-right, z back-to-front
/// (both -1..1), yaw in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoomPos {
    pub x: f64,
    pub z: f64,
    pub yaw: Option<f64>,
}

/// A queued song suggestion from a listener.
#[derive(Debug, Clone)]
pub struct Suggestion {
    pub id: String,
    pub track: Track,
    pub by: String,
    pub by_name: String,
}

#[derive(Debug, Clone)]
pub struct PartyError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl PartyError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for PartyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PartyError {}

/// A song with exactly the metadata needed to identify and display it.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub video_id: String,
    pub title: String,
    pub artist: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    pub from_autoplay: bool,
    // Extra Mochy/Metrolist metadata. Skipped on the BitChord wire so its
    // frames stay byte-identical.
    #[serde(skip)]
    pub artists: Vec<String>,
    #[serde(skip)]
    pub album: Option<String>,
    #[serde(skip)]
    pub isrc: Option<String>,
}

impl Track {
    pub fn from_json(obj: &serde_json::Map<String, serde_json::Value>) -> Option<Self> {
        let video_id = truncate_utf8(obj.get("videoId")?.as_str()?, 128)?;
        if video_id.is_empty() {
            return None;
        }
        let title = obj
            .get("title")
            .and_then(|v| v.as_str())
            .map(|s| truncate_utf8(s, 300).unwrap_or_default())
            .unwrap_or_default();
        let artist = obj
            .get("artist")
            .and_then(|v| v.as_str())
            .map(|s| truncate_utf8(s, 300).unwrap_or_default())
            .unwrap_or_default();
        let thumbnail_url = obj
            .get("thumbnailUrl")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .and_then(|s| truncate_utf8(s, 1000));
        let duration_ms = obj
            .get("durationMs")
            .and_then(|v| v.as_f64())
            .filter(|d| *d > 0.0)
            .map(|d| d as i64);
        let from_autoplay = obj
            .get("fromAutoplay")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        Some(Self {
            video_id: video_id.to_string(),
            title,
            artist,
            thumbnail_url,
            duration_ms,
            from_autoplay,
            ..Default::default()
        })
    }
}

/// Truncate to at most `max` bytes without splitting a UTF-8 character.
fn truncate_utf8(s: &str, max: usize) -> Option<String> {
    if s.len() <= max {
        return Some(s.to_string());
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    Some(s[..end].to_string())
}

#[derive(Debug, Clone)]
pub struct PlaybackState {
    pub track: Option<Track>,
    pub queue: Vec<Track>,
    pub queue_index: i64,
    pub is_playing: bool,
    pub position_ms: i64,
    pub anchor_ms: i64,
    pub speed: f64,
    pub seq: i64,
    pub queue_seq: i64,
    pub updated_by: Option<String>,
    pub updated_at_ms: i64,
    pub started_by: Option<String>,
    pub started_by_name: Option<String>,
    pub autoplay_enabled: bool,
}

impl Default for PlaybackState {
    fn default() -> Self {
        let now = clock::now_ms();
        Self {
            track: None,
            queue: Vec::new(),
            queue_index: -1,
            is_playing: false,
            position_ms: 0,
            anchor_ms: now,
            speed: 1.0,
            seq: 0,
            queue_seq: 0,
            updated_by: None,
            updated_at_ms: now,
            started_by: None,
            started_by_name: None,
            autoplay_enabled: false,
        }
    }
}

impl PlaybackState {
    /// The playhead at `server_ms`.
    #[inline]
    pub fn position_at(&self, server_ms: i64) -> i64 {
        if !self.is_playing {
            return self.position_ms;
        }
        let elapsed = ((server_ms - self.anchor_ms).max(0) as f64 * self.speed) as i64;
        let mut pos = self.position_ms + elapsed;
        if let Some(duration) = self.track.as_ref().and_then(|t| t.duration_ms) {
            if duration > 0 && pos > duration {
                pos = duration;
            }
        }
        pos
    }

    fn touch(&mut self, member_id: Option<&str>) {
        self.seq += 1;
        self.updated_by = member_id.map(str::to_string);
        self.updated_at_ms = clock::now_ms();
    }

    fn touch_queue(&mut self, member_id: Option<&str>) {
        self.queue_seq += 1;
        self.updated_by = member_id.map(str::to_string);
        self.updated_at_ms = clock::now_ms();
    }

    pub fn play(&mut self, member_id: Option<&str>, position_ms: Option<i64>, config: &Config) {
        let now = clock::now_ms();
        let start_at = position_ms.unwrap_or_else(|| self.position_at(now)).max(0);
        self.position_ms = start_at;
        self.is_playing = true;
        self.anchor_ms = now + config.play_lead_ms;
        self.speed = 1.0;
        self.touch(member_id);
    }

    pub fn pause(&mut self, member_id: Option<&str>, position_ms: Option<i64>) {
        let now = clock::now_ms();
        let pause_at = position_ms.unwrap_or_else(|| self.position_at(now)).max(0);
        self.position_ms = pause_at;
        self.is_playing = false;
        self.anchor_ms = now;
        self.speed = 1.0;
        self.touch(member_id);
    }

    pub fn seek(&mut self, member_id: Option<&str>, position_ms: i64, config: &Config) {
        let position_ms = position_ms.max(0);
        let lead = if self.is_playing {
            config.play_lead_ms
        } else {
            0
        };
        self.position_ms = position_ms;
        self.anchor_ms = clock::now_ms() + lead;
        self.speed = 1.0;
        self.touch(member_id);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_track(
        &mut self,
        member_id: Option<&str>,
        track: Option<Track>,
        position_ms: i64,
        is_playing: bool,
        queue_index: Option<i64>,
        member_name: Option<&str>,
        config: &Config,
    ) {
        self.track = track;
        let position_ms = position_ms.max(0);
        self.position_ms = position_ms;
        self.is_playing = is_playing && self.track.is_some();
        let lead = if self.is_playing {
            config.play_lead_ms
        } else {
            0
        };
        self.anchor_ms = clock::now_ms() + lead;
        self.speed = 1.0;

        if let Some(qi) = queue_index {
            let valid = qi >= 0
                && (qi as usize) < self.queue.len()
                && self
                    .track
                    .as_ref()
                    .is_some_and(|t| self.queue[qi as usize].video_id == t.video_id);
            if valid {
                self.queue_index = qi;
            } else if let Some(track) = &self.track {
                self.queue_index = nearest_index(&self.queue, &track.video_id, self.queue_index);
            } else {
                self.queue_index = qi;
            }
        } else if let Some(track) = &self.track {
            self.queue_index = nearest_index(&self.queue, &track.video_id, self.queue_index);
        }

        self.started_by = member_id.map(str::to_string);
        self.started_by_name = member_name.map(str::to_string);
        self.touch(member_id);
    }

    /// Replace the queue. The sender's own index wins when it names the
    /// playing track; otherwise the copy nearest the needle is used.
    pub fn set_queue_with_index(
        &mut self,
        member_id: Option<&str>,
        queue: Vec<Track>,
        queue_index: i64,
        config: &Config,
    ) {
        let mut qi = queue_index;
        if let Some(track) = &self.track {
            if qi < 0
                || (qi as usize) >= queue.len()
                || queue[qi as usize].video_id != track.video_id
            {
                qi = nearest_index(&queue, &track.video_id, qi);
            }
        }

        if qi >= 0 && (qi as usize) < queue.len() {
            let idx = qi as usize;
            let end_upcoming =
                (idx + 1 + config.max_upcoming_queue.max(0) as usize).min(queue.len());
            self.queue = queue[..end_upcoming].to_vec();
            self.queue_index = qi;
        } else {
            let max_len = config.max_queue_length.min(queue.len());
            self.queue = queue[..max_len].to_vec();
            self.queue_index = if qi >= 0 && (qi as usize) < self.queue.len() {
                qi
            } else {
                -1
            };
        }
        self.touch_queue(member_id);
    }

    pub fn add_upcoming(
        &mut self,
        member_id: Option<&str>,
        tracks: Vec<Track>,
        play_next: bool,
        config: &Config,
    ) -> (bool, &'static str) {
        let current_upcoming = if self.queue_index >= 0 {
            (self.queue.len() as i64 - 1 - self.queue_index).max(0)
        } else {
            self.queue.len() as i64
        };
        let slots_left = config.max_upcoming_queue - current_upcoming;
        if slots_left <= 0 {
            return (false, "queue_full");
        }

        let mut to_add = without_queued_autoplay(&self.queue, self.queue_index, &tracks);
        if to_add.is_empty() && !tracks.is_empty() {
            // Every suggestion is already waiting. A no-op is not a refusal.
            return (true, "");
        }
        if to_add.len() as i64 > slots_left {
            to_add.truncate(slots_left as usize);
        }
        if to_add.is_empty() {
            return (false, "no_tracks");
        }

        if play_next && self.queue_index >= 0 && (self.queue_index as usize) < self.queue.len() {
            let insert_at = self.queue_index as usize + 1;
            let mut new_queue = Vec::with_capacity(self.queue.len() + to_add.len());
            new_queue.extend_from_slice(&self.queue[..insert_at]);
            new_queue.extend(to_add);
            new_queue.extend_from_slice(&self.queue[insert_at..]);
            self.queue = new_queue;
        } else {
            self.queue.extend(to_add);
        }
        self.touch_queue(member_id);
        (true, "")
    }

    pub fn remove_upcoming(&mut self, member_id: Option<&str>, video_id: &str) -> bool {
        let Some(match_index) = self.queue.iter().position(|item| item.video_id == video_id) else {
            return false;
        };
        if match_index as i64 == self.queue_index {
            return false;
        }
        self.queue.remove(match_index);
        if self.queue_index > match_index as i64 {
            self.queue_index -= 1;
        }
        self.touch_queue(member_id);
        true
    }

    pub fn clear_upcoming(&mut self, member_id: Option<&str>) -> bool {
        if self.queue_index >= 0 {
            if self.queue.len() <= self.queue_index as usize + 1 {
                return false;
            }
            self.queue.truncate(self.queue_index as usize + 1);
        } else {
            if self.queue.is_empty() {
                return false;
            }
            self.queue.clear();
        }
        self.touch_queue(member_id);
        true
    }

    pub fn move_upcoming(
        &mut self,
        member_id: Option<&str>,
        from_index: i64,
        to_index: i64,
        video_id: &str,
    ) -> bool {
        let from_index = if !video_id.is_empty() {
            let Some(found) = self.queue.iter().position(|item| item.video_id == video_id) else {
                return false;
            };
            found as i64
        } else {
            from_index
        };

        if from_index < 0
            || from_index as usize >= self.queue.len()
            || to_index < 0
            || to_index as usize >= self.queue.len()
        {
            return false;
        }
        if from_index <= self.queue_index || to_index <= self.queue_index {
            return false;
        }
        if from_index == to_index {
            return true;
        }

        let item = self.queue.remove(from_index as usize);
        self.queue.insert(to_index as usize, item);
        self.touch_queue(member_id);
        true
    }

    pub fn step(
        &mut self,
        member_id: Option<&str>,
        delta: i64,
        member_name: Option<&str>,
        config: &Config,
    ) -> bool {
        let target = self.queue_index + delta;
        if target < 0 || target as usize >= self.queue.len() {
            return false;
        }
        let track = self.queue[target as usize].clone();
        self.set_track(
            member_id,
            Some(track),
            0,
            true,
            Some(target),
            member_name,
            config,
        );
        true
    }

    /// AutoPlay belongs to the party, and changing it does not bump `seq`.
    /// Adopt a host-reported timeline: the playhead was `position_ms` at
    /// `at_ms`, moving at `speed` while `playing`.
    pub fn reanchor(&mut self, position_ms: i64, playing: bool, speed: f64, at_ms: i64) {
        self.position_ms = position_ms.max(0);
        self.is_playing = playing && self.track.is_some();
        self.speed = speed.clamp(0.25, 4.0);
        self.anchor_ms = at_ms;
        self.seq += 1;
        self.updated_at_ms = at_ms;
    }

    pub fn set_autoplay(&mut self, member_id: Option<&str>, enabled: bool) {
        if self.autoplay_enabled == enabled {
            return;
        }
        self.autoplay_enabled = enabled;
        self.updated_by = member_id.map(str::to_string);
        self.updated_at_ms = clock::now_ms();
    }
}

/// Find `video_id` closest to `around`, preferring the slot after the needle
/// (the queue moving on), then the one before it (going back).
fn nearest_index(queue: &[Track], video_id: &str, around: i64) -> i64 {
    let ahead = around + 1;
    if ahead >= 0 && (ahead as usize) < queue.len() && queue[ahead as usize].video_id == video_id {
        return ahead;
    }
    let behind = around - 1;
    if behind >= 0 && (behind as usize) < queue.len() && queue[behind as usize].video_id == video_id
    {
        return behind;
    }
    let mut best = -1i64;
    let mut best_distance = 0i64;
    for (i, item) in queue.iter().enumerate() {
        if item.video_id != video_id {
            continue;
        }
        let mut distance = i as i64 - around;
        if distance < 0 {
            // Behind the needle costs a little more than ahead of it.
            distance = -distance * 2 + 1;
        }
        if best == -1 || distance < best_distance {
            best = i as i64;
            best_distance = distance;
        }
    }
    best
}

/// Drop AutoPlay suggestions already waiting after the current track, or
/// repeated within the batch. Tracks queued by hand are never filtered.
fn without_queued_autoplay(queue: &[Track], queue_index: i64, tracks: &[Track]) -> Vec<Track> {
    let mut waiting: HashSet<&str> = HashSet::new();
    let start = (queue_index + 1).max(0) as usize;
    for item in queue.iter().skip(start) {
        waiting.insert(item.video_id.as_str());
    }
    let mut out = Vec::with_capacity(tracks.len());
    for track in tracks {
        if track.from_autoplay {
            if waiting.contains(track.video_id.as_str()) {
                continue;
            }
            waiting.insert(track.video_id.as_str());
        }
        out.push(track.clone());
    }
    out
}

/// A joined device.
#[derive(Debug, Clone)]
pub struct Member {
    pub member_id: String,
    pub user_id: String,
    pub device_id: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub token: String,
    pub is_host: bool,
    pub connected: bool,
    pub joined_at_ms: i64,
    pub last_seen_ms: i64,
    pub control_budget: f64,
    pub control_budget_at_ms: i64,
    pub frame_budget: f64,
    pub frame_budget_at_ms: i64,
    /// Which wire protocol this member speaks.
    pub origin: Origin,
    /// Insertion order, stable even when two joins share a millisecond.
    pub join_seq: u64,
    /// Mochy social handle (`^[a-z0-9._]{2,24}$`).
    pub handle: Option<String>,
    /// Mochy host key while this member is host.
    pub host_key: Option<String>,
    /// Mochy seat index on a room-based stage.
    pub seat: Option<usize>,
    /// Mochy stage position.
    pub pos: Option<RoomPos>,
    /// When this member's last connection went away, if it did.
    pub away_since_ms: Option<i64>,
    /// Metrolist session token used to reconnect.
    pub session_token: Option<String>,
    /// Metrolist per-listener volume.
    pub volume: Option<f32>,
    /// Metrolist clients that are allowed to host.
    pub can_host: bool,
    /// A Metrolist join still waiting for host approval.
    pub pending: bool,
}

impl Member {
    pub fn is_away(&self) -> bool {
        self.away_since_ms.is_some()
    }
}

/// Everything a protocol adapter supplies when adding a member.
#[derive(Debug, Clone)]
pub struct MemberSpec {
    pub user_id: String,
    pub device_id: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub origin: Origin,
    pub handle: Option<String>,
    pub host_key: Option<String>,
    pub session_token: Option<String>,
    pub can_host: bool,
    pub pending: bool,
    pub is_host: bool,
}

impl MemberSpec {
    pub fn new(origin: Origin, display_name: impl Into<String>) -> Self {
        Self {
            user_id: String::new(),
            device_id: String::new(),
            display_name: display_name.into(),
            avatar_url: None,
            origin,
            handle: None,
            host_key: None,
            session_token: None,
            can_host: true,
            pending: false,
            is_host: false,
        }
    }
}

pub struct PartyState {
    pub members: HashMap<String, Member>,
    pub playback: PlaybackState,
    pub max_members: usize,
    pub host_only_control: bool,
    pub created_at_ms: i64,
    pub touched_at_ms: i64,
    pub empty_since_ms: Option<i64>,

    // --- unified room extras (unused by BitChord-only parties) ---
    /// Mochy stage mode: seats and positions are meaningful.
    pub room_based: bool,
    /// Optional room password (Mochy).
    pub password: Option<String>,
    /// Official Mochy room flag.
    pub official: bool,
    /// Mochy playback revision, also used as the Metrolist timeline revision.
    pub play_rev: i64,
    /// A new track is loading and waiting for listeners to get ready.
    pub waiting: bool,
    pub barrier_since_ms: Option<i64>,
    pub barrier_ready: HashSet<String>,
    /// The track Mochy guests preload while the current one plays.
    pub next_track: Option<Track>,
    pub suggestions: Vec<Suggestion>,
    /// Rotated whenever the host changes on a Mochy-compatible room.
    pub host_key: String,
    /// Shared volume for Metrolist listeners (0..1).
    pub volume: f32,
    pub queue_title: Option<String>,
    join_seq: u64,
    /// Highest playback revision Mochy clients were told to load.
    pub mochy_last_load: i64,
    /// Highest playback revision Mochy clients were told to start.
    pub mochy_last_start: i64,
    /// Metrolist's monotonic room revision.
    pub metrolist_revision: i64,
    /// Last `host_sequence` accepted from a Metrolist host.
    pub metrolist_host_sequence: i64,
    /// Users Metrolist clients already know about, for join/leave diffs.
    pub metrolist_known_users: HashMap<String, String>,
}

impl PartyState {
    fn new(max_members: usize) -> Self {
        let max_members = if (1..=10).contains(&max_members) {
            max_members
        } else {
            5
        };
        let now = clock::now_ms();
        Self {
            members: HashMap::new(),
            playback: PlaybackState::default(),
            max_members,
            host_only_control: false,
            created_at_ms: now,
            touched_at_ms: now,
            empty_since_ms: Some(now),
            room_based: false,
            password: None,
            official: false,
            play_rev: 0,
            waiting: false,
            barrier_since_ms: None,
            barrier_ready: HashSet::new(),
            next_track: None,
            suggestions: Vec::new(),
            host_key: codes::random_hex(16).unwrap_or_default(),
            volume: 1.0,
            queue_title: None,
            join_seq: 0,
            mochy_last_load: 0,
            mochy_last_start: 0,
            metrolist_revision: 0,
            metrolist_host_sequence: 0,
            metrolist_known_users: HashMap::new(),
        }
    }

    pub fn touch(&mut self) {
        self.touched_at_ms = clock::now_ms();
    }

    pub fn origin_count(&self, origin: Origin) -> usize {
        self.members.values().filter(|m| m.origin == origin).count()
    }

    /// Members that count against the room capacity. Metrolist join requests
    /// waiting for approval do not take a slot yet.
    pub fn occupied(&self) -> usize {
        self.members.values().filter(|m| !m.pending).count()
    }

    pub fn host(&self) -> Option<&Member> {
        self.members.values().find(|m| m.is_host)
    }

    pub fn host_origin(&self) -> Origin {
        self.host().map(|m| m.origin).unwrap_or(Origin::Bitchord)
    }

    pub fn member_by_user_id(&self, user_id: &str) -> Option<&Member> {
        self.members
            .values()
            .find(|m| m.member_id == user_id || m.user_id == user_id)
    }

    pub fn member_by_user_id_mut(&mut self, user_id: &str) -> Option<&mut Member> {
        self.members
            .values_mut()
            .find(|m| m.member_id == user_id || m.user_id == user_id)
    }

    pub fn member_by_session(&self, token: &str) -> Option<&Member> {
        self.members
            .values()
            .find(|m| m.session_token.as_deref() == Some(token))
    }

    pub fn member_by_session_mut(&mut self, token: &str) -> Option<&mut Member> {
        self.members
            .values_mut()
            .find(|m| m.session_token.as_deref() == Some(token))
    }

    /// Members in the order they joined. Protocol adapters that expose a list
    /// use this instead of HashMap order.
    pub fn ordered_members(&self) -> Vec<&Member> {
        let mut members: Vec<&Member> = self.members.values().collect();
        members.sort_by_key(|m| m.join_seq);
        members
    }

    /// Members clients may see, in the BitChord wire order. Pending join
    /// requests are hidden until the host approves them.
    pub fn visible_members(&self) -> Vec<&Member> {
        let mut members: Vec<&Member> = self.members.values().filter(|m| !m.pending).collect();
        members.sort_by(|a, b| {
            a.joined_at_ms
                .cmp(&b.joined_at_ms)
                .then_with(|| a.member_id.cmp(&b.member_id))
        });
        members
    }

    pub fn rotate_host_key(&mut self) -> String {
        let key = codes::random_hex(16).unwrap_or_default();
        self.host_key = key.clone();
        key
    }

    /// Move the host flag to `member_id`. Returns true when it changed, in
    /// which case the Mochy host key is rotated as well.
    pub fn set_host(&mut self, member_id: &str) -> Result<bool, PartyError> {
        if !self.members.contains_key(member_id) {
            return Err(PartyError::new(
                404,
                "not_found",
                "That listener is no longer in this party.",
            ));
        }
        let mut changed = false;
        for (id, member) in self.members.iter_mut() {
            let should = id == member_id;
            if member.is_host != should {
                member.is_host = should;
                changed = true;
            }
        }
        if changed {
            self.rotate_host_key();
            self.touch();
        }
        Ok(changed)
    }

    /// The protocol-aware control policy. BitChord- and Mochy-hosted rooms
    /// let guests control playback unless the host locked it; Metrolist rooms
    /// are host-only (its client locks guest controls too).
    pub fn may_control(&self, member_id: &str) -> bool {
        let Some(member) = self.members.get(member_id) else {
            return false;
        };
        match self.host_origin() {
            Origin::Bitchord | Origin::Mochy => !self.host_only_control || member.is_host,
            Origin::Metrolist => member.is_host,
        }
    }

    /// Whether a Mochy socket may send playback commands. Mochy- and
    /// Metrolist-hosted rooms keep Mochy's native host-only rule; a
    /// BitChord-hosted room follows BitChord's shared control policy.
    pub fn mochy_may_play(&self, member_id: &str) -> bool {
        match self.host_origin() {
            Origin::Bitchord => self.may_control(member_id),
            Origin::Mochy | Origin::Metrolist => self
                .members
                .get(member_id)
                .map(|m| m.is_host)
                .unwrap_or(false),
        }
    }

    /// Empty/max-age limits for the shared sweeper. Protocol adapters own the
    /// expiry of their own members, so only the room TTLs are widened here.
    pub fn sweep_limits(&self, max_age: i64, empty_ttl: i64) -> (i64, i64) {
        let mut max_age = max_age;
        let mut empty_ttl = empty_ttl;
        let has_mochy = self.members.values().any(|m| m.origin == Origin::Mochy);
        if has_mochy {
            // The Mochy tick ends empty rooms at 120s with a proper bye frame;
            // leave it a little slack so it always runs first.
            empty_ttl = empty_ttl.max(150_000);
        }
        let metro: Vec<&Member> = self
            .members
            .values()
            .filter(|m| m.origin == Origin::Metrolist)
            .collect();
        if !metro.is_empty() {
            // A disconnected Metrolist session may reconnect for 15 minutes.
            let metro_ttl = if metro.iter().any(|m| !m.connected) {
                900_000
            } else {
                300_000
            };
            empty_ttl = empty_ttl.max(metro_ttl);
            // Metrolist has no max room age; only inactivity ends a room.
            max_age = i64::MAX;
        }
        (max_age, empty_ttl)
    }

    /// Returns the member id, which is stable across reconnects.
    pub fn join(
        &mut self,
        user_id: &str,
        device_id: &str,
        display_name: &str,
        avatar_url: Option<String>,
        control_rate: f64,
        frame_rate: f64,
    ) -> Result<String, PartyError> {
        let now = clock::now_ms();
        let fresh_token = codes::random_hex(24)
            .map_err(|_| PartyError::new(500, "server_error", "Could not issue a token."))?;

        if let Some(member) = self.members.values_mut().find(|m| m.device_id == device_id) {
            member.display_name = display_name.to_string();
            member.avatar_url = avatar_url;
            member.user_id = user_id.to_string();
            member.last_seen_ms = now;
            member.away_since_ms = None;
            member.token = fresh_token;
            let member_id = member.member_id.clone();
            self.touch();
            return Ok(member_id);
        }

        if self.occupied() >= self.max_members {
            return Err(PartyError::new(
                409,
                "party_full",
                format!("This party is full ({} devices).", self.max_members),
            ));
        }

        let member_id = codes::random_hex(8)
            .map_err(|_| PartyError::new(500, "server_error", "Could not issue an identity."))?;
        self.join_seq += 1;
        let member = Member {
            member_id: member_id.clone(),
            user_id: user_id.to_string(),
            device_id: device_id.to_string(),
            display_name: display_name.to_string(),
            avatar_url,
            token: fresh_token,
            is_host: self.host().is_none(),
            connected: false,
            joined_at_ms: now,
            last_seen_ms: now,
            control_budget: control_rate,
            control_budget_at_ms: now,
            frame_budget: frame_rate,
            frame_budget_at_ms: now,
            origin: Origin::Bitchord,
            join_seq: self.join_seq,
            handle: None,
            host_key: None,
            seat: None,
            pos: None,
            away_since_ms: None,
            session_token: None,
            volume: None,
            can_host: true,
            pending: false,
        };
        self.members.insert(member_id.clone(), member);
        self.touch();
        Ok(member_id)
    }

    /// Add a member on behalf of a protocol adapter. The caller decides
    /// whether it is host; Mochy and Metrolist identity fields ride along.
    pub fn add_member(
        &mut self,
        spec: MemberSpec,
        control_rate: f64,
        frame_rate: f64,
    ) -> Result<String, PartyError> {
        if self.occupied() >= self.max_members {
            return Err(PartyError::new(
                409,
                "party_full",
                format!("This party is full ({} devices).", self.max_members),
            ));
        }
        let now = clock::now_ms();
        let member_id = codes::random_hex(8)
            .map_err(|_| PartyError::new(500, "server_error", "Could not issue an identity."))?;
        let token = codes::random_hex(24)
            .map_err(|_| PartyError::new(500, "server_error", "Could not issue a token."))?;
        self.join_seq += 1;
        let member = Member {
            member_id: member_id.clone(),
            user_id: if spec.user_id.is_empty() {
                member_id.clone()
            } else {
                spec.user_id
            },
            device_id: spec.device_id,
            display_name: spec.display_name,
            avatar_url: spec.avatar_url,
            token,
            is_host: spec.is_host,
            connected: true,
            joined_at_ms: now,
            last_seen_ms: now,
            control_budget: control_rate,
            control_budget_at_ms: now,
            frame_budget: frame_rate,
            frame_budget_at_ms: now,
            origin: spec.origin,
            join_seq: self.join_seq,
            handle: spec.handle,
            host_key: spec.host_key,
            seat: None,
            pos: None,
            away_since_ms: None,
            session_token: spec.session_token,
            volume: None,
            can_host: spec.can_host,
            pending: spec.pending,
        };
        self.members.insert(member_id.clone(), member);
        self.touch();
        Ok(member_id)
    }

    pub fn next_join_seq(&mut self) -> u64 {
        self.join_seq += 1;
        self.join_seq
    }

    pub fn set_max_members(&mut self, member_id: &str, value: i64) -> Result<(), PartyError> {
        let is_host = self
            .members
            .get(member_id)
            .map(|m| m.is_host)
            .unwrap_or(false);
        if !is_host {
            return Err(PartyError::new(
                403,
                "host_only",
                "Only the host can change the party size.",
            ));
        }
        if !(2..=10).contains(&value) {
            return Err(PartyError::new(
                422,
                "invalid_capacity",
                "Party size must be between 2 and 10.",
            ));
        }
        if value < self.members.len() as i64 {
            return Err(PartyError::new(
                409,
                "party_too_small",
                "Party size cannot be smaller than the current member count.",
            ));
        }
        self.max_members = value as usize;
        self.touch();
        Ok(())
    }

    pub fn set_host_only_control(
        &mut self,
        member_id: &str,
        enabled: bool,
    ) -> Result<(), PartyError> {
        let is_host = self
            .members
            .get(member_id)
            .map(|m| m.is_host)
            .unwrap_or(false);
        if !is_host {
            return Err(PartyError::new(
                403,
                "host_only",
                "Only the host can change who controls the music.",
            ));
        }
        if self.host_only_control == enabled {
            return Ok(());
        }
        self.host_only_control = enabled;
        self.touch();
        Ok(())
    }

    pub fn authenticate(&self, token: &str) -> Result<String, PartyError> {
        let candidate = token.as_bytes();
        for member in self.members.values() {
            if member.token.as_bytes().ct_eq(candidate).into() {
                return Ok(member.member_id.clone());
            }
        }
        Err(PartyError::new(
            401,
            "bad_token",
            "This device is not a member of that party.",
        ))
    }

    pub fn remove(&mut self, member_id: &str) -> Option<Member> {
        let removed = self.members.remove(member_id)?;
        if removed.is_host && !self.members.is_empty() {
            if let Some(next_id) = self
                .members
                .values()
                .filter(|m| !m.pending)
                .min_by_key(|m| (m.joined_at_ms, m.member_id.clone()))
                .map(|m| m.member_id.clone())
            {
                if let Some(next) = self.members.get_mut(&next_id) {
                    next.is_host = true;
                }
            }
        }
        self.touch();
        self.refresh_emptiness();
        Some(removed)
    }

    pub fn spend_control_budget(&mut self, member_id: &str, rate: f64) -> bool {
        let now = clock::now_ms();
        let Some(member) = self.members.get_mut(member_id) else {
            return false;
        };
        let elapsed_s = ((now - member.control_budget_at_ms) as f64 / 1000.0).max(0.0);
        member.control_budget = (member.control_budget + elapsed_s * rate).min(rate);
        member.control_budget_at_ms = now;
        if member.control_budget < 1.0 {
            return false;
        }
        member.control_budget -= 1.0;
        true
    }

    pub fn spend_frame_budget(&mut self, member_id: &str, rate: f64) -> bool {
        let now = clock::now_ms();
        let Some(member) = self.members.get_mut(member_id) else {
            return false;
        };
        let elapsed_s = ((now - member.frame_budget_at_ms) as f64 / 1000.0).max(0.0);
        member.frame_budget = (member.frame_budget + elapsed_s * rate).min(rate);
        member.frame_budget_at_ms = now;
        if member.frame_budget < 1.0 {
            return false;
        }
        member.frame_budget -= 1.0;
        true
    }

    pub fn mark_connected(&mut self, member_id: &str, connected: bool) -> bool {
        let now = clock::now_ms();
        let Some(member) = self.members.get_mut(member_id) else {
            return false;
        };
        member.connected = connected;
        member.last_seen_ms = now;
        self.touch();
        self.refresh_emptiness();
        true
    }

    pub fn note_seen(&mut self, member_id: &str) {
        if let Some(member) = self.members.get_mut(member_id) {
            member.last_seen_ms = clock::now_ms();
        }
    }

    fn refresh_emptiness(&mut self) {
        let any_connected = self.members.values().any(|m| m.connected && !m.pending);
        if any_connected {
            self.empty_since_ms = None;
        } else if self.empty_since_ms.is_none() {
            self.empty_since_ms = Some(clock::now_ms());
        }
    }

    /// Members the shared sweeper may expire. Mochy and Metrolist members are
    /// owned by their adapters, which apply their own grace periods.
    pub fn expired_members_with_grace(&self, now: i64, grace_ms: i64) -> Vec<String> {
        self.members
            .values()
            .filter(|m| m.origin.is_bitchord() && !m.connected && now - m.last_seen_ms > grace_ms)
            .map(|m| m.member_id.clone())
            .collect()
    }

    pub fn is_expired(&self, now: i64, max_age_ms: i64, empty_ttl_ms: i64) -> bool {
        if now - self.created_at_ms > max_age_ms {
            return true;
        }
        if let Some(since) = self.empty_since_ms {
            return now - since > empty_ttl_ms;
        }
        false
    }
}

pub struct Party {
    code: String,
    state: Mutex<PartyState>,
}

impl Party {
    pub fn new(code: String, max_members: usize) -> Arc<Self> {
        Arc::new(Self {
            code,
            state: Mutex::new(PartyState::new(max_members)),
        })
    }

    #[inline]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The code Metrolist clients see: the canonical six characters plus the
    /// fixed `00` suffix, which [`PartyStore::get`] resolves back.
    #[inline]
    pub fn metrolist_code(&self) -> String {
        format!("{}00", self.code)
    }

    #[inline]
    pub fn lock(&self) -> MutexGuard<'_, PartyState> {
        self.state.lock()
    }
}

/// In-process party storage. Parties are swept by the heartbeat task.
pub struct PartyStore {
    parties: RwLock<HashMap<String, Arc<Party>>>,
}

impl Default for PartyStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PartyStore {
    pub fn new() -> Self {
        Self {
            parties: RwLock::new(HashMap::new()),
        }
    }

    pub fn len(&self) -> usize {
        self.parties.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Copy the party handles out first so a party lock is never taken while
    /// the store lock is held.
    pub fn all(&self) -> Vec<Arc<Party>> {
        self.parties.read().values().cloned().collect()
    }

    pub fn member_count(&self) -> usize {
        self.all().iter().map(|p| p.lock().occupied()).sum()
    }

    pub fn create(&self) -> Result<Arc<Party>, PartyError> {
        self.create_with_limits(0, 5)
    }

    pub fn create_with_limits(
        &self,
        max_parties: usize,
        max_members: usize,
    ) -> Result<Arc<Party>, PartyError> {
        let mut parties = self.parties.write();
        if max_parties > 0 && parties.len() >= max_parties {
            return Err(PartyError::new(
                503,
                "server_full",
                "The party server is busy. Please try again in a few minutes.",
            ));
        }

        for _ in 0..12 {
            let code = codes::new_code().map_err(|_| {
                PartyError::new(500, "server_error", "Could not allocate a party code.")
            })?;
            match parties.entry(code) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let party = Party::new(entry.key().clone(), max_members);
                    entry.insert(party.clone());
                    return Ok(party);
                }
                std::collections::hash_map::Entry::Occupied(_) => continue,
            }
        }
        Err(PartyError::new(
            503,
            "code_exhausted",
            "Could not allocate a party code.",
        ))
    }

    /// Resolve a user-entered code to the canonical six-character one.
    ///
    /// Metrolist displays and accepts an eight-character code: the canonical
    /// six characters plus a fixed `00` suffix. Both spellings name the same
    /// room, so the suffix is stripped when the base is a valid code.
    pub fn resolve(code: &str) -> String {
        let normalised = codes::normalise(code);
        if normalised.len() == 8 && normalised.ends_with("00") {
            let base = &normalised[..6];
            if codes::is_valid(base) {
                return base.to_string();
            }
        }
        normalised
    }

    pub fn get(&self, code: &str) -> Option<Arc<Party>> {
        let normalised = Self::resolve(code);
        self.parties.read().get(&normalised).cloned()
    }

    pub fn find(&self, code: &str) -> Option<Arc<Party>> {
        self.get(code)
    }

    pub fn drop_party(&self, code: &str) {
        self.parties.write().remove(code);
    }

    pub fn sweep(
        &self,
        now: i64,
        grace_ms: i64,
        max_age_ms: i64,
        empty_ttl_ms: i64,
    ) -> Vec<Arc<Party>> {
        let mut changed = Vec::new();
        let mut expired = Vec::new();

        for party in self.all() {
            let gone = {
                let mut state = party.lock();
                let gone = state.expired_members_with_grace(now, grace_ms);
                for member_id in &gone {
                    state.remove(member_id);
                }
                let (max_age, empty_ttl) = state.sweep_limits(max_age_ms, empty_ttl_ms);
                let expired_now = state.is_expired(now, max_age, empty_ttl);
                (gone, expired_now)
            };
            let (gone, expired_now) = gone;
            if expired_now {
                expired.push(party.code().to_string());
            } else if !gone.is_empty() {
                changed.push(party);
            }
        }

        if !expired.is_empty() {
            let mut parties = self.parties.write();
            for code in &expired {
                parties.remove(code);
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config::default()
    }

    #[test]
    fn join_rejoin_and_capacity() {
        let party = Party::new("TEST12".into(), 5);
        let mut state = party.lock();
        let id = state.join("u1", "d1", "Alice", None, 25.0, 30.0).unwrap();
        assert!(state.members[&id].is_host);

        let old_token = state.members[&id].token.clone();
        let same = state
            .join("u1", "d1", "Alice New", None, 25.0, 30.0)
            .unwrap();
        assert_eq!(same, id);
        assert_ne!(state.members[&id].token, old_token);
        assert_eq!(state.members[&id].display_name, "Alice New");

        for i in 0..4 {
            state
                .join(
                    &format!("listener{i}"),
                    &format!("device{i}"),
                    "User",
                    None,
                    25.0,
                    30.0,
                )
                .unwrap();
        }
        let err = state
            .join("u9", "d9", "Extra", None, 25.0, 30.0)
            .unwrap_err();
        assert_eq!(err.code, "party_full");
    }

    #[test]
    fn upcoming_limit_and_noop_autoplay() {
        let cfg = config();
        let mut ps = PlaybackState::default();
        let current = Track {
            video_id: "now".into(),
            title: "Now".into(),
            ..Default::default()
        };
        ps.set_track(None, Some(current.clone()), 0, true, None, None, &cfg);
        ps.set_queue_with_index(None, vec![current], 0, &cfg);

        let batch: Vec<Track> = (0..20)
            .map(|i| Track {
                video_id: format!("t{i}"),
                ..Default::default()
            })
            .collect();
        assert!(ps.add_upcoming(None, batch, false, &cfg).0);
        assert_eq!(ps.queue.len(), 21);

        let more: Vec<Track> = (20..30)
            .map(|i| Track {
                video_id: format!("t{i}"),
                ..Default::default()
            })
            .collect();
        assert!(ps.add_upcoming(None, more, false, &cfg).0);
        assert_eq!(ps.queue.len(), 26);
        let overflow = vec![Track {
            video_id: "overflow".into(),
            ..Default::default()
        }];
        let (ok, reason) = ps.add_upcoming(None, overflow, false, &cfg);
        assert!(!ok);
        assert_eq!(reason, "queue_full");

        let autoplay: Vec<Track> = (0..10)
            .map(|i| Track {
                video_id: format!("a{i}"),
                from_autoplay: true,
                ..Default::default()
            })
            .collect();
        // Queue is full, so clear first.
        ps.clear_upcoming(None);
        assert!(ps.add_upcoming(None, autoplay.clone(), false, &cfg).0);
        let seq = ps.queue_seq;
        assert!(ps.add_upcoming(None, autoplay, false, &cfg).0);
        assert_eq!(ps.queue_seq, seq);
        assert_eq!(ps.queue.len(), 11);

        let manual = vec![Track {
            video_id: "a0".into(),
            ..Default::default()
        }];
        assert!(ps.add_upcoming(None, manual, false, &cfg).0);
        assert_eq!(ps.queue.len(), 12);
    }

    #[test]
    fn queue_ops_do_not_touch_playback_seq() {
        let cfg = config();
        let mut ps = PlaybackState::default();
        let t: Vec<Track> = ["t0", "t1", "t2", "t3"]
            .iter()
            .map(|id| Track {
                video_id: (*id).into(),
                ..Default::default()
            })
            .collect();
        ps.set_track(None, Some(t[0].clone()), 0, true, None, None, &cfg);
        let seq = ps.seq;
        ps.set_queue_with_index(None, t, 0, &cfg);
        assert_eq!(ps.seq, seq);
        assert!(ps.queue_seq > 0);

        let qseq = ps.queue_seq;
        assert!(ps.move_upcoming(None, 1, 2, ""));
        assert_eq!(ps.seq, seq);
        assert_eq!(ps.queue_seq, qseq + 1);

        let qseq = ps.queue_seq;
        assert!(
            ps.add_upcoming(
                None,
                vec![Track {
                    video_id: "t4".into(),
                    ..Default::default()
                }],
                false,
                &cfg
            )
            .0
        );
        assert_eq!(ps.queue_seq, qseq + 1);
        assert_eq!(ps.seq, seq);

        ps.set_autoplay(None, true);
        assert_eq!(ps.seq, seq);
    }

    #[test]
    fn move_upcoming_resolution() {
        let cfg = config();
        let mut ps = PlaybackState::default();
        let tracks: Vec<Track> = ["t0", "t1", "t2", "t3"]
            .iter()
            .map(|id| Track {
                video_id: (*id).into(),
                ..Default::default()
            })
            .collect();
        ps.set_track(None, Some(tracks[0].clone()), 0, true, None, None, &cfg);
        ps.set_queue_with_index(None, tracks, 0, &cfg);

        assert!(!ps.move_upcoming(None, 0, 2, ""));
        assert!(!ps.move_upcoming(None, 2, 0, ""));
        assert!(ps.move_upcoming(None, 1, 3, ""));
        assert_eq!(
            ps.queue
                .iter()
                .map(|t| t.video_id.as_str())
                .collect::<Vec<_>>(),
            vec!["t0", "t2", "t3", "t1"]
        );
        assert!(ps.move_upcoming(None, 3, 1, ""));
        assert_eq!(
            ps.queue
                .iter()
                .map(|t| t.video_id.as_str())
                .collect::<Vec<_>>(),
            vec!["t0", "t1", "t2", "t3"]
        );
        assert!(ps.move_upcoming(None, 0, 3, "t2"));
        assert_eq!(
            ps.queue
                .iter()
                .map(|t| t.video_id.as_str())
                .collect::<Vec<_>>(),
            vec!["t0", "t1", "t3", "t2"]
        );
        assert!(!ps.move_upcoming(None, 1, 2, "unknown"));
    }

    #[test]
    fn queue_index_prefers_the_copy_at_the_needle() {
        let cfg = config();
        let mut ps = PlaybackState::default();
        let x = Track {
            video_id: "x".into(),
            ..Default::default()
        };
        let a = Track {
            video_id: "a".into(),
            ..Default::default()
        };
        let b = Track {
            video_id: "b".into(),
            ..Default::default()
        };
        ps.set_track(None, Some(x.clone()), 0, true, None, None, &cfg);
        ps.set_queue_with_index(None, vec![x.clone(), a, x.clone(), b.clone()], 2, &cfg);
        assert_eq!(ps.queue_index, 2);
        ps.set_track(None, Some(b), 0, true, None, None, &cfg);
        assert_eq!(ps.queue_index, 3);
        ps.set_track(None, Some(x), 0, true, None, None, &cfg);
        assert_eq!(ps.queue_index, 2);
        ps.set_track(
            None,
            Some(Track {
                video_id: "b".into(),
                ..Default::default()
            }),
            0,
            true,
            Some(0),
            None,
            &cfg,
        );
        assert_eq!(ps.queue_index, 3);
    }

    #[test]
    fn host_only_control_passes_to_new_host() {
        let party = Party::new("TEST15".into(), 5);
        let mut state = party.lock();
        let host = state.join("u1", "d1", "Host", None, 25.0, 30.0).unwrap();
        let listener = state
            .join("u2", "d2", "Listener", None, 25.0, 30.0)
            .unwrap();
        assert!(!state.members[&listener].is_host);
        assert!(state.may_control(&listener));
        state.set_host_only_control(&listener, true).unwrap_err();
        state.set_host_only_control(&host, true).unwrap();
        assert!(!state.may_control(&listener));
        assert!(state.may_control(&host));
        state.set_host_only_control(&host, false).unwrap();
        assert!(state.may_control(&listener));

        state.set_host_only_control(&host, true).unwrap();
        state.remove(&host);
        assert!(state.members[&listener].is_host);
        assert!(state.host_only_control);
        assert!(state.may_control(&listener));
    }
}
