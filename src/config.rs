//! Environment configuration. Every knob is optional and has a safe default.

use std::env;
use tracing::warn;
use url::Url;

#[derive(Debug, Clone)]
pub struct Config {
    pub max_members: usize,
    pub state_heartbeat_ms: i64,
    pub play_lead_ms: i64,
    pub disconnect_grace_ms: i64,
    pub empty_party_ttl_ms: i64,
    pub party_max_age_ms: i64,
    pub control_rate_per_second: f64,
    pub max_upcoming_queue: i64,
    pub max_queue_length: usize,
    pub max_parties: usize,
    pub create_rate_per_minute: i64,
    pub rate_limit_max_entries: usize,
    pub request_max_bytes: usize,
    pub websocket_max_bytes: usize,
    pub connection_idle_ms: i64,
    pub frame_rate_per_second: f64,
    pub allowed_origins: Vec<String>,
    pub trust_proxy: bool,
    pub public_origin: Option<String>,
    pub port: u16,
    pub presence_interval_sec: i64,
    pub presence_grace_sec: i64,
    pub presence_max_entries: usize,
    pub presence_pings_per_minute: i64,
    pub presence_rate_limit_max_ips: usize,
    /// Per-party fan-out ring size. Bigger tolerates longer client stalls.
    pub broadcast_capacity: usize,
    /// Largest room a Mochy client may create or grow to.
    pub mochy_max_room_size: usize,
}

impl Default for Config {
    fn default() -> Self {
        let max_upcoming_queue = 25;
        Self {
            max_members: 5,
            state_heartbeat_ms: 5_000,
            play_lead_ms: 350,
            disconnect_grace_ms: 45_000,
            empty_party_ttl_ms: 120_000,
            party_max_age_ms: 12 * 60 * 60 * 1000,
            control_rate_per_second: 25.0,
            max_upcoming_queue,
            max_queue_length: 1 + max_upcoming_queue as usize,
            max_parties: 50,
            create_rate_per_minute: 2,
            rate_limit_max_entries: 10_000,
            request_max_bytes: 16 * 1024,
            websocket_max_bytes: 16 * 1024,
            connection_idle_ms: 15 * 60 * 1000,
            frame_rate_per_second: 30.0,
            allowed_origins: Vec::new(),
            trust_proxy: false,
            public_origin: None,
            port: 8000,
            presence_interval_sec: 300,
            presence_grace_sec: 90,
            presence_max_entries: 200_000,
            presence_pings_per_minute: 20,
            presence_rate_limit_max_ips: 100_000,
            broadcast_capacity: 256,
            mochy_max_room_size: 6,
        }
    }
}

impl Config {
    pub fn from_env() -> Self {
        let max_upcoming_queue = get_i64("JAM_MAX_UPCOMING_QUEUE", 25);
        Self {
            max_members: get_i64("JAM_MAX_MEMBERS", 5).max(0) as usize,
            state_heartbeat_ms: get_i64("JAM_STATE_HEARTBEAT_MS", 5_000),
            play_lead_ms: get_i64("JAM_PLAY_LEAD_MS", 350),
            disconnect_grace_ms: get_i64("JAM_DISCONNECT_GRACE_MS", 45_000),
            empty_party_ttl_ms: get_i64("JAM_EMPTY_PARTY_TTL_MS", 120_000),
            party_max_age_ms: get_i64("JAM_PARTY_MAX_AGE_MS", 12 * 60 * 60 * 1000),
            control_rate_per_second: get_i64("JAM_CONTROL_RATE_PER_SECOND", 25) as f64,
            max_upcoming_queue,
            max_queue_length: get_i64("JAM_MAX_QUEUE_LENGTH", 1 + max_upcoming_queue).max(0)
                as usize,
            max_parties: get_i64("JAM_MAX_PARTIES", 50).max(0) as usize,
            create_rate_per_minute: get_i64("JAM_CREATE_RATE_PER_MINUTE", 2),
            rate_limit_max_entries: get_i64("JAM_RATE_LIMIT_MAX_ENTRIES", 10_000).max(0) as usize,
            request_max_bytes: get_i64("JAM_REQUEST_MAX_BYTES", 16 * 1024).max(1) as usize,
            websocket_max_bytes: get_i64("JAM_WEBSOCKET_MAX_BYTES", 16 * 1024).max(1) as usize,
            connection_idle_ms: get_i64("JAM_CONNECTION_IDLE_MS", 15 * 60 * 1000),
            frame_rate_per_second: get_i64("JAM_FRAME_RATE_PER_SECOND", 30) as f64,
            allowed_origins: get_csv("JAM_ALLOWED_ORIGINS"),
            trust_proxy: get_bool("JAM_TRUST_PROXY", false),
            public_origin: get_origin("JAM_PUBLIC_ORIGIN"),
            port: get_i64("PORT", 8000).clamp(1, u16::MAX as i64) as u16,
            presence_interval_sec: get_i64("JAM_PRESENCE_INTERVAL_SEC", 300),
            presence_grace_sec: get_i64("JAM_PRESENCE_GRACE_SEC", 90),
            presence_max_entries: get_i64("JAM_PRESENCE_MAX_ENTRIES", 200_000).max(0) as usize,
            presence_pings_per_minute: get_i64("JAM_PRESENCE_PINGS_PER_MINUTE", 20),
            presence_rate_limit_max_ips: get_i64("JAM_PRESENCE_RATE_LIMIT_MAX_IPS", 100_000).max(0)
                as usize,
            broadcast_capacity: get_i64("JAM_BROADCAST_CAPACITY", 256).clamp(8, 65_536) as usize,
            mochy_max_room_size: get_i64("JAM_MOCHY_MAX_ROOM_SIZE", 6).clamp(1, 10) as usize,
        }
    }

    /// Deliberately no wildcard: browser clients must be named.
    pub fn is_allowed_origin(&self, origin: &str) -> bool {
        self.allowed_origins.iter().any(|allowed| allowed == origin)
    }
}

fn get_i64(key: &str, fallback: i64) -> i64 {
    match env::var(key) {
        Ok(raw) => raw.trim().parse::<i64>().unwrap_or(fallback),
        Err(_) => fallback,
    }
}

fn get_bool(key: &str, fallback: bool) -> bool {
    match env::var(key) {
        Ok(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "t" | "true" => true,
            "0" | "f" | "false" => false,
            _ => fallback,
        },
        Err(_) => fallback,
    }
}

fn get_csv(key: &str) -> Vec<String> {
    match env::var(key) {
        Ok(raw) => raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn get_origin(key: &str) -> Option<String> {
    let raw = env::var(key).ok()?;
    let value = raw.trim().trim_end_matches('/').to_string();
    if value.is_empty() {
        return None;
    }
    let valid = Url::parse(&value).ok().is_some_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.host_str().is_some()
            && (u.path().is_empty() || u.path() == "/")
            && u.query().is_none()
            && u.fragment().is_none()
            && u.username().is_empty()
            && u.password().is_none()
    });
    if valid {
        Some(value)
    } else {
        warn!(%key, %value, "ignoring invalid public origin");
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_stable() {
        let c = Config::default();
        assert_eq!(c.max_members, 5);
        assert_eq!(c.max_upcoming_queue, 25);
        assert_eq!(c.max_queue_length, 26);
        assert_eq!(c.state_heartbeat_ms, 5_000);
        assert_eq!(c.play_lead_ms, 350);
        assert_eq!(c.port, 8000);
    }
}
