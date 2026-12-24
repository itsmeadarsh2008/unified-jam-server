# Unified JAM Server

**Unified JAM Server** is the party server behind **Listen together** for
BitChord, Mochy Music and Metrolist: create a six-digit code, share it, and
devices on any of the three clients listen to the same thing at the same time.

Opening the server root in a browser shows a Unified JAM Server homepage with
the client connection settings and live room/listener counts. Non-browser
clients receive JSON status at `/`.

Rust + a WebSocket per device, no database, deployed as a single process.
Extracted from [BitChord](https://github.com/kushagrasinghx/BitChord)'s
`backend/` so it can be built and deployed independently.

```bash
cargo run --release
cargo test --all-targets
cargo clippy --all-targets --locked -- -D warnings
```

---

## One room, three clients

The server speaks three client protocols over the same in-memory room:

| Client | Protocol | Where |
|---|---|---|
| BitChord | JSON + REST | `/api/parties…` and `/ws/parties/{code}` |
| Mochy Music | JSON + REST | `/l2g/health`, `/l2g/rooms`, `/l2g/rooms/{code}/ws` |
| Metrolist | protobuf | `/ws` |

A room has one canonical six-digit code. BitChord and Mochy show that code
directly. Metrolist's app requires an eight-character room code, so the server
presents the same room to it as the six digits plus a fixed `00` suffix. Both
spellings resolve to the same room:

- BitChord/Mochy room `123456`: enter `12345600` in Metrolist's room-code field.
- Metrolist room `12345600`: paste it into BitChord or Mochy (their
  six-character fields keep `123456`), or share the first six digits `123456`.

The suffix is needed because the stock Metrolist client validates its join
field as exactly eight characters before sending anything to the server; its
`wss://` requirement is likewise client-side.

Point every client at the same origin:

- **BitChord** - the Listen Together server address, e.g.
  `https://jam.example.com` (or the `LISTEN_TOGETHER_SERVER` build default).
- **Mochy Music** - add `https://jam.example.com` as a server; the client
  appends `/l2g` itself.
- **Metrolist** - the Listen Together server URL must be `wss://`, including
  the `/ws` path: `wss://jam.example.com/ws`.

Membership, playback, the queue and the host are shared: a Mochy listener
appears in BitChord's member list, a BitChord track change reaches Metrolist,
and so on. Protocol-specific extras stay with their clients - Mochy seats,
stage positions, suggestions and room passwords; Metrolist volume, join
approval and playback revisions; BitChord AutoPlay and its queue rules.

Playback control is unified: any room member may control it from any client,
unless the host turns on `hostOnlyControl`. Moderation (kick, transfer, room
size, ending the room) stays host-only. The clients' own UIs still differ -
Metrolist hides guest controls and the Mochy app only shows host playback
buttons - but the server no longer refuses the commands. Metrolist join
requests need host approval only when a Metrolist client hosts the room;
joining a BitChord- or Mochy-hosted room is approved automatically.

### Mochy rooms

Mochy creates a room over HTTP and then joins it over the socket:

```bash
curl -X POST https://jam.example.com/l2g/rooms \
  -H 'Content-Type: application/json' \
  -d '{"size": 4, "roomBased": true}'
# {"code":"123456","socket":"wss://jam.example.com/l2g/rooms/123456/ws","hostKey":"…"}
```

Add `-H 'X-Room-Password: sesame'` (or `"password": "sesame"` in the body) to
protect the room; joining then needs the same password.

`GET /l2g/rooms/{code}` returns `size`, `roomBased` and the socket URL, and
requires `X-Room-Password` when the room has one. Official Mochy rooms (the
Discord-style sign-in on Mochy's own server) are not provided here; the
`official` flag is always false.

---

## Deploying

The server is one stateless process; any host that can run a container works.
Keep it to **one instance** — parties live in memory, so a second instance is a
second, disjoint set of parties.

### Docker

```bash
docker build -t unified-jam-server .
docker run --rm -p 8000:8000 \
  -e JAM_PUBLIC_ORIGIN=https://jam.example.com \
  unified-jam-server
curl http://localhost:8000/healthz
```

Put TLS in front of it (Caddy, nginx, or the platform's load balancer). If that
proxy terminates TLS and sets `X-Forwarded-For`, also set
`JAM_TRUST_PROXY=true`. Every setting is optional and listed under
[Environment](#environment).

### Render

`render.yaml` describes a one-instance Docker service. Create a new
**Blueprint** from this repository, or a **Web Service** with runtime
**Docker**, and set `JAM_PUBLIC_ORIGIN`. See
[Deploying to Render](#deploying-to-render) for the instance and cold-start
caveats.

### Oracle Cloud VM

```bash
sudo DOMAIN=jam.example.com bash deploy/setup.sh
```

That installs Rust and Caddy, builds the release binary, and runs it under
systemd. See
[Deploying to Oracle Cloud](#deploying-to-oracle-cloud-always-free) for the VM,
firewall, and DNS steps.

---

## Why Rust, and where the latency goes

The protocol is small; the latency budget is dominated by how the server handles
a frame after it arrives, not by JSON size. The server is built around four
rules:

1. **The party lock never covers a socket write.** Party state is guarded by a
   short-lived `parking_lot::Mutex`. A mutation takes the lock, updates state,
   serializes the resulting frames into `Bytes`, and releases the lock. Writing
   to one slow phone therefore cannot stall a control that is being fanned out
   to everyone else.
2. **Every broadcast is serialized once.** A `state`, `queue`, `members` or
   `activity` frame is encoded one time and shared by reference count with every
   socket in the room. The cost per extra listener is a `Bytes` clone and a
   write, not another round of JSON encoding.
3. **One task owns each socket.** The read half and write half are driven by the
   same `select!`, so no connection needs a write mutex and no task can write
   interleaved frames. Directed frames (welcome, pong, errors, bye) travel on a
   small bounded channel and are polled *first* (`biased;`), so a kick's bye is
   never overtaken by the broadcasts that follow it.
4. **Slow clients are isolated, not buffered forever.** Fan-out uses a bounded
   `broadcast` ring. A client that falls behind gets a fresh
   `state`/`queue`/`members` snapshot instead of silently missing a control; a
   write that blocks for five seconds drops that socket rather than pinning a
   task or growing memory.

The kernel side matters just as much:

- `TCP_NODELAY` and, on Linux, `TCP_QUICKACK` are applied to every accepted
  connection before the WebSocket handshake (`ListenerExt::tap_io`), removing
  Nagle and delayed-ACK stalls from the first exchange.
- The clock is read once and advanced monotonically (`src/clock.rs`), so an
  NTP step cannot rewrite an anchor under a room full of phones.
- Heartbeat and presence sweeps use `MissedTickBehavior::Skip`: a delayed tick
  never causes a burst of catch-up work.

Measured end to end, the remaining latency is the network path and the client's
own audio pipeline. The server does not add a queueing or re-serialization hop
per listener.

## How devices stay in time

This is the part worth reading before changing anything. Nothing here is
synchronised by broadcasting "play now" — a frame that arrives 40 ms late on one
phone and 300 ms late on another would start them a quarter of a second apart,
and re-sending it more often would not fix that, only re-spread it.

Instead the server holds **a position and the server time that position was true
at**:

```jsonc
{
  "positionMs": 42000,          // where the party was...
  "anchorMs": 1757630001234,    // ...at this instant on the server's clock
  "isPlaying": true
}
```

Each device knows its own offset from that clock, so it can answer "where should
I be *right now*" locally, whenever it likes, without another round trip:

```
serverNow   = deviceNow + clockOffset
playhead    = positionMs + max(0, serverNow - anchorMs)      // while playing
playhead    = positionMs                                      // while paused
```

A delayed frame carries an anchor that is correspondingly further in the past,
so it still lands the device in exactly the right place. That is the whole
trick, and four things protect it:

1. **The clock offset is measured, not assumed.** Each device sends
   `{"type":"ping","clientMs":…}`; the server replies with that stamp untouched
   plus its own. Offset is `serverMs - (t0 + t1) / 2`, error is bounded by half
   the round trip, and keeping the sample with the *smallest* round trip is what
   makes this accurate over mobile data. Same idea as NTP. `GET /api/time` gives
   a client a first estimate before it has a socket.
2. **The server clock never jumps.** `src/clock.rs` reads the wall clock once
   and advances it monotonically after that, so an NTP step on the host cannot
   rewrite the anchor under a room full of phones at once.
3. **Resuming is scheduled slightly ahead.** Play and seek anchor
   `JAM_PLAY_LEAD_MS` (default 350 ms) into the future, so every device aims at
   one common instant and has time to buffer, instead of each starting whenever
   its own packet landed. Before that instant, `position_at` holds at the
   position rather than running backwards.
4. **The truth is re-stated on a timer.** Every `JAM_STATE_HEARTBEAT_MS`
   (default 5 s) each party is told again where it is, unprompted. Lost frames,
   a phone coming back from doze, an offset that has wandered — none of those
   announce themselves, so correctness must not depend on anyone asking.

The server's state is the truth. Devices *report* their real playhead
(`{"type":"report"}`), but that is only logged — a party is never averaged
towards a straggler on a bad connection.

## Identity, and what it is worth

Creating or joining requires `userId`, `deviceId` and `displayName`, which the
app takes from the signed-in Google/YouTube profile. That is what puts real
names and avatars in the member list on every device.

**The server cannot verify that claim**, and is written on the assumption it
never will: it holds no Google credential, and an Innertube round trip per join
would be both slow and another way to get rate-limited. What *is* server-held is
the **token** minted on join — unguessable, returned exactly once, and required
on every call afterwards. So a member can lie about who they are; they cannot
act as a member they are not, or join a party whose code they were not given.

If that trade ever stops being acceptable, the place to change it is `Join` in
`src/party.rs`: have the client send a short-lived proof from the account layer
and verify it there. Nothing above that function would need to move.

## Capacity and lifecycle

- **Five devices** (`JAM_MAX_MEMBERS`), counted per device rather than per
  account — the same person on a phone and a tablet is two streams.
- **Rejoining reclaims a slot.** Reinstall, force-stop, a socket the grace
  period outlived: all come back through the same path, so a party of five does
  not fill with ghosts of the same five devices.
- **A dropped socket is not a departure.** The membership survives
  `JAM_DISCONNECT_GRACE_MS` (default 45 s), which is what makes a tunnel or a
  screen-off invisible to everyone else.
- **The host is privileged only if it says so.** By default anyone may control
  the music and the role just decides who inherits it, passing on when the host
  leaves rather than ending the party. A host may also set `hostOnlyControl`,
  after which the server refuses every playback and queue action from anybody
  else — see the control actions below. The setting belongs to the party, so a
  new host inherits it rather than being locked out of a party they now own.
- Parties are swept when nobody has been connected for
  `JAM_EMPTY_PARTY_TTL_MS`, and unconditionally after `JAM_PARTY_MAX_AGE_MS`.

## API

BitChord bodies and frames are camelCase, matching the Kotlin client field for
field. Mochy and Metrolist keep their own wire formats, described below.

### REST

| | |
|---|---|
| `GET /` | A browser request (`Accept: text/html`) gets the Unified JAM Server homepage; API clients get JSON status. |
| `GET /healthz` | Render's health check. |
| `GET /api/time` | `{"serverMs":…}` — a clock sample before the socket exists. |
| `POST /api/parties` | Create a party and join it as host. Body: `userId`, `deviceId`, `displayName`, `avatarUrl?`. → `201` with `code`, `token`, `you`, `party`. Creation is capped per IP and by the service-wide party limit. |
| `POST /api/parties/{code}/join` | Same body. `404` unknown code, `409` full, `422` no identity. The code is normalised first, so lower case, spaces, and `O`/`I`/`L` typed for `0`/`1` all work. |
| `GET /api/parties/{code}` | Full snapshot. Needs `Authorization: Bearer <token>`. |
| `POST /api/parties/{code}/leave` | Give up the slot. Needs the bearer token. |
| `GET /api/parties/{code}/preview` | Public, token-free summary for the invite page: host name, member count, capacity, members without tokens. |
| `GET /invite/{code}` | Unified JAM Server invite page (six-digit code, or the eight-digit Metrolist alias ending in `00`). Includes the BitChord deep link and room codes for every client. |

### WebSocket — `/ws/parties/{code}`

Pass the party token in `Authorization: Bearer <token>` during the WebSocket
handshake. Tokens are intentionally not accepted in the URL, which prevents
them from being recorded in common HTTP access logs.

A browser cannot set that header on a WebSocket, so the web player offers the
token as a subprotocol instead: `Sec-WebSocket-Protocol: bitchord.v1,
bitchord.token.<token>`. The server answers `bitchord.v1` and never echoes the
token. The browser's `Origin` must be in `JAM_ALLOWED_ORIGINS`.

Client → server:

```jsonc
{"type": "ping",    "clientMs": 1757630000000}
{"type": "sync"}                                   // re-send me the state
{"type": "syncQueue"}                              // my queue copy is stale
{"type": "report",  "positionMs": 42210, "isPlaying": true}
{"type": "control", "action": "play",        "positionMs": 42000}
{"type": "control", "action": "pause",       "positionMs": 42000}   // positionMs optional
{"type": "control", "action": "seek",        "positionMs": 90000}   // required
{"type": "control", "action": "setTrack",    "track": {…}, "positionMs": 0, "isPlaying": true}
{"type": "control", "action": "setQueue",    "queue": [{…}], "queueIndex": 0}
{"type": "control", "action": "queueAdd",    "tracks": [{…}], "playNext": false}
{"type": "control", "action": "queueRemove", "videoId": "…"}
{"type": "control", "action": "queueClear"}
{"type": "control", "action": "queueMove",   "fromIndex": 2, "toIndex": 5, "videoId": "…"}
{"type": "control", "action": "next"}
{"type": "control", "action": "previous"}
{"type": "control", "action": "setAutoplay",  "enabled": true}
{"type": "control", "action": "setHostOnlyControl", "enabled": true}   // host only
```

`setMaxMembers`, `kick` and `setHostOnlyControl` are host-only and answer
`403 host_only` to anybody else. While `hostOnlyControl` is on, so is every
action above them in that list — `play`, `pause`, `seek`, `setTrack`,
`setQueue`, `queueAdd`, `queueRemove`, `queueClear`, `queueMove`, `next`,
`previous` and `setAutoplay` — which is what makes the restriction real rather
than a matter of the app hiding its own buttons.

The flag travels on the `members` frame, alongside `maxMembers`, and in the
snapshot; it is deliberately not on the state frame, which rides the heartbeat.
Absent from either — an older server — it reads as `false`, which is the
behaviour the feature shipped with.

A `bye` frame carries a `reason`: `left` when a member gives up their own slot,
`kicked` when the host removes them. The server holds no grudge — a removed
device may rejoin immediately as far as it is concerned — but the reason lets a
client shut its own door, which is what the Android app does for 24 hours.

A `track` is `{videoId, title, artist, thumbnailUrl, durationMs, fromAutoplay}` — enough to
identify and to *show* a song, and nothing more. Stream URLs, sources, quality
and download state stay each device's own business, so two people in a party can
be on different sources at different bitrates and still be in the same place.

Playback state also carries `startedBy` and `startedByName`, identifying the
member who selected the current track. They change only with the track;
`updatedBy` continues to identify the most recent play, pause, seek, or track
control. Keeping the name in the state preserves the attribution if that member
leaves before the song ends.

Server → client:

```jsonc
{"type": "welcome", "you": {…}, "party": {…}, "serverMs": …}
{"type": "pong",    "clientMs": …, "serverMs": …}
{"type": "state",   "playback": {…}, "serverMs": …}
{"type": "queue",   "queue": {"seq": 3, "index": 1, "items": [{…}]}, "serverMs": …}
{"type": "members", "members": [{…}], "maxMembers": 5, "hostOnlyControl": false, "serverMs": …}
{"type": "activity", "action": "queueAdd", "by": "…", "detail": "…", "atMs": …}
{"type": "error",   "error": "rate_limited", "message": "…"}
{"type": "bye",     "reason": "left"}
```

Every mutation bumps `playback.seq`. **Clients must ignore any state whose `seq`
is not greater than the last one they applied** — that is what makes two people
hitting pause at the same moment settle instead of oscillate. A control is
broadcast to the sender too, so the controlling device re-anchors off the same
frame as everyone else rather than running on a state it predicted locally.

### WebSocket — `/l2g/rooms/{code}/ws` (Mochy)

JSON text frames. A socket begins with `hello` (`v`, `name`, optional
`password`, `hostKey`, `memberId`, `handle`, `avatar`); `ping` is answered
before joining. The server sends `welcome`, `members`, `host`, `settings`,
`load`, `start`, `state`, `next`, `suggestions`, `pos`, `pong`, `error` and
`bye`. The host drives `play`, `state`, `next`, `settings`, `transfer`, `kick`,
`unsuggest` and `end`; everyone can pick a `seat`, move `pos`, send `ready`,
`suggest` and `leave`. A wrong password is refused with `bad_password` and
close code `4003`.

### WebSocket — `/ws` (Metrolist)

Binary protobuf envelopes (`type`, `payload`, `compressed`, `request_id`).
The first client message is `client_capabilities`; the server answers
`server_capabilities`. After that, `create_room`, `join_room`, `reconnect`,
playback and queue actions, pings, buffer readiness and suggestions share the
room with the other protocols. Server messages include `room_created`,
`join_request`, `join_approved`, `sync_state`, `sync_playback`, `pong`,
`host_changed`, `kicked`, `error` and the suggestion messages. Payloads may be
gzip-compressed once both sides have advertised compression.

### The queue travels separately

**`state` does not contain the queue.** It carries `queueSeq`, `queueIndex` and
`queueLength`, and that is all. The list itself arrives:

- **whole, in a snapshot** — `welcome` and `GET /api/parties/{code}` both carry
  `party.queue`, because a device that has just arrived has no other way to
  learn it;
- **on change** — a queue control broadcasts a `queue` frame *before* the
  `state` frame, so nobody ever holds a state pointing at an index in a list
  they have not been given;
- **on request** — a client whose `queue.seq` disagrees with the `queueSeq` in a
  state frame sends `syncQueue`. That is the self-healing half: a missed queue
  broadcast is noticed on the very next heartbeat rather than lived with.

This split is the single biggest thing keeping the service cheap. The state
frame goes to every device every few seconds forever, and the queue is the one
field in it that is both large and almost never different — a 50-track queue on
the heartbeat was roughly twenty times the bytes of everything else combined,
paid continuously, on other people's mobile data. Adding a field to
`PlaybackWire` that grows with the queue puts all of that straight back; put it
in `QueueWire` instead.

### Shared queue limits and delta moves

To keep memory, bandwidth, and latency strictly bounded:

- **Upcoming limit** (`JAM_MAX_UPCOMING_QUEUE`, default 25): A party holds at
  most 25 upcoming songs (excluding the active track). Additions past 25 are
  clamped or rejected with `queue_full`.
- **Delta actions**: Rather than replacing the whole array on every gesture,
  clients send lightweight deltas (`queueAdd`, `queueRemove`, `queueClear`,
  `queueMove`).
- **Race condition resilience**: `queueMove` carries an optional `videoId`
  alongside indices. If concurrent network lag (e.g. 800 ms mobile latency) or
  a track completion shifts indices, the server resolves `fromIndex` from the
  track's `videoId` under the party lock, preventing misplaced drops.
- **Repeated tracks**: the queue keeps its history, so it can hold the playing
  track twice. `setQueue` keeps the sender's `queueIndex` when it names the
  playing track, and `setTrack` without one takes the copy nearest the current
  index (the next slot first) rather than the first copy from the top.
- **AutoPlay de-duplication**: `queueAdd` drops `fromAutoplay` tracks already
  waiting after the current one (or repeated in the batch). A batch that is
  entirely such tracks succeeds without changing the queue. Hand-queued tracks
  are never filtered.

## Deploying to Oracle Cloud (Always Free)

The reference deployment is one Always Free `VM.Standard.E2.1.Micro`
(1 OCPU, 1 GB) on Ubuntu 24.04, with Caddy in front for HTTPS and WebSockets.
Files are in `deploy/`.

1. **Create the VM**: Compute -> Instances -> Create. Image *Canonical Ubuntu
   24.04*, shape *VM.Standard.E2.1.Micro* (tagged Always Free), public subnet,
   public IPv4 on, paste your SSH public key.
2. **Open 80/443 in the VCN**: Networking -> VCN -> Security -> *Default
   Security List* -> Add Ingress Rule: source `0.0.0.0/0`, TCP, destination
   ports `80,443`.
3. **DNS**: an `A` record for the host name pointing at the VM's public IP.
   It has to resolve before step 4 can get a certificate.
4. **Install** (from a checkout of this repo on the VM):

   ```sh
   sudo DOMAIN=jam.example.com bash deploy/setup.sh
   ```

   It installs Rust, adds swap before compiling (the 1 GB VM needs it), builds
   the binary into `target/release/`, installs it as
   `/opt/bitchord-jam/server`, runs it as the `bitchord-jam` systemd service on
   `:8000`, installs Caddy for the domain, and opens 80/443 in the VM's own
   iptables. Oracle's Ubuntu images carry a REJECT rule besides the security
   list, so both have to be opened. Re-run the same command to deploy a new
   build.

Check it with `curl https://<domain>/healthz`. Logs are in
`journalctl -u bitchord-jam` and `journalctl -u caddy`.

`deploy/bitchord-deploy.sh` is the CI hook: it pulls `main` into
`/opt/unified-jam-src` and re-runs `setup.sh`. This repository is private, so
the VM needs a read-only deploy key for GitHub; override the clone URL with
`JAM_REPO_URL` if you do not use the default SSH remote.

## Deploying to Render

`render.yaml` is a Docker service built from `Dockerfile`, one instance,
health check `/healthz`. Point Render at the blueprint (or create the service
by hand and select **Docker**).

Then point the app at `https://<service>.onrender.com`, by adding this to
`local.properties` at the root of the BitChord checkout:

```properties
LISTEN_TOGETHER_SERVER=https://<service>.onrender.com
```

That becomes `BuildConfig.LISTEN_TOGETHER_SERVER` and seeds the address box on
the Listen Together screen. It is only a default — anything typed into that box
wins and persists, so running your own copy of this server never means editing
the build. `local.properties` is gitignored, so a fresh checkout builds with an
empty default and simply asks for an address the first time the screen is
opened.

Two things about Render specifically:

- **Keep it to one instance.** A party lives in the memory of the instance
  holding its WebSockets, so a second instance is a second, disjoint set of
  parties, and a join lands in whichever one the load balancer picked. Outgrowing
  that is a Redis pub/sub swap behind the party store — nothing above it moves.
- **The free plan spins down after ~15 minutes idle**, which closes every
  WebSocket and drops every party, and the next request then waits ~30 s for a
  cold start. Fine for development; for real use this wants the paid instance
  type, where the process stays up (or a free uptime monitor pinging `/healthz`
  every 12 minutes).

### Environment

Every one of these is optional — `src/config.rs` carries the defaults.

| Variable | Default | |
|---|---|---|
| `JAM_MAX_MEMBERS` | `5` | Devices per party. |
| `JAM_STATE_HEARTBEAT_MS` | `5000` | How often the truth is re-stated. |
| `JAM_PLAY_LEAD_MS` | `350` | How far ahead a resume is scheduled. |
| `JAM_MAX_UPCOMING_QUEUE` | `25` | Maximum upcoming tracks in shared queue. |
| `JAM_MAX_QUEUE_LENGTH` | `26` | Hard limit on total queue length (`1 + MaxUpcomingQueue`). |
| `JAM_DISCONNECT_GRACE_MS` | `45000` | How long a lost socket keeps its slot. |
| `JAM_EMPTY_PARTY_TTL_MS` | `120000` | How long an empty party survives. |
| `JAM_PARTY_MAX_AGE_MS` | `43200000` | Hard ceiling on a party's life. |
| `JAM_CONTROL_RATE_PER_SECOND` | `25` | Per-member control ceiling. |
| `JAM_FRAME_RATE_PER_SECOND` | `30` | Per-member WebSocket frame ceiling, including ping and sync frames. |
| `JAM_MAX_PARTIES` | `50` | Maximum concurrent parties. Conservative default for Render Free (250 sockets at five devices each). |
| `JAM_CREATE_RATE_PER_MINUTE` | `2` | Maximum new parties per client IP per minute. |
| `JAM_RATE_LIMIT_MAX_ENTRIES` | `10000` | Maximum tracked client IPs before new creations are rejected, preventing the limiter itself from growing without bound. |
| `JAM_REQUEST_MAX_BYTES` | `16384` | Maximum REST request size. |
| `JAM_WEBSOCKET_MAX_BYTES` | `16384` | Maximum incoming WebSocket message size. |
| `JAM_CONNECTION_IDLE_MS` | `900000` | Close a WebSocket that sends no message for 15 minutes. |
| `JAM_BROADCAST_CAPACITY` | `256` | Per-party fan-out ring size. Larger tolerates longer client stalls before a resync. |
| `JAM_MOCHY_MAX_ROOM_SIZE` | `6` | Largest Mochy room size (also the maximum seat count). |
| `JAM_ALLOWED_ORIGINS` | *(none)* | Comma-separated browser Origin allowlist. Native clients send no Origin and remain supported. |
| `JAM_TRUST_PROXY` | `false` | Read `X-Forwarded-For` for rate limiting only when a trusted proxy terminates requests. |
| `JAM_PUBLIC_ORIGIN` | *(none)* | Public origin emitted verbatim in invite deep links, e.g. `https://party.example.com`. Set it when TLS terminates upstream and `X-Forwarded-Proto` may be rewritten or dropped along the way. |
| `JAM_PRESENCE_INTERVAL_SEC` | `300` | Presence heartbeat interval returned to clients. |
| `JAM_PRESENCE_GRACE_SEC` | `90` | How long an install stays counted after its last ping. |
| `JAM_PRESENCE_MAX_ENTRIES` | `200000` | Cap on tracked installs. |
| `JAM_PRESENCE_PINGS_PER_MINUTE` | `20` | Presence pings per IP per minute. |
| `JAM_PRESENCE_RATE_LIMIT_MAX_IPS` | `100000` | Cap on tracked presence IPs. |
| `PORT` | `8000` | Port the server listens on. |
| `RUST_LOG` | `info` | Tracing filter. |

## Layout

```
src/main.rs       Binary: config, listener tuning, graceful shutdown
src/app.rs        Router, CORS, heartbeat and presence sweeps
src/ws.rs         BitChord WebSocket auth and per-socket select loop
src/wire.rs       Exact camelCase frames, serialized once to Bytes
src/party.rs      Party, Member, PlaybackState — the shared room model
src/hub.rs        Rooms, connection IDs, per-protocol broadcast/direct/shutdown channels
src/routes.rs     BitChord REST handlers
src/mochy.rs      Mochy `/l2g` HTTP API and JSON WebSocket adapter
src/metrolist.rs  Metrolist protobuf WebSocket adapter
src/pb.rs         Metrolist protobuf codec (envelopes, payloads, gzip, state hash)
src/sync.rs       Cross-protocol publication after a mutation
src/home.rs       Unified JAM Server browser homepage (onboarding and client setup)
src/invite.rs     Unified JAM Server invite page and deep links
src/html.rs       Shared HTML response, origin and escaping helpers
src/config.rs     Environment knobs
tests/api.rs      End-to-end BitChord REST/WebSocket tests over real TCP
tests/unified.rs  End-to-end Mochy/Metrolist/cross-protocol tests over real TCP
tests/fixtures/l2g/  Mochy protocol fixtures (shared with the client repo)
tools/jam_probe.py  Drives a real party over the wire for queue diagnostics
deploy/           Oracle Cloud install, systemd unit, Caddyfile
```

## License

GPL-3.0. See [LICENSE](LICENSE). This code is extracted from
[BitChord](https://github.com/kushagrasinghx/BitChord).
