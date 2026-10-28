//! The one server clock.
//!
//! The wall clock is read once at startup and advanced monotonically
//! afterwards. An NTP step can therefore never move a playback anchor under a
//! room full of phones.

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Clock {
    epoch_wall_ms: i64,
    epoch: Instant,
}

static CLOCK: OnceLock<Clock> = OnceLock::new();

fn clock() -> &'static Clock {
    CLOCK.get_or_init(|| {
        let epoch_wall_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        Clock {
            epoch_wall_ms,
            epoch: Instant::now(),
        }
    })
}

/// Prime the clock before serving so the first request never pays for it.
pub fn init() {
    let _ = clock();
}

/// Milliseconds since the Unix epoch, advancing monotonically.
#[inline]
pub fn now_ms() -> i64 {
    let c = clock();
    c.epoch_wall_ms + c.epoch.elapsed().as_millis() as i64
}
