//! Fixed-window, per-IP limiter for party creation and presence pings.
//!
//! The map is swept lazily: at most once a second, or immediately when it is
//! full and needs room. This keeps the limiter itself bounded in memory.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

#[derive(Clone, Copy)]
struct Entry {
    started: Instant,
    count: u32,
}

struct Inner {
    entries: HashMap<String, Entry>,
    swept: Instant,
}

pub struct IpRateLimiter {
    inner: Mutex<Inner>,
    window: Duration,
    limit: i64,
    max_keys: usize,
}

impl IpRateLimiter {
    pub fn new(window: Duration, limit: i64, max_keys: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                swept: Instant::now(),
            }),
            window,
            limit,
            max_keys,
        }
    }

    pub fn allow(&self, ip: &str) -> bool {
        self.allow_at(ip, Instant::now())
    }

    pub fn allow_at(&self, ip: &str, now: Instant) -> bool {
        if self.limit <= 0 {
            return true;
        }
        let mut inner = self.inner.lock();
        let sweep_due = now.saturating_duration_since(inner.swept) >= Duration::from_secs(1);
        let table_full = self.max_keys > 0 && inner.entries.len() >= self.max_keys;
        if sweep_due || table_full {
            let window = self.window;
            inner
                .entries
                .retain(|_, entry| now.saturating_duration_since(entry.started) < window);
            inner.swept = now;
        }

        match inner.entries.get_mut(ip) {
            None => {
                if self.max_keys > 0 && inner.entries.len() >= self.max_keys {
                    return false;
                }
                inner.entries.insert(
                    ip.to_string(),
                    Entry {
                        started: now,
                        count: 1,
                    },
                );
                true
            }
            Some(entry) if now.saturating_duration_since(entry.started) >= self.window => {
                entry.started = now;
                entry.count = 1;
                true
            }
            Some(entry) => {
                if entry.count as i64 >= self.limit {
                    return false;
                }
                entry.count += 1;
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_exactly_the_limit_per_window() {
        let limiter = IpRateLimiter::new(Duration::from_secs(60), 2, 100);
        assert!(limiter.allow("203.0.113.10"));
        assert!(limiter.allow("203.0.113.10"));
        assert!(!limiter.allow("203.0.113.10"));
        assert!(limiter.allow("203.0.113.11"));
    }

    #[test]
    fn expired_entries_free_space_when_full() {
        let limiter = IpRateLimiter::new(Duration::from_secs(60), 5, 1);
        let now = Instant::now();
        assert!(limiter.allow_at("203.0.113.20", now));
        assert!(!limiter.allow_at("203.0.113.21", now));
        assert!(limiter.allow_at("203.0.113.21", now + Duration::from_secs(120)));
    }
}
