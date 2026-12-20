//! Low-latency Rust implementation of the BitChord Listen Together server.
//!
//! The wire protocol and HTTP API are the ones the Android client speaks. The
//! hot path is deliberately built around three rules:
//!
//! 1. A party's state lock never spans a network write.
//! 2. A broadcast is serialized exactly once into [`bytes::Bytes`] and fanned
//!    out through a per-party broadcast channel.
//! 3. Each socket is driven by one task which selects over reads, directed
//!    frames and fan-out frames, so a slow client can only delay itself.

pub mod app;
pub mod clock;
pub mod codes;
pub mod config;
pub mod hub;
pub mod invite;
pub mod metrolist;
pub mod mochy;
pub mod party;
pub mod pb;
pub mod presence;
pub mod protocol;
pub mod rate_limit;
pub mod routes;
pub mod sync;
pub mod wire;
pub mod ws;
