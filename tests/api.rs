//! End-to-end tests: real TCP listener, real HTTP, real WebSocket.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::ClientRequestBuilder;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use unified_jam_server::app::{self, AppState};
use unified_jam_server::clock;
use unified_jam_server::config::Config;

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct TestServer {
    addr: SocketAddr,
    state: Arc<AppState>,
    handle: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl TestServer {
    async fn start(config: Config) -> Self {
        let state = AppState::new(config);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = app::router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            addr,
            state,
            handle,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn ws_url(&self, code: &str) -> String {
        format!("ws://{}/ws/parties/{}", self.addr, code)
    }
}

async fn create_party(server: &TestServer) -> Value {
    let response = reqwest::Client::new()
        .post(server.url("/api/parties"))
        .json(&json!({
            "userId": "u-host",
            "deviceId": "d-host",
            "displayName": "Host",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201, "create party failed");
    response.json().await.unwrap()
}

async fn join_party(server: &TestServer, code: &str, device: &str, name: &str) -> Value {
    let response = reqwest::Client::new()
        .post(server.url(&format!("/api/parties/{code}/join")))
        .json(&json!({
            "userId": format!("u-{device}"),
            "deviceId": format!("d-{device}"),
            "displayName": name,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "join party failed");
    response.json().await.unwrap()
}

async fn connect(server: &TestServer, code: &str, token: &str) -> Ws {
    let request = ClientRequestBuilder::new(server.ws_url(code).parse().unwrap())
        .with_header("Authorization", format!("Bearer {token}"));
    let (ws, _) = connect_async(request).await.expect("websocket connect");
    ws
}

async fn connect_subprotocol(server: &TestServer, code: &str, token: &str) -> (Ws, String) {
    let request = ClientRequestBuilder::new(server.ws_url(code).parse().unwrap())
        .with_sub_protocol("bitchord.v1")
        .with_sub_protocol(format!("bitchord.token.{token}"));
    let (ws, response) = connect_async(request).await.expect("websocket connect");
    let protocol = response
        .headers()
        .get("sec-websocket-protocol")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    (ws, protocol)
}

async fn next_json(ws: &mut Ws) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("timed out waiting for a frame")
            .expect("socket ended")
            .expect("websocket error");
        match message {
            Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
            Message::Binary(data) => return serde_json::from_slice(&data).unwrap(),
            Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("unexpected websocket message: {other:?}"),
        }
    }
}

async fn next_of_type(ws: &mut Ws, kind: &str) -> Value {
    loop {
        let frame = next_json(ws).await;
        if frame["type"] == kind {
            return frame;
        }
    }
}

/// Skip members frames that were broadcast before the change under test.
async fn next_members_until(ws: &mut Ws, predicate: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..20 {
        let frame = next_of_type(ws, "members").await;
        if predicate(&frame) {
            return frame;
        }
    }
    panic!("no matching members frame arrived");
}

async fn send_json(ws: &mut Ws, value: Value) {
    ws.send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

#[tokio::test]
async fn rest_and_websocket_flow() {
    let server = TestServer::start(Config::default()).await;
    let created = create_party(&server).await;
    let code = created["code"].as_str().unwrap().to_string();
    let token = created["token"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 6);
    assert_eq!(created["you"]["displayName"], "Host");
    // Member frames always include avatarUrl, emitting null when absent; do
    // not silently drop the key, which strict Kotlin decoders reject.
    assert_eq!(
        created["you"].as_object().unwrap().get("avatarUrl"),
        Some(&Value::Null)
    );
    assert_eq!(created["party"]["maxMembers"], 5);
    assert_eq!(created["party"]["members"].as_array().unwrap().len(), 1);
    // The snapshot carries the queue, the state frame does not.
    assert!(created["party"]["queue"]["items"].is_array());

    let preview: Value = reqwest::get(server.url(&format!("/api/parties/{code}/preview")))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(preview["hostName"], "Host");
    assert_eq!(preview["memberCount"], 1);
    assert_eq!(preview["isFull"], false);

    let joined = join_party(&server, &code, "guest", "Guest").await;
    assert_eq!(joined["you"]["isHost"], false);
    assert_eq!(joined["party"]["members"].as_array().unwrap().len(), 2);

    // Bearer authentication on the REST snapshot.
    let snapshot: Value = reqwest::Client::new()
        .get(server.url(&format!("/api/parties/{code}")))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["code"], code);
    assert!(snapshot["playback"]["track"].is_null());

    let unauthorized = reqwest::Client::new()
        .get(server.url(&format!("/api/parties/{code}")))
        .bearer_auth("wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), 401);

    let mut ws = connect(&server, &code, &token).await;
    let welcome = next_of_type(&mut ws, "welcome").await;
    assert_eq!(welcome["you"]["displayName"], "Host");
    assert_eq!(welcome["party"]["code"], code);
    assert_eq!(welcome["party"]["queue"]["items"], json!([]));

    send_json(&mut ws, json!({"type": "ping", "clientMs": 123456789})).await;
    let pong = next_of_type(&mut ws, "pong").await;
    assert_eq!(pong["clientMs"], 123456789);
    assert!(pong["serverMs"].as_i64().unwrap() > 0);

    send_json(
        &mut ws,
        json!({
            "type": "control",
            "action": "queueAdd",
            "track": {"videoId": "song_1", "title": "Track One", "artist": "Artist"},
        }),
    )
    .await;
    let queue = next_of_type(&mut ws, "queue").await;
    assert_eq!(queue["queue"]["items"].as_array().unwrap().len(), 1);
    let state = next_of_type(&mut ws, "state").await;
    assert_eq!(state["playback"]["queueLength"], 1);
    let activity = next_of_type(&mut ws, "activity").await;
    assert_eq!(activity["action"], "queueAdd");

    send_json(&mut ws, json!({"type": "syncQueue"})).await;
    let synced = next_of_type(&mut ws, "queue").await;
    assert_eq!(synced["queue"]["seq"], queue["queue"]["seq"]);

    send_json(&mut ws, json!({"type": "control", "action": "bogus"})).await;
    let error = next_of_type(&mut ws, "error").await;
    assert_eq!(error["error"], "unknown_action");

    // A control that changes playback broadcasts a state frame whose anchor
    // is ahead of the server clock by the play lead.
    send_json(&mut ws, json!({"type": "control", "action": "play"})).await;
    let played = next_of_type(&mut ws, "state").await;
    assert_eq!(played["playback"]["isPlaying"], true);
    let anchor = played["playback"]["anchorMs"].as_i64().unwrap();
    let server_ms = played["serverMs"].as_i64().unwrap();
    assert!(anchor >= server_ms + 300);
    assert!(anchor <= server_ms + 400);

    ws.close(None).await.unwrap();
}

#[tokio::test]
async fn websocket_subprotocol_token_and_bad_tokens() {
    let server = TestServer::start(Config::default()).await;
    let created = create_party(&server).await;
    let code = created["code"].as_str().unwrap();
    let token = created["token"].as_str().unwrap();

    let (mut ws, protocol) = connect_subprotocol(&server, code, token).await;
    assert_eq!(protocol, "bitchord.v1", "token must never be echoed back");
    let welcome = next_of_type(&mut ws, "welcome").await;
    assert_eq!(welcome["type"], "welcome");

    let request = ClientRequestBuilder::new(server.ws_url(code).parse().unwrap());
    let err = connect_async(request).await.unwrap_err();
    match err {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            assert_eq!(response.status(), 401);
        }
        other => panic!("expected HTTP 401, got {other:?}"),
    }

    let request = ClientRequestBuilder::new(server.ws_url(code).parse().unwrap())
        .with_sub_protocol("bitchord.v1")
        .with_sub_protocol("bitchord.token.nottherighttoken");
    let err = connect_async(request).await.unwrap_err();
    match err {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            assert_eq!(response.status(), 401);
        }
        other => panic!("expected HTTP 401, got {other:?}"),
    }
}

#[tokio::test]
async fn presence_and_badge_are_exact() {
    let server = TestServer::start(Config::default()).await;
    let client = reqwest::Client::new();

    let response = client
        .post(server.url("/api/presence"))
        .json(&json!({
            "id": "3f2b8c1e-9a4d-4e6f-8b7a-1c2d3e4f5a6b",
            "platform": "android",
            "open": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.json::<Value>().await.unwrap()["intervalSec"], 300);

    // The production sweeper runs every 15s; tests tick it directly.
    server.state.presence.sweep(clock::now_ms());

    let stats = reqwest::get(server.url("/api/stats/live")).await.unwrap();
    assert_eq!(
        stats.headers().get("access-control-allow-origin").unwrap(),
        "*"
    );
    let stats: Value = stats.json().await.unwrap();
    assert_eq!(stats["online"], 1);
    assert_eq!(stats["android"], 1);
    assert_eq!(stats["pc"], 0);

    let badge = reqwest::get(server.url("/api/stats/live/badge.svg"))
        .await
        .unwrap();
    assert_eq!(
        badge.headers().get("cache-control").unwrap(),
        "no-cache, no-store, must-revalidate, max-age=0"
    );
    let body = badge.text().await.unwrap();
    let want = r##"<svg xmlns="http://www.w3.org/2000/svg" width="156.5" height="28" role="img" aria-label="LISTENING NOW: 1"><title>LISTENING NOW: 1</title><g shape-rendering="crispEdges"><rect width="124.25" height="28" fill="#0d1117"/><rect x="124.25" width="32.25" height="28" fill="#fb4f67"/></g><g fill="#fff" text-anchor="middle" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" text-rendering="geometricPrecision" font-size="100"><text transform="scale(.1)" x="621.25" y="175" textLength="1002.5">LISTENING NOW</text><text transform="scale(.1)" x="1403.75" y="175" textLength="82.5" font-weight="bold">1</text></g></svg>"##;
    assert_eq!(body, want);
}

#[tokio::test]
async fn presence_origin_rules() {
    let config = Config {
        allowed_origins: vec!["https://web.example.test".into()],
        ..Config::default()
    };
    let server = TestServer::start(config).await;
    let client = reqwest::Client::new();
    let id = "3f2b8c1e-9a4d-4e6f-8b7a-1c2d3e4f5a6b";

    // A browser must name a known origin.
    let response = client
        .post(server.url("/api/presence"))
        .json(&json!({"id": id, "platform": "browser", "open": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);

    let response = client
        .post(server.url("/api/presence"))
        .header("Origin", "https://web.example.test")
        .json(&json!({"id": id, "platform": "browser", "open": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);

    // A native platform must not pretend to be a browser page.
    let response = client
        .post(server.url("/api/presence"))
        .header("Origin", "https://web.example.test")
        .json(&json!({"id": id, "platform": "android", "open": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);

    // Unknown browser origins are refused.
    let response = client
        .post(server.url("/api/presence"))
        .header("Origin", "https://evil.example.test")
        .json(&json!({"id": id, "platform": "browser", "open": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
}

#[tokio::test]
async fn invite_links_carry_the_server_origin() {
    let server = TestServer::start(Config::default()).await;
    let created = create_party(&server).await;
    let code = created["code"].as_str().unwrap();

    let response = reqwest::get(server.url(&format!("/invite/{code}")))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let content = response.text().await.unwrap();
    assert!(content.contains("Unified JAM Server"));
    assert!(!content.contains("BitChord Listen Together"));
    assert!(content.contains("Host+Grotesk"));
    assert!(content.contains("JetBrains+Mono"));
    assert!(content.contains(r#"viewBox="0 0 400 400""#));
    assert!(!content.contains("{{"), "unfilled placeholder in invite");
    assert!(content.contains(&format!("bitchord://party/{code}")));
    assert!(content.contains(&format!("{code}00")));
    let encoded = format!("server=http%3A%2F%2F127.0.0.1%3A{}", server.addr.port());
    assert!(content.contains(&encoded), "missing {encoded} in invite");

    // Metrolist's eight-character alias resolves to the same invite page.
    let alias = reqwest::get(server.url(&format!("/invite/{code}00")))
        .await
        .unwrap();
    assert_eq!(alias.status(), 200);
    assert!(alias
        .text()
        .await
        .unwrap()
        .contains(&format!("bitchord://party/{code}")));

    let missing = reqwest::get(server.url("/invite/ZZZZZZ")).await.unwrap();
    assert_eq!(missing.status(), 404);
    let missing_body = missing.text().await.unwrap();
    assert!(missing_body.contains("Unified JAM Server"));

    let bad = reqwest::get(server.url("/invite/nope")).await.unwrap();
    assert_eq!(bad.status(), 400);

    let config = Config {
        public_origin: Some("https://party.example.com".into()),
        ..Config::default()
    };
    let public = TestServer::start(config).await;
    let created = create_party(&public).await;
    let code = created["code"].as_str().unwrap();
    let content = reqwest::get(public.url(&format!("/invite/{code}")))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(content.contains("server=https%3A%2F%2Fparty.example.com"));
}

#[tokio::test]
async fn root_serves_homepage_to_browsers_and_status_json_to_api_clients() {
    let server = TestServer::start(Config::default()).await;
    let _created = create_party(&server).await;

    let status: Value = reqwest::get(server.url("/"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["service"], "unified-jam-server");
    assert_eq!(status["parties"], 1);

    let response = reqwest::Client::new()
        .get(server.url("/"))
        .header("Accept", "text/html,application/xhtml+xml,*/*;q=0.8")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/html"));
    let body = response.text().await.unwrap();
    assert!(body.contains("Unified JAM Server"));
    assert!(body.contains("Host+Grotesk"));
    assert!(body.contains("JetBrains+Mono"));
    assert!(body.contains(r#"viewBox="0 0 400 400""#));
    let origin = format!("http://127.0.0.1:{}", server.addr.port());
    assert!(body.contains(&origin));
    assert!(body.contains(&format!("ws://127.0.0.1:{}/ws", server.addr.port())));
    assert!(
        body.contains("data-copy"),
        "homepage lacks server copy button"
    );
    assert!(body.contains("Copy server address"));
    assert!(body.contains("/showcase/bitchord-icon.webp"));
    assert!(body.contains("/showcase/mochy-logo.svg"));
    assert!(body.contains("/showcase/metrolist-icon.png"));
    assert!(body.contains("panel-logo"));
    assert!(body.contains("pointer: coarse"));
    assert!(!body.contains("{{"), "unfilled placeholder in homepage");
}

#[tokio::test]
async fn joining_broadcasts_members_and_leave_removes_them() {
    let server = TestServer::start(Config::default()).await;
    let created = create_party(&server).await;
    let code = created["code"].as_str().unwrap().to_string();
    let token = created["token"].as_str().unwrap().to_string();
    let host_id = created["you"]["memberId"].as_str().unwrap().to_string();

    let mut host = connect(&server, &code, &token).await;
    let _welcome = next_of_type(&mut host, "welcome").await;
    let initial = next_of_type(&mut host, "members").await;
    assert_eq!(initial["members"].as_array().unwrap().len(), 1);

    let guest = join_party(&server, &code, "guest", "Guest").await;
    let guest_token = guest["token"].as_str().unwrap().to_string();
    let guest_id = guest["you"]["memberId"].as_str().unwrap().to_string();

    // A REST join only adds the member; the room learns about it when that
    // device opens its socket and the connected snapshot is broadcast.
    let preview: Value = reqwest::get(server.url(&format!("/api/parties/{code}/preview")))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(preview["memberCount"], 2);

    let mut guest_ws = connect(&server, &code, &guest_token).await;
    let _welcome = next_of_type(&mut guest_ws, "welcome").await;
    let members = next_of_type(&mut host, "members").await;
    assert_eq!(members["members"].as_array().unwrap().len(), 2);
    let guest_wire = members["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|member| member["memberId"] == guest_id)
        .unwrap();
    assert_eq!(guest_wire["connected"], true);

    // A REST leave removes the member and closes the live socket.
    let response = reqwest::Client::new()
        .post(server.url(&format!("/api/parties/{code}/leave")))
        .bearer_auth(&guest_token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);

    let bye = next_of_type(&mut guest_ws, "bye").await;
    assert_eq!(bye["reason"], "left");
    let remaining = next_members_until(&mut host, |frame| {
        frame["members"]
            .as_array()
            .is_some_and(|members| members.iter().all(|member| member["memberId"] != guest_id))
    })
    .await;
    let remaining = remaining["members"].as_array().unwrap();
    assert!(remaining
        .iter()
        .all(|member| member["memberId"] != guest_id));
    assert!(remaining.iter().any(|member| member["memberId"] == host_id));
}

#[tokio::test]
async fn kick_delivers_bye_and_closes_the_target() {
    let server = TestServer::start(Config::default()).await;
    let created = create_party(&server).await;
    let code = created["code"].as_str().unwrap().to_string();
    let token = created["token"].as_str().unwrap().to_string();
    let guest = join_party(&server, &code, "guest", "Guest").await;
    let guest_id = guest["you"]["memberId"].as_str().unwrap().to_string();
    let guest_token = guest["token"].as_str().unwrap().to_string();

    let mut host = connect(&server, &code, &token).await;
    let _ = next_of_type(&mut host, "welcome").await;
    let _ = next_of_type(&mut host, "members").await;
    let mut guest_ws = connect(&server, &code, &guest_token).await;
    let _ = next_of_type(&mut guest_ws, "welcome").await;

    send_json(
        &mut host,
        json!({"type": "control", "action": "kick", "memberId": guest_id}),
    )
    .await;

    let bye = next_of_type(&mut guest_ws, "bye").await;
    assert_eq!(bye["reason"], "kicked");
    let closed = tokio::time::timeout(Duration::from_secs(3), guest_ws.next()).await;
    match closed {
        Ok(None) => {}
        Ok(Some(Err(_))) => {}
        Ok(Some(Ok(message))) => panic!("expected close, got {message:?}"),
        Err(_) => panic!("kicked socket did not close"),
    }

    let members = next_members_until(&mut host, |frame| {
        frame["members"]
            .as_array()
            .is_some_and(|members| members.len() == 1)
    })
    .await;
    assert_eq!(members["members"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn host_only_control_rejects_listeners() {
    let server = TestServer::start(Config::default()).await;
    let created = create_party(&server).await;
    let code = created["code"].as_str().unwrap().to_string();
    let token = created["token"].as_str().unwrap().to_string();
    let guest = join_party(&server, &code, "guest", "Guest").await;
    let guest_token = guest["token"].as_str().unwrap().to_string();

    let mut host = connect(&server, &code, &token).await;
    let _ = next_of_type(&mut host, "welcome").await;
    let mut guest_ws = connect(&server, &code, &guest_token).await;
    let _ = next_of_type(&mut guest_ws, "welcome").await;

    send_json(
        &mut host,
        json!({"type": "control", "action": "setHostOnlyControl", "enabled": true}),
    )
    .await;
    let members = next_members_until(&mut host, |frame| frame["hostOnlyControl"] == true).await;
    assert_eq!(members["hostOnlyControl"], true);

    send_json(&mut guest_ws, json!({"type": "control", "action": "play"})).await;
    let error = next_of_type(&mut guest_ws, "error").await;
    assert_eq!(error["error"], "host_only");

    send_json(&mut host, json!({"type": "control", "action": "play"})).await;
    let state = next_of_type(&mut host, "state").await;
    assert_eq!(state["playback"]["isPlaying"], true);
}

#[tokio::test]
async fn create_rate_limit_is_per_ip() {
    let server = TestServer::start(Config::default()).await;
    let client = reqwest::Client::new();
    for _ in 0..2 {
        let response = client
            .post(server.url("/api/parties"))
            .json(&json!({
                "userId": "u", "deviceId": "d", "displayName": "Host"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 201);
    }
    let limited = client
        .post(server.url("/api/parties"))
        .json(&json!({"userId": "u", "deviceId": "d", "displayName": "Host"}))
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), 429);
    let body: Value = limited.json().await.unwrap();
    assert_eq!(body["error"], "create_rate_limited");
}
