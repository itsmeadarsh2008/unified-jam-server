//! WebSocket registry and fan-out.
//!
//! Shared frames (state/queue/members/activity) are serialized once and sent
//! through a bounded broadcast ring. Per-connection frames (welcome, bye) use a
//! small directed queue. Neither path ever waits on a socket write.
//!
//! Each protocol has its own broadcast ring so a BitChord JSON frame is never
//! delivered to a Mochy or Metrolist socket. Connections share one registry,
//! keyed by member id, so kicks and replacements work across protocols.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use parking_lot::RwLock;
use smallvec::{smallvec, SmallVec};
use tokio::sync::{broadcast, mpsc, watch};

use crate::party::Origin;

/// One fan-out unit. A single control can produce a queue, state, members and
/// activity frame; keeping them in one batch means each socket wakes once and
/// flushes them in one write instead of four.
#[derive(Clone)]
pub struct Frames(SmallVec<[Bytes; 4]>);

impl Frames {
    #[inline]
    pub fn one(frame: Bytes) -> Self {
        Self(smallvec![frame])
    }

    #[inline]
    pub fn many(frames: impl IntoIterator<Item = Bytes>) -> Self {
        Self(frames.into_iter().collect())
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl IntoIterator for Frames {
    type Item = Bytes;
    type IntoIter = smallvec::IntoIter<[Bytes; 4]>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

/// Why a socket was asked to finish. A plain close sends no WebSocket close
/// frame (the BitChord behavior); a coded close is used by the Mochy and
/// Metrolist adapters, whose clients expect a code and reason.
#[derive(Debug, Clone, Default)]
pub struct Shutdown {
    pub closed: bool,
    pub code: Option<u16>,
    pub reason: String,
}

impl Shutdown {
    pub fn plain() -> Self {
        Self {
            closed: true,
            code: None,
            reason: String::new(),
        }
    }

    pub fn with_code(code: u16, reason: impl Into<String>) -> Self {
        Self {
            closed: true,
            code: Some(code),
            reason: reason.into(),
        }
    }
}

struct Conn {
    id: u64,
    origin: Origin,
    direct: mpsc::Sender<Bytes>,
    shutdown: watch::Sender<Shutdown>,
}

pub struct Room {
    bitchord: broadcast::Sender<Frames>,
    mochy: broadcast::Sender<Bytes>,
    metrolist: broadcast::Sender<Bytes>,
    conns: RwLock<HashMap<String, Conn>>,
    next_id: AtomicU64,
}

impl Room {
    fn new(capacity: usize) -> Self {
        let (bitchord, _) = broadcast::channel(capacity);
        let (mochy, _) = broadcast::channel(capacity);
        let (metrolist, _) = broadcast::channel(capacity);
        Self {
            bitchord,
            mochy,
            metrolist,
            conns: RwLock::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Frames> {
        self.bitchord.subscribe()
    }

    pub fn subscribe_mochy(&self) -> broadcast::Receiver<Bytes> {
        self.mochy.subscribe()
    }

    pub fn subscribe_metrolist(&self) -> broadcast::Receiver<Bytes> {
        self.metrolist.subscribe()
    }

    /// Register a connection, replacing (and closing) an existing one for the
    /// same member id. Returns an id used to make detach idempotent.
    pub fn register(
        &self,
        member_id: String,
        origin: Origin,
        direct: mpsc::Sender<Bytes>,
        shutdown: watch::Sender<Shutdown>,
    ) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let previous = self.conns.write().insert(
            member_id,
            Conn {
                id,
                origin,
                direct,
                shutdown,
            },
        );
        if let Some(previous) = previous {
            // A coded close (kick, replacement) set by the adapter must win
            // over the generic shutdown of a reconnect.
            if !previous.shutdown.borrow().closed {
                let _ = previous.shutdown.send(Shutdown::plain());
            }
        }
        id
    }

    /// Remove a connection only if it is still the current one.
    pub fn detach(&self, member_id: &str, conn_id: u64) -> bool {
        let mut conns = self.conns.write();
        if conns.get(member_id).is_some_and(|c| c.id == conn_id) {
            conns.remove(member_id);
            true
        } else {
            false
        }
    }

    /// Fan out one already-serialized frame to BitChord sockets. Never blocks
    /// and never awaits.
    #[inline]
    pub fn broadcast(&self, frame: Bytes) {
        let _ = self.bitchord.send(Frames::one(frame));
    }

    /// Fan out several frames that must stay ordered. The receiver writes them
    /// back-to-back and flushes once.
    #[inline]
    pub fn broadcast_many(&self, frames: impl IntoIterator<Item = Bytes>) {
        let frames = Frames::many(frames);
        if !frames.is_empty() {
            let _ = self.bitchord.send(frames);
        }
    }

    /// Fan out one Mochy JSON text frame.
    #[inline]
    pub fn broadcast_mochy(&self, frame: Bytes) {
        let _ = self.mochy.send(frame);
    }

    /// Fan out one Metrolist protobuf frame.
    #[inline]
    pub fn broadcast_metrolist(&self, frame: Bytes) {
        let _ = self.metrolist.send(frame);
    }

    /// Directed frame (welcome/bye). Dropped if the client's queue is full.
    pub fn send(&self, member_id: &str, frame: Bytes) {
        if let Some(conn) = self.conns.read().get(member_id) {
            let _ = conn.direct.try_send(frame);
        }
    }

    pub fn close(&self, member_id: &str) {
        if let Some(conn) = self.conns.read().get(member_id) {
            let _ = conn.shutdown.send(Shutdown::plain());
        }
    }

    /// Ask one socket to finish, optionally sending a WebSocket close frame
    /// with `code` and `reason` first.
    pub fn close_with(&self, member_id: &str, code: u16, reason: &str) {
        if let Some(conn) = self.conns.read().get(member_id) {
            let _ = conn
                .shutdown
                .send(Shutdown::with_code(code, reason.to_string()));
        }
    }

    pub fn close_all(&self) {
        for conn in self.conns.read().values() {
            let _ = conn.shutdown.send(Shutdown::plain());
        }
    }

    pub fn close_all_with(&self, code: u16, reason: &str) {
        for conn in self.conns.read().values() {
            let _ = conn
                .shutdown
                .send(Shutdown::with_code(code, reason.to_string()));
        }
    }

    pub fn online(&self) -> bool {
        !self.conns.read().is_empty()
    }

    /// True when at least one socket of `origin` is connected.
    pub fn watched(&self, origin: Origin) -> bool {
        match origin {
            Origin::Bitchord => self.bitchord.receiver_count() > 0,
            Origin::Mochy => self.mochy.receiver_count() > 0,
            Origin::Metrolist => self.metrolist.receiver_count() > 0,
        }
    }

    pub fn connection_count(&self, origin: Origin) -> usize {
        self.conns
            .read()
            .values()
            .filter(|conn| conn.origin == origin)
            .count()
    }

    pub fn member_ids(&self) -> Vec<String> {
        self.conns.read().keys().cloned().collect()
    }

    pub fn member_ids_for(&self, origin: Origin) -> Vec<String> {
        self.conns
            .read()
            .iter()
            .filter(|(_, conn)| conn.origin == origin)
            .map(|(id, _)| id.clone())
            .collect()
    }
}

pub struct Hub {
    rooms: RwLock<HashMap<String, Arc<Room>>>,
    capacity: usize,
}

impl Hub {
    pub fn new(broadcast_capacity: usize) -> Self {
        Self {
            rooms: RwLock::new(HashMap::new()),
            capacity: broadcast_capacity.max(8),
        }
    }

    /// Get or create the room for a party code.
    pub fn room(&self, code: &str) -> Arc<Room> {
        if let Some(room) = self.rooms.read().get(code) {
            return room.clone();
        }
        let mut rooms = self.rooms.write();
        rooms
            .entry(code.to_string())
            .or_insert_with(|| Arc::new(Room::new(self.capacity)))
            .clone()
    }

    pub fn broadcast(&self, code: &str, frame: Bytes) {
        if let Some(room) = self.rooms.read().get(code) {
            room.broadcast(frame);
        }
    }

    pub fn broadcast_mochy(&self, code: &str, frame: Bytes) {
        if let Some(room) = self.rooms.read().get(code) {
            room.broadcast_mochy(frame);
        }
    }

    pub fn broadcast_metrolist(&self, code: &str, frame: Bytes) {
        if let Some(room) = self.rooms.read().get(code) {
            room.broadcast_metrolist(frame);
        }
    }

    pub fn send(&self, code: &str, member_id: &str, frame: Bytes) {
        if let Some(room) = self.rooms.read().get(code) {
            room.send(member_id, frame);
        }
    }

    pub fn close(&self, code: &str, member_id: &str) {
        if let Some(room) = self.rooms.read().get(code) {
            room.close(member_id);
        }
    }

    pub fn close_with(&self, code: &str, member_id: &str, code_: u16, reason: &str) {
        if let Some(room) = self.rooms.read().get(code) {
            room.close_with(member_id, code_, reason);
        }
    }

    pub fn online(&self, code: &str) -> bool {
        self.rooms
            .read()
            .get(code)
            .is_some_and(|room| room.online())
    }

    pub fn watched(&self, code: &str, origin: Origin) -> bool {
        self.rooms
            .read()
            .get(code)
            .is_some_and(|room| room.watched(origin))
    }

    pub fn drop_party(&self, code: &str) {
        let room = self.rooms.write().remove(code);
        if let Some(room) = room {
            room.close_all();
        }
    }

    /// Ask every connected socket to finish on shutdown.
    pub fn close_all(&self) {
        for room in self.rooms.read().values() {
            room.close_all();
        }
    }

    pub fn active_codes(&self) -> Vec<String> {
        self.rooms.read().keys().cloned().collect()
    }
}
