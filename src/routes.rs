//! REST handlers. Hot paths serialize once and return `Bytes`; no handler
//! holds a party lock across an await.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{
    header::{ACCESS_CONTROL_ALLOW_ORIGIN, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE},
    HeaderMap, StatusCode,
};
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::json;

use crate::app::{plain_response, AppState};
use crate::clock;
use crate::party::{Party, PartyError, Track};
use crate::presence::{self, Platform};
use crate::protocol::JoinRequest;
use crate::wire::{self, CreateResponse, MemberWire, PartyWire, Preview, PreviewMember};

pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ApiError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            code,
            message: message.into(),
        }
    }
}

impl From<PartyError> for ApiError {
    fn from(err: PartyError) -> Self {
        Self::new(err.status, err.code, err.message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = serde_json::to_vec(&json!({
            "error": self.code,
            "message": self.message,
        }))
        .unwrap_or_default();
        json_bytes(self.status, body)
    }
}

fn json_bytes(status: StatusCode, body: impl Into<Body>) -> Response {
    (status, [(CONTENT_TYPE, "application/json")], body.into()).into_response()
}

async fn read_json<T: DeserializeOwned>(body: Body, max: usize) -> Result<T, ApiError> {
    let bytes = axum::body::to_bytes(body, max)
        .await
        .map_err(|_| ApiError::new(413, "request_too_large", "Request body is too large."))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::new(422, "invalid_json", "Malformed JSON body."))
}

pub(crate) fn client_ip(state: &AppState, headers: &HeaderMap, addr: SocketAddr) -> String {
    if state.config.trust_proxy {
        if let Some(forwarded) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            let first = forwarded.split(',').next().unwrap_or("").trim();
            if !first.is_empty() {
                return first.to_string();
            }
        }
    }
    addr.ip().to_string()
}

pub fn parse_bearer(headers: &HeaderMap) -> String {
    let Some(value) = headers.get(AUTHORIZATION) else {
        return String::new();
    };
    let Ok(auth) = value.to_str() else {
        return String::new();
    };
    let Some((scheme, token)) = auth.split_once(' ') else {
        return String::new();
    };
    if scheme.eq_ignore_ascii_case("bearer") {
        token.trim().to_string()
    } else {
        String::new()
    }
}

pub async fn root(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if crate::home::wants_html(&headers) {
        return crate::home::render(&state, &headers);
    }
    json_bytes(
        StatusCode::OK,
        serde_json::to_vec(&json!({
            "service": "unified-jam-server",
            "members": state.store.member_count(),
            "parties": state.store.len(),
            "serverMs": clock::now_ms(),
        }))
        .unwrap_or_default(),
    )
}

pub async fn healthz() -> Response {
    json_bytes(
        StatusCode::OK,
        serde_json::to_vec(&json!({"ok": true, "serverMs": clock::now_ms()})).unwrap_or_default(),
    )
}

pub async fn time() -> Response {
    json_bytes(
        StatusCode::OK,
        serde_json::to_vec(&json!({"serverMs": clock::now_ms()})).unwrap_or_default(),
    )
}

fn create_response_bytes(
    party: &Party,
    state: &crate::party::PartyState,
    member_id: &str,
) -> Option<Bytes> {
    let member = state.members.get(member_id)?;
    let now = clock::now_ms();
    Some(wire::encode(&CreateResponse {
        code: party.code(),
        token: &member.token,
        you: MemberWire::new(member),
        party: PartyWire::new(state, party.code(), now),
    }))
}

pub async fn create_party(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let ip = client_ip(&state, &headers, addr);
    if !state.create_limiter.allow(&ip) {
        return ApiError::new(
            429,
            "create_rate_limited",
            "You can create up to two parties per minute. Please try again shortly.",
        )
        .into_response();
    }

    let mut request: JoinRequest = match read_json(body, state.config.request_max_bytes).await {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    if let Err(message) = request.validate() {
        return ApiError::new(422, "validation_error", message).into_response();
    }

    let max_members = request
        .max_members
        .map(|value| value as usize)
        .unwrap_or(state.config.max_members);
    let party = match state
        .store
        .create_with_limits(state.config.max_parties, max_members)
    {
        Ok(party) => party,
        Err(err) => return ApiError::from(err).into_response(),
    };

    if let Some(enabled) = request.autoplay_enabled {
        party.lock().playback.autoplay_enabled = enabled;
    }

    let outcome = {
        let mut party_state = party.lock();
        match party_state.join(
            &request.user_id,
            &request.device_id,
            &request.display_name,
            request.avatar_url.take(),
            state.config.control_rate_per_second,
            state.config.frame_rate_per_second,
        ) {
            Ok(member_id) => create_response_bytes(&party, &party_state, &member_id)
                .ok_or_else(|| PartyError::new(500, "server_error", "Failed to create party.")),
            Err(err) => Err(err),
        }
    };

    match outcome {
        Ok(bytes) => json_bytes(StatusCode::CREATED, bytes),
        Err(err) => {
            state.store.drop_party(party.code());
            ApiError::from(err).into_response()
        }
    }
}

pub async fn join_party(
    State(state): State<Arc<AppState>>,
    Path(code): Path<String>,
    body: Body,
) -> Response {
    let mut request: JoinRequest = match read_json(body, state.config.request_max_bytes).await {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    if let Err(message) = request.validate() {
        return ApiError::new(422, "validation_error", message).into_response();
    }

    let Some(party) = state.store.get(&code) else {
        return ApiError::new(404, "no_such_party", "No party with that code.").into_response();
    };

    let outcome = {
        let mut party_state = party.lock();
        match party_state.join(
            &request.user_id,
            &request.device_id,
            &request.display_name,
            request.avatar_url.take(),
            state.config.control_rate_per_second,
            state.config.frame_rate_per_second,
        ) {
            Ok(member_id) => create_response_bytes(&party, &party_state, &member_id)
                .ok_or_else(|| PartyError::new(500, "server_error", "Failed to join party.")),
            Err(err) => Err(err),
        }
    };

    match outcome {
        Ok(bytes) => json_bytes(StatusCode::OK, bytes),
        Err(err) => ApiError::from(err).into_response(),
    }
}

pub async fn get_party(
    State(state): State<Arc<AppState>>,
    Path(code): Path<String>,
    headers: HeaderMap,
) -> Response {
    let token = parse_bearer(&headers);
    if token.is_empty() {
        return ApiError::new(401, "unauthorized", "Missing bearer token.").into_response();
    }
    let Some(party) = state.store.get(&code) else {
        return ApiError::new(404, "no_such_party", "No party with that code.").into_response();
    };

    let outcome = {
        let party_state = party.lock();
        match party_state.authenticate(&token) {
            Ok(_) => Ok(wire::encode(&PartyWire::new(
                &party_state,
                party.code(),
                clock::now_ms(),
            ))),
            Err(err) => Err(err),
        }
    };
    match outcome {
        Ok(bytes) => json_bytes(StatusCode::OK, bytes),
        Err(err) => ApiError::from(err).into_response(),
    }
}

pub async fn preview_party(
    State(state): State<Arc<AppState>>,
    Path(code): Path<String>,
) -> Response {
    let Some(party) = state.store.get(&code) else {
        return ApiError::new(404, "no_such_party", "No party with that code.").into_response();
    };

    let bytes = {
        let party_state = party.lock();
        let members = party_state.visible_members();
        let host_name = members
            .iter()
            .find(|m| m.is_host)
            .map(|m| m.display_name.as_str())
            .unwrap_or("");
        let preview = Preview {
            code: party.code(),
            host_name,
            member_count: members.len(),
            max_members: party_state.max_members,
            is_full: members.len() >= party_state.max_members,
            members: members
                .into_iter()
                .map(|m| PreviewMember {
                    display_name: &m.display_name,
                    avatar_url: m.avatar_url.as_deref(),
                    is_host: m.is_host,
                })
                .collect(),
        };
        wire::encode(&preview)
    };
    json_bytes(StatusCode::OK, bytes)
}

pub async fn leave_party(
    State(state): State<Arc<AppState>>,
    Path(code): Path<String>,
    headers: HeaderMap,
) -> Response {
    let token = parse_bearer(&headers);
    if token.is_empty() {
        return ApiError::new(401, "unauthorized", "Missing bearer token.").into_response();
    }
    let Some(party) = state.store.get(&code) else {
        return ApiError::new(404, "no_such_party", "No party with that code.").into_response();
    };

    let room = state.hub.room(party.code());
    let removed = {
        let mut party_state = party.lock();
        match party_state.authenticate(&token) {
            Ok(member_id) => {
                party_state.remove(&member_id);
                // Publish while the lock is held so a concurrent join cannot
                // land a newer member list before this older one.
                let frame = wire::members_frame_bytes(&party_state, clock::now_ms());
                state.hub.send(
                    party.code(),
                    &member_id,
                    wire::bye_frame_bytes("left", None),
                );
                state.hub.close(party.code(), &member_id);
                state.hub.broadcast(party.code(), frame);
                // BitChord was served above; keep the other protocols in step.
                crate::sync::members_after(
                    &mut party_state,
                    &room,
                    party.code(),
                    crate::party::Origin::Bitchord,
                );
                Ok(())
            }
            Err(err) => Err(err),
        }
    };

    match removed {
        Ok(()) => json_bytes(
            StatusCode::OK,
            serde_json::to_vec(&json!({"ok": true})).unwrap_or_default(),
        ),
        Err(err) => ApiError::from(err).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct PresenceBody {
    #[serde(default)]
    id: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    open: Option<bool>,
}

pub async fn presence_ping(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let ip = client_ip(&state, &headers, addr);
    if !state.presence_limiter.allow(&ip) {
        return ApiError::new(
            429,
            "rate_limited",
            "Too many presence pings from this address.",
        )
        .into_response();
    }

    let body: PresenceBody = match read_json(body, state.config.request_max_bytes).await {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let Some(id) = presence::parse_id(&body.id) else {
        return ApiError::new(422, "invalid_id", "id must be a UUID.").into_response();
    };
    let Some(platform) = presence::parse_platform(&body.platform) else {
        return ApiError::new(
            422,
            "invalid_platform",
            "platform must be android, pc or browser.",
        )
        .into_response();
    };
    let Some(open) = body.open else {
        return ApiError::new(422, "invalid_open", "open must be true or false.").into_response();
    };

    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let web = !origin.is_empty();
    if (platform == Platform::Browser) != web || (web && !state.config.is_allowed_origin(origin)) {
        return ApiError::new(
            403,
            "origin_not_allowed",
            "Presence is only accepted from the apps and the web player.",
        )
        .into_response();
    }

    if open {
        state.presence.ping(id, platform, clock::now_ms());
    } else {
        state.presence.close(id);
    }
    json_bytes(
        StatusCode::OK,
        serde_json::to_vec(&json!({"intervalSec": state.config.presence_interval_sec}))
            .unwrap_or_default(),
    )
}

pub async fn live_stats(State(state): State<Arc<AppState>>) -> Response {
    let counts = state.presence.counts();
    let mut response = json_bytes(
        StatusCode::OK,
        serde_json::to_vec(&*counts).unwrap_or_default(),
    );
    let headers = response.headers_mut();
    headers.insert(
        ACCESS_CONTROL_ALLOW_ORIGIN,
        axum::http::HeaderValue::from_static("*"),
    );
    headers.insert(
        CACHE_CONTROL,
        axum::http::HeaderValue::from_static("public, max-age=15"),
    );
    response
}

pub async fn live_badge(State(state): State<Arc<AppState>>) -> Response {
    let counts = state.presence.counts();
    let value = counts.online.to_string();
    let value_width = 8.25 * value.len() as f64 + 24.0;
    let width = 124.25 + value_width;
    let value_center = (124.25 + value_width / 2.0) * 10.0;
    let value_text_length = 82.5 * value.len() as f64;
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="28" role="img" aria-label="LISTENING NOW: {value}"><title>LISTENING NOW: {value}</title><g shape-rendering="crispEdges"><rect width="124.25" height="28" fill="#0d1117"/><rect x="124.25" width="{value_width}" height="28" fill="#fb4f67"/></g><g fill="#fff" text-anchor="middle" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" text-rendering="geometricPrecision" font-size="100"><text transform="scale(.1)" x="621.25" y="175" textLength="1002.5">LISTENING NOW</text><text transform="scale(.1)" x="{value_center}" y="175" textLength="{value_text_length}" font-weight="bold">{value}</text></g></svg>"##
    );
    let mut response = (
        StatusCode::OK,
        [(CONTENT_TYPE, "image/svg+xml;charset=utf-8")],
        svg.into_bytes(),
    )
        .into_response();
    let headers = response.headers_mut();
    headers.insert(
        ACCESS_CONTROL_ALLOW_ORIGIN,
        axum::http::HeaderValue::from_static("*"),
    );
    headers.insert(
        CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-cache, no-store, must-revalidate, max-age=0"),
    );
    response
}

/// Kept public for the WebSocket path's handshake errors.
pub fn ws_plain_error(status: StatusCode, message: &str) -> Response {
    plain_response(status, message)
}

// Silence an unused-import warning when only the WebSocket module uses Track.
#[allow(dead_code)]
fn _track_type_marker(_: &Track) {}
