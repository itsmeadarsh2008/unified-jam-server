//! End-to-end tests for the unified server: Mochy (`/l2g`) and Metrolist
//! (`/ws`) clients in the same rooms as BitChord clients.

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::ClientRequestBuilder;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use unified_jam_server::app::{self, AppState};
use unified_jam_server::config::Config;
use unified_jam_server::pb;

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct TestServer {
    addr: SocketAddr,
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
        Self { addr, handle }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn ws_url(&self, path: &str) -> String {
        format!("ws://{}{}", self.addr, path)
    }
}

async fn connect(server: &TestServer, path: &str) -> Ws {
    let (ws, _) = connect_async(server.ws_url(path))
        .await
        .expect("websocket connect");
    ws
}

async fn connect_bitchord(server: &TestServer, code: &str, token: &str) -> Ws {
    let request = ClientRequestBuilder::new(
        server
            .ws_url(&format!("/ws/parties/{code}"))
            .parse()
            .unwrap(),
    )
    .with_header("Authorization", format!("Bearer {token}"));
    let (ws, _) = connect_async(request).await.expect("websocket connect");
    ws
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
        if frame["t"] == kind || frame["type"] == kind {
            return frame;
        }
    }
}

async fn next_members_until(ws: &mut Ws, predicate: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..20 {
        let frame = next_of_type(ws, "members").await;
        if predicate(&frame) {
            return frame;
        }
    }
    panic!("no matching members frame");
}

async fn send_json(ws: &mut Ws, value: Value) {
    ws.send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// Mochy
// ---------------------------------------------------------------------------

async fn mochy_create(
    server: &TestServer,
    body: Value,
    password: Option<&str>,
) -> (String, String, String) {
    let mut request = reqwest::Client::new()
        .post(server.url("/l2g/rooms"))
        .json(&body);
    if let Some(password) = password {
        request = request.header("X-Room-Password", password);
    }
    let response = request.send().await.unwrap();
    assert!(response.status().is_success(), "mochy create failed");
    let value: Value = response.json().await.unwrap();
    (
        value["code"].as_str().unwrap().to_string(),
        value["socket"].as_str().unwrap().to_string(),
        value["hostKey"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn mochy_http_and_socket_flow() {
    let server = TestServer::start(Config::default()).await;

    let health: Value = reqwest::get(server.url("/l2g/health"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["protocol"], 1);
    assert_eq!(health["mode"], "rooms");
    assert_eq!(health["maxRoomSize"], 6);
    assert_eq!(health["officialOnly"], false);

    let (code, socket, host_key) =
        mochy_create(&server, json!({"size": 4, "roomBased": true}), None).await;
    assert_eq!(code.len(), 6);
    assert!(socket.ends_with(&format!("/l2g/rooms/{code}/ws")));
    assert_eq!(host_key.len(), 32);

    let info: Value = reqwest::get(server.url(&format!("/l2g/rooms/{code}")))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["size"], 4);
    assert_eq!(info["roomBased"], true);

    // The eight-character Metrolist spelling names the same room.
    let alias: Value = reqwest::get(server.url(&format!("/l2g/rooms/{code}00")))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alias["size"], 4);

    let mut host = connect(&server, &socket[server.ws_url("").len()..]).await;
    send_json(
        &mut host,
        json!({"t": "hello", "v": 1, "hostKey": host_key, "name": "Roo"}),
    )
    .await;
    let welcome = next_of_type(&mut host, "welcome").await;
    assert_eq!(welcome["v"], 1);
    assert_eq!(welcome["you"]["host"], true);
    assert_eq!(welcome["room"]["code"], code);
    assert_eq!(welcome["room"]["size"], 4);
    assert_eq!(welcome["room"]["seats"], json!([null, null, null, null]));
    let host_id = welcome["you"]["memberId"].as_str().unwrap().to_string();

    let mut guest = connect(&server, &socket[server.ws_url("").len()..]).await;
    send_json(&mut guest, json!({"t": "hello", "v": 1, "name": "Ann"})).await;
    let welcome = next_of_type(&mut guest, "welcome").await;
    assert_eq!(welcome["you"]["host"], false);
    let guest_id = welcome["you"]["memberId"].as_str().unwrap().to_string();

    let members = next_of_type(&mut host, "members").await;
    assert_eq!(members["members"][1]["name"], "Ann");

    send_json(&mut guest, json!({"t": "seat", "index": 0})).await;
    let members = next_of_type(&mut host, "members").await;
    assert_eq!(members["seats"][0], guest_id);

    send_json(
        &mut guest,
        json!({"t": "pos", "x": 0.5, "z": -0.25, "yaw": 90}),
    )
    .await;
    let pos = next_of_type(&mut host, "pos").await;
    assert_eq!(pos["memberId"], guest_id);
    assert_eq!(pos["pos"]["x"], 0.5);
    assert_eq!(pos["pos"]["yaw"], 90.0);

    send_json(
        &mut host,
        json!({"t": "play", "track": {"yt": "dQw4w9WgXcQ", "title": "Lit"}}),
    )
    .await;
    let load = next_of_type(&mut guest, "load").await;
    assert_eq!(load["rev"], 1);
    assert_eq!(load["track"]["title"], "Lit");

    send_json(&mut host, json!({"t": "ready", "rev": 1})).await;
    send_json(&mut guest, json!({"t": "ready", "rev": 1})).await;
    let start = next_of_type(&mut guest, "start").await;
    assert_eq!(start["rev"], 1);
    assert!(start["atServerMs"].as_i64().unwrap() > 0);

    send_json(
        &mut host,
        json!({"t": "state", "rev": 1, "positionMs": 500, "playing": true}),
    )
    .await;
    let state = next_of_type(&mut guest, "state").await;
    assert_eq!(state["state"]["positionMs"], 500);
    assert_eq!(state["state"]["playing"], true);

    send_json(&mut host, json!({"t": "next", "track": {"title": "Next"}})).await;
    let next = next_of_type(&mut guest, "next").await;
    assert_eq!(next["track"]["title"], "Next");

    send_json(&mut host, json!({"t": "end"})).await;
    let bye = next_of_type(&mut guest, "bye").await;
    assert_eq!(bye["reason"], "ended");
    let _ = host_id;
}

#[tokio::test]
async fn mochy_password_is_enforced() {
    let server = TestServer::start(Config::default()).await;
    let (code, _socket, _host_key) =
        mochy_create(&server, json!({"size": 2}), Some("sesame")).await;

    let response = reqwest::get(server.url(&format!("/l2g/rooms/{code}")))
        .await
        .unwrap();
    assert_eq!(response.status(), 403);

    let response = reqwest::Client::new()
        .get(server.url(&format!("/l2g/rooms/{code}")))
        .header("X-Room-Password", "sesame")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
}

// ---------------------------------------------------------------------------
// Metrolist
// ---------------------------------------------------------------------------

fn envelope(kind: &str, payload: &[u8], request_id: u64) -> Vec<u8> {
    pb::encode_envelope(kind, payload, false, request_id).unwrap()
}

async fn send_envelope(ws: &mut Ws, kind: &str, payload: &[u8], request_id: u64) {
    ws.send(Message::Binary(envelope(kind, payload, request_id).into()))
        .await
        .unwrap();
}

async fn wait_close(ws: &mut Ws) -> Option<u16> {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("timed out waiting for a close")
            .expect("socket ended");
        match message {
            Ok(Message::Close(frame)) => return frame.map(|f| f.code.into()),
            Ok(Message::Ping(_))
            | Ok(Message::Pong(_))
            | Ok(Message::Text(_))
            | Ok(Message::Binary(_)) => continue,
            _ => return None,
        }
    }
}

async fn next_envelope(ws: &mut Ws) -> pb::Envelope {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("timed out waiting for a frame")
            .expect("socket ended")
            .expect("websocket error");
        match message {
            Message::Binary(data) => return pb::decode_envelope(&data).unwrap(),
            Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("unexpected websocket message: {other:?}"),
        }
    }
}

async fn next_envelope_of(ws: &mut Ws, kind: &str) -> pb::Envelope {
    loop {
        let envelope = next_envelope(ws).await;
        if envelope.kind == kind {
            return envelope;
        }
    }
}

fn capabilities() -> Vec<u8> {
    let mut writer = pb::Writer::new();
    writer.boolean(1, true);
    writer.boolean(2, true);
    writer.string(3, "test/1");
    writer.string(4, "request_id");
    writer.string(4, "suggestion_ack");
    writer.finish()
}

fn join_room_payload(code: &str, username: &str) -> Vec<u8> {
    let mut writer = pb::Writer::new();
    writer.string(1, code);
    writer.string(2, username);
    writer.finish()
}

fn create_room_payload(username: &str) -> Vec<u8> {
    let mut writer = pb::Writer::new();
    writer.string(1, username);
    writer.finish()
}

fn approve_join_payload(user_id: &str) -> Vec<u8> {
    let mut writer = pb::Writer::new();
    writer.string(1, user_id);
    writer.finish()
}

fn track_payload(id: &str, title: &str) -> Vec<u8> {
    let mut writer = pb::Writer::new();
    writer.string(1, id);
    writer.string(2, title);
    writer.string(3, "Artist");
    writer.int(5, 180_000);
    writer.finish()
}

fn playback_payload(action: &str, track: Option<(&str, &str)>, position: Option<i64>) -> Vec<u8> {
    let mut writer = pb::Writer::new();
    writer.string(1, action);
    if let Some(position) = position {
        writer.int(3, position);
    }
    if let Some((id, title)) = track {
        writer.message(4, &track_payload(id, title));
    }
    writer.finish()
}

fn buffer_ready_payload(track_id: &str, revision: i64) -> Vec<u8> {
    let mut writer = pb::Writer::new();
    writer.string(1, track_id);
    writer.int(2, revision);
    writer.finish()
}

#[tokio::test]
async fn metrolist_room_flow() {
    let server = TestServer::start(Config::default()).await;
    let mut host = connect(&server, "/ws").await;

    send_envelope(&mut host, "client_capabilities", &capabilities(), 0).await;
    let caps = next_envelope_of(&mut host, "server_capabilities").await;
    let fields = pb::Fields::parse(&caps.payload).unwrap();
    assert!(fields.boolean(1).unwrap());
    assert!(fields.boolean(2).unwrap());
    assert!(fields.boolean(5).unwrap(), "can host");

    send_envelope(&mut host, "create_room", &create_room_payload("Roo"), 7).await;
    let created = next_envelope_of(&mut host, "room_created").await;
    assert_eq!(created.request_id, 7);
    let fields = pb::Fields::parse(&created.payload).unwrap();
    let code = fields.string(1).unwrap();
    let host_id = fields.string(2).unwrap();
    let host_token = fields.string(3).unwrap();
    assert_eq!(code.len(), 8);
    assert!(code.ends_with("00"));
    assert_eq!(host_token.len(), 64);

    send_envelope(&mut host, "request_sync", &[], 0).await;
    let sync = next_envelope_of(&mut host, "sync_state").await;
    let fields = pb::Fields::parse(&sync.payload)
        .unwrap_or_else(|_| panic!("bad sync payload: {:?}", sync.payload));
    // SyncStatePayload has its own layout (field 6 is volume, not position).
    assert!(fields.nested(1).unwrap().is_none());
    assert!(!fields.boolean(2).unwrap());
    assert!(fields.float(6).unwrap() > 0.0);
    assert_eq!(fields.int(7).unwrap(), 0);

    // A second client asks to join; the Metrolist host approves.
    let mut guest = connect(&server, "/ws").await;
    send_envelope(&mut guest, "client_capabilities", &capabilities(), 0).await;
    let _ = next_envelope_of(&mut guest, "server_capabilities").await;
    send_envelope(&mut guest, "join_room", &join_room_payload(&code, "Ann"), 0).await;

    let request = next_envelope_of(&mut host, "join_request").await;
    let fields = pb::Fields::parse(&request.payload).unwrap();
    let guest_id = fields.string(1).unwrap();
    assert_eq!(fields.string(2).unwrap(), "Ann");

    send_envelope(
        &mut host,
        "approve_join",
        &approve_join_payload(&guest_id),
        0,
    )
    .await;
    let approved = next_envelope_of(&mut guest, "join_approved").await;
    let fields = pb::Fields::parse(&approved.payload).unwrap();
    assert_eq!(fields.string(1).unwrap(), code);
    assert_eq!(fields.string(2).unwrap(), guest_id);
    assert!(!fields.string(3).unwrap().is_empty());
    let state = pb::RoomState::decode(&fields.nested(4).unwrap().unwrap()).unwrap();
    assert_eq!(state.room_code, code);
    assert_eq!(state.users.len(), 2);

    let _joined = next_envelope_of(&mut host, "user_joined").await;

    // The host changes the track; everyone gets the canonical action.
    send_envelope(
        &mut host,
        "playback_action",
        &playback_payload("change_track", Some(("track-1", "Song")), None),
        0,
    )
    .await;
    let sync = next_envelope_of(&mut guest, "sync_playback").await;
    let fields = pb::Fields::parse(&sync.payload).unwrap();
    let action = pb::PlaybackAction::decode(&fields).unwrap();
    assert_eq!(action.action, "change_track");
    assert_eq!(action.track_info.as_ref().unwrap().id, "track-1");

    send_envelope(
        &mut guest,
        "buffer_ready",
        &buffer_ready_payload("track-1", action.revision),
        0,
    )
    .await;
    let complete = next_envelope_of(&mut guest, "buffer_complete").await;
    let fields = pb::Fields::parse(&complete.payload).unwrap();
    assert_eq!(fields.string(1).unwrap(), "track-1");

    send_envelope(
        &mut host,
        "playback_action",
        &playback_payload("play", None, Some(1000)),
        0,
    )
    .await;
    let _ = next_envelope_of(&mut guest, "sync_playback").await;

    // Playback control is unified: the guest may pause the jam too.
    send_envelope(
        &mut guest,
        "playback_action",
        &playback_payload("pause", None, Some(500)),
        0,
    )
    .await;
    let sync = next_envelope_of(&mut guest, "sync_playback").await;
    let fields = pb::Fields::parse(&sync.payload).unwrap();
    let action = pb::PlaybackAction::decode(&fields).unwrap();
    assert_eq!(action.action, "pause");

    // Ping gets a pong with the clock fields.
    let mut writer = pb::Writer::new();
    writer.int(1, 1234);
    writer.int(2, 9);
    send_envelope(&mut host, "ping", &writer.finish(), 0).await;
    let pong = next_envelope_of(&mut host, "pong").await;
    let fields = pb::Fields::parse(&pong.payload).unwrap();
    assert_eq!(fields.int(1).unwrap(), 1234);
    assert_eq!(fields.int(4).unwrap(), 9);
    assert!(fields.int(2).unwrap() > 0);
    assert!(fields.int(3).unwrap() > 0);

    // Reconnecting with the session token restores the same identity.
    drop(guest);
    let mut again = connect(&server, "/ws").await;
    send_envelope(&mut again, "client_capabilities", &capabilities(), 0).await;
    let _ = next_envelope_of(&mut again, "server_capabilities").await;
    let mut writer = pb::Writer::new();
    writer.string(1, &{
        let fields = pb::Fields::parse(&approved.payload).unwrap();
        fields.string(3).unwrap()
    });
    send_envelope(&mut again, "reconnect", &writer.finish(), 0).await;
    let reconnected = next_envelope_of(&mut again, "reconnected").await;
    let fields = pb::Fields::parse(&reconnected.payload).unwrap();
    assert_eq!(fields.string(1).unwrap(), code);
    assert_eq!(fields.string(2).unwrap(), guest_id);
    assert!(!fields.boolean(4).unwrap());

    send_envelope(&mut again, "leave_room", &[], 0).await;
    assert_eq!(wait_close(&mut again).await, Some(1000));

    let _ = host_id;
}

// ---------------------------------------------------------------------------
// Cross-protocol
// ---------------------------------------------------------------------------

async fn create_bitchord_party(server: &TestServer) -> Value {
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
    assert_eq!(response.status(), 201);
    response.json().await.unwrap()
}

#[tokio::test]
async fn three_protocols_share_one_room() {
    let server = TestServer::start(Config::default()).await;
    let party = create_bitchord_party(&server).await;
    let code = party["code"].as_str().unwrap().to_string();
    let token = party["token"].as_str().unwrap().to_string();

    let mut bit = connect_bitchord(&server, &code, &token).await;
    let _welcome = next_of_type(&mut bit, "welcome").await;

    // Metrolist joins a BitChord-hosted room: auto-approved, and its code
    // alias (6 + "00") resolves back to the same room.
    let mut metro = connect(&server, "/ws").await;
    send_envelope(&mut metro, "client_capabilities", &capabilities(), 0).await;
    let _ = next_envelope_of(&mut metro, "server_capabilities").await;
    send_envelope(
        &mut metro,
        "join_room",
        &join_room_payload(&format!("{code}00"), "Ann"),
        0,
    )
    .await;
    let approved = next_envelope_of(&mut metro, "join_approved").await;
    let fields = pb::Fields::parse(&approved.payload).unwrap();
    let metro_id = fields.string(2).unwrap();
    let state = pb::RoomState::decode(&fields.nested(4).unwrap().unwrap()).unwrap();
    assert_eq!(state.room_code, format!("{code}00"));
    assert!(state.users.iter().any(|u| u.username == "Host"));

    let _members = next_members_until(&mut bit, |frame| {
        frame["members"]
            .as_array()
            .is_some_and(|items| items.iter().any(|m| m["memberId"] == metro_id))
    })
    .await;

    // Mochy joins the same room.
    let mut mochy = connect(&server, &format!("/l2g/rooms/{code}/ws")).await;
    send_json(&mut mochy, json!({"t": "hello", "v": 1, "name": "Moe"})).await;
    let welcome = next_of_type(&mut mochy, "welcome").await;
    assert_eq!(welcome["room"]["code"], code);
    let mochy_id = welcome["you"]["memberId"].as_str().unwrap().to_string();
    let mochy_sees: Vec<&str> = welcome["room"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["name"].as_str())
        .collect();
    assert!(mochy_sees.contains(&"Host"));
    assert!(mochy_sees.contains(&"Ann"));

    let members = next_members_until(&mut bit, |frame| {
        frame["members"]
            .as_array()
            .is_some_and(|items| items.len() >= 3)
    })
    .await;
    let names: Vec<&str> = members["members"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["displayName"].as_str())
        .collect();
    assert!(names.contains(&"Host"));
    assert!(names.contains(&"Ann"));
    assert!(names.contains(&"Moe"));

    // A BitChord host controls playback and Metrolist follows.
    send_json(
        &mut bit,
        json!({
            "type": "control",
            "action": "setTrack",
            "track": {"videoId": "dQw4w9WgXcQ", "title": "Shared Song", "artist": "Someone"},
            "positionMs": 0,
            "isPlaying": true,
        }),
    )
    .await;
    let mut seen_track = None;
    for _ in 0..10 {
        let sync = next_envelope_of(&mut metro, "sync_state").await;
        let fields = pb::Fields::parse(&sync.payload).unwrap();
        if let Some(current) = fields.nested(1).unwrap() {
            seen_track = Some(pb::TrackInfo::decode(&current).unwrap().id);
            break;
        }
    }
    assert_eq!(seen_track.as_deref(), Some("dQw4w9WgXcQ"));

    // Mochy is told about the new track too.
    let load = next_of_type(&mut mochy, "load").await;
    assert_eq!(load["track"]["yt"], "dQw4w9WgXcQ");

    // A Mochy guest may play in a BitChord-hosted room (BitChord's policy).
    send_json(
        &mut mochy,
        json!({"t": "play", "track": {"yt": "MochySong01", "title": "Moe Song"}}),
    )
    .await;
    loop {
        let frame = next_of_type(&mut bit, "state").await;
        if frame["playback"]["track"]["videoId"] == "MochySong01" {
            break;
        }
    }

    // The BitChord host kicks the Mochy listener; Mochy gets its own bye.
    send_json(
        &mut bit,
        json!({"type": "control", "action": "kick", "memberId": mochy_id}),
    )
    .await;
    let bye = next_of_type(&mut mochy, "bye").await;
    assert_eq!(bye["reason"], "kicked");
}

#[tokio::test]
async fn mochy_host_only_policy_and_foreign_sync() {
    let server = TestServer::start(Config::default()).await;
    let (code, socket, host_key) =
        mochy_create(&server, json!({"size": 4, "roomBased": false}), None).await;

    let mut mochy = connect(&server, &socket[server.ws_url("").len()..]).await;
    send_json(
        &mut mochy,
        json!({"t": "hello", "v": 1, "hostKey": host_key, "name": "Roo"}),
    )
    .await;
    let welcome = next_of_type(&mut mochy, "welcome").await;
    assert_eq!(welcome["you"]["host"], true);

    // A BitChord listener joins the Mochy-hosted room.
    let response = reqwest::Client::new()
        .post(server.url(&format!("/api/parties/{code}/join")))
        .json(&json!({
            "userId": "u-bit",
            "deviceId": "d-bit",
            "displayName": "Bit",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let joined: Value = response.json().await.unwrap();
    let token = joined["token"].as_str().unwrap().to_string();
    let mut bit = connect_bitchord(&server, &code, &token).await;
    let _ = next_of_type(&mut bit, "welcome").await;

    // Metrolist joins: auto-approved because the host is Mochy.
    let mut metro = connect(&server, "/ws").await;
    send_envelope(&mut metro, "client_capabilities", &capabilities(), 0).await;
    let _ = next_envelope_of(&mut metro, "server_capabilities").await;
    send_envelope(
        &mut metro,
        "join_room",
        &join_room_payload(&code, "Metro"),
        0,
    )
    .await;
    let approved = next_envelope_of(&mut metro, "join_approved").await;
    assert!(!approved.payload.is_empty());

    // Mochy is told about the BitChord member.
    let mut seen_bit = false;
    for _ in 0..10 {
        let members = next_of_type(&mut mochy, "members").await;
        if members["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "Bit")
        {
            seen_bit = true;
            break;
        }
    }
    assert!(seen_bit, "BitChord member missing from Mochy's list");

    // Foreign guests may control playback in a Mochy-hosted room.
    send_json(
        &mut bit,
        json!({
            "type": "control",
            "action": "setTrack",
            "track": {"videoId": "BitTrack001", "title": "Bit Song", "artist": "Bit"},
            "positionMs": 0,
            "isPlaying": true,
        }),
    )
    .await;
    let load = next_of_type(&mut mochy, "load").await;
    assert_eq!(load["track"]["title"], "Bit Song");

    // The Mochy host changes the track; both other clients follow.
    send_json(
        &mut mochy,
        json!({"t": "play", "track": {"yt": "MochySong01", "title": "Host Song"}}),
    )
    .await;
    loop {
        let frame = next_of_type(&mut bit, "state").await;
        if frame["playback"]["track"]["videoId"] == "MochySong01" {
            break;
        }
    }
    let mut seen = None;
    for _ in 0..10 {
        let sync = next_envelope_of(&mut metro, "sync_state").await;
        let fields = pb::Fields::parse(&sync.payload).unwrap();
        if let Some(current) = fields.nested(1).unwrap() {
            let id = pb::TrackInfo::decode(&current).unwrap().id;
            if id == "MochySong01" {
                seen = Some(id);
                break;
            }
        }
    }
    assert_eq!(seen.as_deref(), Some("MochySong01"));
}

#[tokio::test]
async fn mochy_guest_can_control_the_jam() {
    let server = TestServer::start(Config::default()).await;
    let (code, socket, host_key) = mochy_create(&server, json!({"size": 3}), None).await;
    let _ = code;
    let path = socket[server.ws_url("").len()..].to_string();

    let mut host = connect(&server, &path).await;
    send_json(
        &mut host,
        json!({"t": "hello", "v": 1, "hostKey": host_key, "name": "Roo"}),
    )
    .await;
    let _ = next_of_type(&mut host, "welcome").await;

    let mut guest = connect(&server, &path).await;
    send_json(&mut guest, json!({"t": "hello", "v": 1, "name": "Ann"})).await;
    let _ = next_of_type(&mut guest, "welcome").await;

    // The guest picks the track...
    send_json(
        &mut guest,
        json!({"t": "play", "track": {"yt": "GuestSong01", "title": "Guest Song"}}),
    )
    .await;
    let load = next_of_type(&mut host, "load").await;
    assert_eq!(load["track"]["title"], "Guest Song");

    // ...everyone is ready, so the barrier opens...
    send_json(&mut guest, json!({"t": "ready", "rev": 1})).await;
    send_json(&mut host, json!({"t": "ready", "rev": 1})).await;
    let _ = next_of_type(&mut guest, "start").await;

    // ...and the guest can pause the jam.
    send_json(
        &mut guest,
        json!({"t": "state", "rev": 1, "positionMs": 1000, "playing": false}),
    )
    .await;
    let state = next_of_type(&mut host, "state").await;
    assert_eq!(state["state"]["playing"], false);
    assert_eq!(state["state"]["positionMs"], 1000);
}

#[tokio::test]
async fn mochy_avatar_reaches_bitchord() {
    let server = TestServer::start(Config::default()).await;
    let party = create_bitchord_party(&server).await;
    let code = party["code"].as_str().unwrap().to_string();
    let token = party["token"].as_str().unwrap().to_string();

    let mut bit = connect_bitchord(&server, &code, &token).await;
    let _ = next_of_type(&mut bit, "welcome").await;

    // BitChord accepts http(s) avatars up to 1000 chars; Mochy must not drop
    // the ones BitChord would show.
    let avatar = "http://cdn.example.com/moe.png";
    let mut mochy = connect(&server, &format!("/l2g/rooms/{code}/ws")).await;
    send_json(
        &mut mochy,
        json!({"t": "hello", "v": 1, "name": "Moe", "avatar": avatar}),
    )
    .await;
    let _ = next_of_type(&mut mochy, "welcome").await;

    let members = next_members_until(&mut bit, |frame| {
        frame["members"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|m| m["displayName"] == "Moe" && m["avatarUrl"] == avatar)
        })
    })
    .await;
    let moe = members["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["displayName"] == "Moe")
        .unwrap();
    assert_eq!(moe["avatarUrl"], avatar);
}
