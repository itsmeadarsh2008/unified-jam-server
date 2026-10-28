//! Counts how many app installs are open right now.
//!
//! Writes take a short mutex; reads are lock-free through an [`ArcSwap`].

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use parking_lot::Mutex;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Android,
    Pc,
    Browser,
}

pub fn parse_platform(value: &str) -> Option<Platform> {
    match value {
        "android" => Some(Platform::Android),
        "pc" => Some(Platform::Pc),
        "browser" => Some(Platform::Browser),
        _ => None,
    }
}

/// Canonical UUID: 8-4-4-4-12 hex digits, either case.
pub fn parse_id(value: &str) -> Option<[u8; 16]> {
    let bytes = value.as_bytes();
    if bytes.len() != 36
        || bytes[8] != b'-'
        || bytes[13] != b'-'
        || bytes[18] != b'-'
        || bytes[23] != b'-'
    {
        return None;
    }
    let compact: String = value.chars().filter(|&c| c != '-').collect();
    if compact.len() != 32 {
        return None;
    }
    let decoded = hex::decode(compact).ok()?;
    let mut id = [0u8; 16];
    id.copy_from_slice(&decoded);
    Some(id)
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub online: usize,
    pub android: usize,
    pub pc: usize,
    pub browser: usize,
    pub updated_at: i64,
}

#[derive(Clone, Copy)]
struct Entry {
    last_ms: i64,
    platform: Platform,
}

pub struct Tracker {
    seen: Mutex<HashMap<[u8; 16], Entry>>,
    window_ms: i64,
    max_entries: usize,
    counts: ArcSwap<Counts>,
}

impl Tracker {
    pub fn new(window: Duration, max_entries: usize) -> Self {
        Self {
            seen: Mutex::new(HashMap::new()),
            window_ms: window.as_millis() as i64,
            max_entries,
            counts: ArcSwap::from_pointee(Counts::default()),
        }
    }

    pub fn ping(&self, id: [u8; 16], platform: Platform, now_ms: i64) {
        let mut seen = self.seen.lock();
        if !seen.contains_key(&id) && self.max_entries > 0 && seen.len() >= self.max_entries {
            return;
        }
        seen.insert(
            id,
            Entry {
                last_ms: now_ms,
                platform,
            },
        );
    }

    /// Forget an install that told us it closed instead of waiting out its window.
    pub fn close(&self, id: [u8; 16]) {
        self.seen.lock().remove(&id);
    }

    pub fn sweep(&self, now_ms: i64) {
        let cutoff = now_ms - self.window_ms;
        let mut counts = Counts {
            updated_at: now_ms,
            ..Default::default()
        };
        {
            let mut seen = self.seen.lock();
            seen.retain(|_, entry| {
                if entry.last_ms < cutoff {
                    return false;
                }
                match entry.platform {
                    Platform::Android => counts.android += 1,
                    Platform::Pc => counts.pc += 1,
                    Platform::Browser => counts.browser += 1,
                }
                true
            });
        }
        counts.online = counts.android + counts.pc + counts.browser;
        self.counts.store(Arc::new(counts));
    }

    pub fn counts(&self) -> Arc<Counts> {
        self.counts.load_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ids_and_platforms() {
        for valid in [
            "3f2b8c1e-9a4d-4e6f-8b7a-1c2d3e4f5a6b",
            "3F2B8C1E-9A4D-4E6F-8B7A-1C2D3E4F5A6B",
        ] {
            assert!(parse_id(valid).is_some(), "{valid}");
        }
        for invalid in [
            "",
            "not-a-uuid",
            "3f2b8c1e9a4d4e6f8b7a1c2d3e4f5a6b",
            "3f2b8c1e-9a4d-4e6f-8b7a-1c2d3e4f5a6",
            "3f2b8c1e-9a4d-4e6f-8b7a-1c2d3e4f5a6bb",
            "3f2b8c1e-9a4d-4e6f-8b7a_1c2d3e4f5a6b",
            "zf2b8c1e-9a4d-4e6f-8b7a-1c2d3e4f5a6b",
        ] {
            assert!(parse_id(invalid).is_none(), "{invalid}");
        }
        assert_eq!(parse_platform("android"), Some(Platform::Android));
        assert_eq!(parse_platform("pc"), Some(Platform::Pc));
        assert_eq!(parse_platform("browser"), Some(Platform::Browser));
        for bad in ["", "ios", "web", "Browser", "Android", "PC", "desktop"] {
            assert_eq!(parse_platform(bad), None, "{bad}");
        }
    }

    #[test]
    fn counts_and_expiry() {
        let tracker = Tracker::new(Duration::from_secs(360), 0);
        let a = parse_id("00000000-0000-0000-0000-000000000001").unwrap();
        let b = parse_id("00000000-0000-0000-0000-000000000002").unwrap();
        let c = parse_id("00000000-0000-0000-0000-000000000003").unwrap();
        assert_eq!(tracker.counts().online, 0);

        const MINUTE: i64 = 60_000;
        tracker.ping(a, Platform::Android, 0);
        tracker.ping(b, Platform::Android, 2 * MINUTE);
        tracker.ping(c, Platform::Pc, 3 * MINUTE);
        tracker.ping(a, Platform::Android, 4 * MINUTE);
        tracker.sweep(5 * MINUTE);
        let counts = tracker.counts();
        assert_eq!((counts.online, counts.android, counts.pc), (3, 2, 1));

        tracker.sweep(8 * MINUTE + MINUTE / 2);
        let counts = tracker.counts();
        assert_eq!((counts.online, counts.android, counts.pc), (2, 1, 1));

        tracker.close(c);
        tracker.sweep(9 * MINUTE);
        let counts = tracker.counts();
        assert_eq!((counts.online, counts.pc), (1, 0));
    }

    #[test]
    fn tracker_cap_and_refresh() {
        let tracker = Tracker::new(Duration::from_secs(60), 2);
        let a = parse_id("00000000-0000-0000-0000-00000000000a").unwrap();
        let b = parse_id("00000000-0000-0000-0000-00000000000b").unwrap();
        let c = parse_id("00000000-0000-0000-0000-00000000000c").unwrap();
        tracker.ping(a, Platform::Android, 0);
        tracker.ping(b, Platform::Pc, 0);
        tracker.ping(c, Platform::Pc, 0);
        tracker.ping(a, Platform::Android, 30_000);
        tracker.sweep(30_000);
        assert_eq!(tracker.counts().online, 2);

        tracker.sweep(70_000);
        tracker.ping(c, Platform::Pc, 70_000);
        tracker.sweep(70_000);
        let counts = tracker.counts();
        assert_eq!((counts.online, counts.android, counts.pc), (2, 1, 1));
    }
}
