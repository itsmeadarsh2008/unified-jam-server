//! WebSocket registry and fan-out.
//!
//! Shared frames (state/queue/members/activity) are serialized once and sent
//! through a bounded broadcast ring. Per-connection frames (welcome, bye) use a
//! small directed queue. Neither path ever waits on a socket write.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use parking_lot::RwLock;
use smallvec::{smallvec, SmallVec};
use tokio::sync::{broadcast, mpsc, watch};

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

struct Conn {
    id: u64,
    direct: mpsc::Sender<Bytes>,
    shutdown: watch::Sender<bool>,
}

pub struct Room {
    tx: broadcast::Sender<Frames>,
    conns: RwLock<HashMap<String, Conn>>,
    next_id: AtomicU64,
}

impl Room {
    fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity);
        Self {
            tx,
            conns: RwLock::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Frames> {
        self.tx.subscribe()
    }

    /// Register a connection, replacing (and closing) an existing one for the
    /// same member id. Returns an id used to make detach idempotent.
    pub fn register(
        &self,
        member_id: String,
        direct: mpsc::Sender<Bytes>,
        shutdown: watch::Sender<bool>,
    ) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let previous = self.conns.write().insert(
            member_id,
            Conn {
                id,
                direct,
                shutdown,
            },
        );
        if let Some(previous) = previous {
            let _ = previous.shutdown.send(true);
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

    /// Fan out one already-serialized frame. Never blocks and never awaits.
    #[inline]
    pub fn broadcast(&self, frame: Bytes) {
        let _ = self.tx.send(Frames::one(frame));
    }

    /// Fan out several frames that must stay ordered. The receiver writes them
    /// back-to-back and flushes once.
    #[inline]
    pub fn broadcast_many(&self, frames: impl IntoIterator<Item = Bytes>) {
        let frames = Frames::many(frames);
        if !frames.is_empty() {
            let _ = self.tx.send(frames);
        }
    }

    /// Directed frame (welcome/bye). Dropped if the client's queue is full.
    pub fn send(&self, member_id: &str, frame: Bytes) {
        if let Some(conn) = self.conns.read().get(member_id) {
            let _ = conn.direct.try_send(frame);
        }
    }

    pub fn close(&self, member_id: &str) {
        if let Some(conn) = self.conns.read().get(member_id) {
            let _ = conn.shutdown.send(true);
        }
    }

    pub fn close_all(&self) {
        for conn in self.conns.read().values() {
            let _ = conn.shutdown.send(true);
        }
    }

    pub fn online(&self) -> bool {
        !self.conns.read().is_empty()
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

    pub fn online(&self, code: &str) -> bool {
        self.rooms
            .read()
            .get(code)
            .is_some_and(|room| room.online())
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
