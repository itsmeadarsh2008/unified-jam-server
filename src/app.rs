//! Application state, router assembly, CORS and background sweeps.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{
    header::{
        ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
        ORIGIN, VARY,
    },
    HeaderValue, Method, StatusCode,
};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;
use tokio::net::TcpStream;

use crate::clock;
use crate::config::Config;
use crate::hub::Hub;
use crate::party::PartyStore;
use crate::presence::Tracker;
use crate::rate_limit::IpRateLimiter;
use crate::routes;
use crate::wire;

pub struct AppState {
    pub config: Arc<Config>,
    pub store: Arc<PartyStore>,
    pub hub: Arc<Hub>,
    pub create_limiter: Arc<IpRateLimiter>,
    pub presence: Arc<Tracker>,
    pub presence_limiter: Arc<IpRateLimiter>,
}

impl AppState {
    pub fn new(config: Config) -> Arc<Self> {
        let config = Arc::new(config);
        Arc::new(Self {
            store: Arc::new(PartyStore::new()),
            hub: Arc::new(Hub::new(config.broadcast_capacity)),
            create_limiter: Arc::new(IpRateLimiter::new(
                Duration::from_secs(60),
                config.create_rate_per_minute,
                config.rate_limit_max_entries,
            )),
            presence: Arc::new(Tracker::new(
                Duration::from_secs(
                    (config.presence_interval_sec + config.presence_grace_sec).max(0) as u64,
                ),
                config.presence_max_entries,
            )),
            presence_limiter: Arc::new(IpRateLimiter::new(
                Duration::from_secs(60),
                config.presence_pings_per_minute,
                config.presence_rate_limit_max_ips,
            )),
            config,
        })
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    let app = Router::new()
        .route("/", axum::routing::get(routes::root))
        .route("/healthz", axum::routing::get(routes::healthz))
        .route("/api/time", axum::routing::get(routes::time))
        .route("/api/parties", axum::routing::post(routes::create_party))
        .route(
            "/api/parties/{code}/join",
            axum::routing::post(routes::join_party),
        )
        .route("/api/parties/{code}", axum::routing::get(routes::get_party))
        .route(
            "/api/parties/{code}/preview",
            axum::routing::get(routes::preview_party),
        )
        .route(
            "/api/parties/{code}/leave",
            axum::routing::post(routes::leave_party),
        )
        .route("/api/presence", axum::routing::post(routes::presence_ping))
        .route("/api/stats/live", axum::routing::get(routes::live_stats))
        .route(
            "/api/stats/live/badge.svg",
            axum::routing::get(routes::live_badge),
        )
        .route("/invite/{code}", axum::routing::get(crate::invite::handler))
        .route(
            "/showcase/koi-pond.js",
            axum::routing::get(crate::showcase::koi_script),
        )
        .route(
            "/showcase/koi-wide.avif",
            axum::routing::get(crate::showcase::koi_wide),
        )
        .route(
            "/showcase/koi-tall.avif",
            axum::routing::get(crate::showcase::koi_tall),
        )
        .route(
            "/showcase/bitchord-icon.webp",
            axum::routing::get(crate::showcase::bitchord_icon),
        )
        .route(
            "/showcase/mochy-logo.svg",
            axum::routing::get(crate::showcase::mochy_logo),
        )
        .route(
            "/showcase/metrolist-icon.png",
            axum::routing::get(crate::showcase::metrolist_icon),
        )
        .route("/ws/parties/{code}", axum::routing::get(crate::ws::handler))
        // Mochy Music (`/l2g`) and Metrolist (`/ws`) share the same rooms.
        .route("/l2g/health", axum::routing::get(crate::mochy::health))
        .route("/l2g/rooms", axum::routing::post(crate::mochy::create_room))
        .route(
            "/l2g/rooms/{code}",
            axum::routing::get(crate::mochy::get_room),
        )
        .route(
            "/l2g/rooms/{code}/ws",
            axum::routing::get(crate::mochy::ws_handler),
        )
        .route("/ws", axum::routing::get(crate::metrolist::ws_handler))
        .with_state(state.clone());

    app.layer(middleware::from_fn_with_state(state, cors))
}

async fn cors(State(state): State<Arc<AppState>>, request: Request, next: Next) -> Response {
    let origin = request
        .headers()
        .get(ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let allowed = !origin.is_empty() && state.config.is_allowed_origin(&origin);

    if request.method() == Method::OPTIONS {
        if !origin.is_empty() && !allowed {
            return plain_response(StatusCode::FORBIDDEN, "origin not allowed\n");
        }
        return StatusCode::NO_CONTENT.into_response();
    }

    let mut response = next.run(request).await;
    if allowed {
        let headers = response.headers_mut();
        if !headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN) {
            if let Ok(value) = HeaderValue::from_str(&origin) {
                headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, value);
                headers.insert(VARY, HeaderValue::from_static("Origin"));
                headers.insert(
                    ACCESS_CONTROL_ALLOW_METHODS,
                    HeaderValue::from_static("GET, POST, OPTIONS"),
                );
                headers.insert(
                    ACCESS_CONTROL_ALLOW_HEADERS,
                    HeaderValue::from_static("Content-Type, Authorization"),
                );
            }
        }
    }
    response
}

pub fn plain_response(status: StatusCode, body: impl Into<String>) -> Response {
    (
        status,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )],
        body.into(),
    )
        .into_response()
}

/// Low-latency socket tuning applied to every accepted TCP connection,
/// including WebSocket upgrades.
pub fn tune_stream(stream: &mut TcpStream) {
    if let Err(err) = stream.set_nodelay(true) {
        tracing::trace!(%err, "TCP_NODELAY failed");
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let fd = stream.as_raw_fd();
        let one: libc::c_int = 1;
        // Best effort; Linux resets quickack mode after a while, but it still
        // removes delayed ACKs from the first, latency-critical exchange.
        unsafe {
            libc::setsockopt(
                fd,
                libc::IPPROTO_TCP,
                libc::TCP_QUICKACK,
                &one as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
}

/// Start the heartbeat and presence sweepers. Both are deliberately cheap:
/// they clone party handles, never hold a store lock while locking a party,
/// and skip missed ticks rather than piling work up.
pub fn spawn_background_tasks(state: Arc<AppState>) {
    let heartbeat_state = state.clone();
    tokio::spawn(async move {
        let interval_ms = heartbeat_state.config.state_heartbeat_ms.max(1000) as u64;
        let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            heartbeat_once(&heartbeat_state);
        }
    });

    let presence_state = state.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(15));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            presence_state.presence.sweep(clock::now_ms());
        }
    });

    // Mochy's room timers (barrier, away grace, host failover, idle rooms).
    let mochy_state = state.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(crate::mochy::TICK_MS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            crate::mochy::tick_all(&mochy_state);
        }
    });

    // Metrolist's host failover, reconnect grace and empty-room cleanup.
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            crate::metrolist::tick_all(&state);
        }
    });
}

pub fn heartbeat_once(state: &AppState) {
    let now = clock::now_ms();

    for party in state.store.all() {
        if !state
            .hub
            .watched(party.code(), crate::party::Origin::Bitchord)
        {
            continue;
        }
        let frame = {
            let party_state = party.lock();
            wire::state_frame_bytes(&party_state, now)
        };
        state.hub.broadcast(party.code(), frame);
    }

    let changed = state.store.sweep(
        now,
        state.config.disconnect_grace_ms,
        state.config.party_max_age_ms,
        state.config.empty_party_ttl_ms,
    );
    for party in changed {
        let room = state.hub.room(party.code());
        let mut party_state = party.lock();
        // Publish under the lock: this snapshot follows a sweep that removed
        // expired members, and a concurrent join must not be undone by it.
        state.hub.broadcast(
            party.code(),
            wire::members_frame_bytes(&party_state, clock::now_ms()),
        );
        // Other protocols show the same members; BitChord was just served.
        crate::sync::members_after(
            &mut party_state,
            &room,
            party.code(),
            crate::party::Origin::Bitchord,
        );
    }

    let live: HashSet<String> = state
        .store
        .all()
        .iter()
        .map(|party| party.code().to_string())
        .collect();
    for code in state.hub.active_codes() {
        if !live.contains(&code) {
            state.hub.drop_party(&code);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn heartbeat_expires_parties_and_drops_rooms() {
        let state = AppState::new(Config {
            empty_party_ttl_ms: 1,
            ..Config::default()
        });
        let party = state.store.create_with_limits(10, 5).unwrap();
        let _room = state.hub.room(party.code());
        tokio::time::sleep(Duration::from_millis(5)).await;
        heartbeat_once(&state);
        assert_eq!(state.store.len(), 0);
    }
}
