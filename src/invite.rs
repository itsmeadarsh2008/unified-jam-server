//! The web invite landing page.
//!
//! `bitchord://party/CODE?server=ORIGIN` is the canonical deep link, and the
//! Android intent URI is the same target wrapped for Chrome. Both carry the
//! server origin so a guest's app knows which host issued the code.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;

use crate::app::AppState;
use crate::codes;
use crate::html::{escape_html, request_origin, response as html};
use crate::party::PartyStore;

pub async fn handler(
    State(state): State<Arc<AppState>>,
    Path(raw_code): Path<String>,
    headers: HeaderMap,
) -> Response {
    let origin = request_origin(&headers, &state.config);
    let code = PartyStore::resolve(&raw_code);

    if code.len() != codes::CODE_LENGTH {
        let body = INACTIVE_TEMPLATE
            .replace("{{STYLE}}", INVITE_STYLE)
            .replace("{{CODE}}", &escape_html(&raw_code));
        return html(StatusCode::BAD_REQUEST, body);
    }

    let Some(party) = state.store.get(&code) else {
        let body = INACTIVE_TEMPLATE
            .replace("{{STYLE}}", INVITE_STYLE)
            .replace("{{CODE}}", &escape_html(&code));
        return html(StatusCode::NOT_FOUND, body);
    };

    let metrolist_code = party.metrolist_code();
    let (title, artist, member_count) = {
        let party_state = party.lock();
        let (title, artist) = party_state
            .playback
            .track
            .as_ref()
            .map(|track| (track.title.clone(), track.artist.clone()))
            .unwrap_or_default();
        (title, artist, party_state.members.len())
    };

    let encoded_origin = form_encode(&origin);
    let deep_link = format!("bitchord://party/{code}?server={encoded_origin}");
    let intent =
        format!("intent://party/{code}?server={encoded_origin}#Intent;scheme=bitchord;end");

    let now_playing = if title.is_empty() {
        String::new()
    } else {
        let track = if artist.is_empty() {
            escape_html(&title)
        } else {
            format!("{} - {}", escape_html(&title), escape_html(&artist))
        };
        format!(
            r#"<div class="now-playing"><span class="now-label">Playing now</span><span class="now-track">{track}</span></div>"#
        )
    };

    let body = ACTIVE_TEMPLATE
        .replace("{{STYLE}}", INVITE_STYLE)
        .replace("{{CODE}}", &escape_html(&code))
        .replace("{{METROLIST_CODE}}", &escape_html(&metrolist_code))
        .replace("{{MEMBER_COUNT}}", &member_count.to_string())
        .replace("{{NOW_PLAYING}}", &now_playing)
        .replace("{{DEEP_LINK_URI}}", &escape_html(&deep_link))
        .replace("{{INTENT_JS}}", &js_string(&intent))
        .replace("{{DEEP_LINK_JS}}", &js_string(&deep_link));

    html(StatusCode::OK, body)
}

/// `url.QueryEscape` equivalent for the server origin.
fn form_encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// A quoted JavaScript string literal.
fn js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

const INVITE_STYLE: &str = r##"
        :root {
            --bg: #0b0f0e;
            --surface: rgba(8, 14, 13, 0.72);
            --surface-deep: rgba(6, 10, 9, 0.82);
            --ink: #ffffff;
            --soft: #d9dedb;
            --muted: #b2b8b5;
            --accent: #ffa25c;
            --accent-ink: #1a1209;
            --line: rgba(255, 255, 255, 0.14);
            --font-display: "Host Grotesk", system-ui, sans-serif;
            --font-text: "Host Grotesk", system-ui, sans-serif;
            --font-mono: "JetBrains Mono", ui-monospace, "SFMono-Regular", Menlo, Consolas, monospace;
            --r-sm: 8px;
            --r-md: 12px;
            --r-lg: 20px;
            --wrap: 1120px;
            --gut: 80px;
            --nav: 72px;
        }
        * { box-sizing: border-box; }
        html, body { margin: 0; }
        html { background: var(--bg); -webkit-text-size-adjust: 100%; }
        body {
            min-height: 100vh;
            display: flex;
            flex-direction: column;
            color: var(--ink);
            background: #08100e;
            font-family: var(--font-text);
            font-size: 16px;
            line-height: 1.5;
            -webkit-font-smoothing: antialiased;
            text-rendering: optimizeLegibility;
        }
        .koi-pond {
            position: fixed;
            inset: 0;
            z-index: 0;
            width: 100%;
            height: 100dvh;
            overflow: hidden;
            background: #0b4b3e;
            pointer-events: none;
        }
        @media (pointer: coarse) {
            .koi-pond { display: none; }
        }
        body::before {
            content: "";
            position: fixed;
            inset: 0;
            z-index: 1;
            pointer-events: none;
            background:
                linear-gradient(180deg, rgba(6, 10, 9, 0.48) 0%, rgba(6, 10, 9, 0.22) 44%, rgba(6, 10, 9, 0.68) 100%),
                linear-gradient(90deg, rgba(6, 10, 9, 0.7) 0%, rgba(6, 10, 9, 0.42) 38%, rgba(6, 10, 9, 0.12) 74%, rgba(6, 10, 9, 0.18) 100%);
        }
        a, button { -webkit-tap-highlight-color: transparent; }
        .wrap {
            width: min(100% - 2 * var(--gut), var(--wrap));
            margin-inline: auto;
        }
        .skip-link {
            position: fixed;
            top: 8px;
            left: 8px;
            z-index: 100;
            padding: 10px 14px;
            border-radius: var(--r-sm);
            background: var(--accent);
            color: var(--accent-ink);
            font-size: 14px;
            font-weight: 600;
            text-decoration: none;
            transform: translateY(-160%);
        }
        .skip-link:focus { transform: none; }
        :focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }

        .site-header {
            position: relative;
            z-index: 2;
            height: var(--nav);
            background: transparent;
        }
        .header-inner {
            height: 100%;
            display: flex;
            align-items: center;
            justify-content: space-between;
            gap: 24px;
        }
        .brand {
            display: inline-flex;
            align-items: center;
            gap: 10px;
            color: var(--ink);
            font-family: var(--font-display);
            font-size: 20px;
            font-weight: 600;
            letter-spacing: -0.025em;
            text-decoration: none;
            white-space: nowrap;
            text-shadow: 0 1px 18px rgba(0, 0, 0, 0.55);
        }
        .brand-mark {
            width: 30px;
            height: 30px;
            flex: none;
            color: var(--ink);
        }
        .nav-link {
            display: inline-flex;
            align-items: center;
            min-height: 44px;
            color: var(--soft);
            font-size: 15px;
            font-weight: 500;
            text-decoration: none;
            border-bottom: 1px solid transparent;
            text-shadow: 0 1px 18px rgba(0, 0, 0, 0.55);
            transition: color 0.15s ease, border-color 0.15s ease;
        }
        .nav-link:hover { color: var(--ink); border-color: var(--accent); }

        main {
            position: relative;
            z-index: 2;
            flex: 1;
            padding: calc(var(--nav) + 48px) 0 72px;
            display: flex;
            align-items: center;
        }
        .hero-grid {
            display: grid;
            grid-template-columns: minmax(0, 1.06fr) minmax(0, 0.94fr);
            gap: 48px;
            align-items: center;
        }
        .pill {
            display: inline-flex;
            align-items: center;
            gap: 8px;
            min-height: 30px;
            padding: 4px 12px;
            border: 1px solid var(--line);
            border-radius: 999px;
            background: var(--surface);
            color: var(--soft);
            font-size: 13px;
            font-weight: 500;
            backdrop-filter: blur(18px) saturate(1.15);
            -webkit-backdrop-filter: blur(18px) saturate(1.15);
        }
        .status-dot {
            width: 7px;
            height: 7px;
            flex: none;
            border-radius: 50%;
            background: var(--accent);
            animation: pulse 2.8s ease-in-out infinite;
        }
        .status-dot.offline { background: #ff7b72; animation: none; }
        h1 {
            max-width: 12ch;
            margin: 20px 0 0;
            font-family: var(--font-display);
            font-size: clamp(38px, 4.4vw, 62px);
            font-weight: 500;
            line-height: 1.02;
            letter-spacing: -0.04em;
        }
        .lead {
            max-width: 48ch;
            margin: 20px 0 0;
            color: var(--soft);
            font-size: 19px;
            line-height: 1.55;
        }
        .code-panel {
            margin-top: 32px;
            padding: 24px;
            border: 1px solid var(--line);
            border-radius: var(--r-lg);
            background: var(--surface);
            backdrop-filter: blur(18px) saturate(1.15);
            -webkit-backdrop-filter: blur(18px) saturate(1.15);
        }
        .code-row {
            display: flex;
            flex-wrap: wrap;
            align-items: flex-end;
            justify-content: space-between;
            gap: 16px;
        }
        .label {
            display: block;
            margin-bottom: 6px;
            color: var(--muted);
            font-size: 13px;
            font-weight: 500;
        }
        .room-code {
            color: var(--ink);
            font-family: var(--font-mono);
            font-size: clamp(34px, 5vw, 46px);
            font-weight: 500;
            line-height: 1.05;
            letter-spacing: 0.12em;
            font-variant-numeric: tabular-nums;
            overflow-wrap: anywhere;
        }
        .alias { text-align: right; }
        .alias-code {
            color: var(--accent);
            font-family: var(--font-mono);
            font-size: 18px;
            font-weight: 500;
            line-height: 1.3;
            letter-spacing: 0.08em;
            font-variant-numeric: tabular-nums;
            overflow-wrap: anywhere;
        }
        .now-playing {
            display: grid;
            gap: 4px;
            margin-top: 20px;
            padding-top: 18px;
            border-top: 1px solid var(--line);
        }
        .now-label { color: var(--muted); font-size: 13px; font-weight: 500; }
        .now-track { color: var(--soft); font-size: 16px; line-height: 1.5; overflow-wrap: anywhere; }

        .join-panel {
            display: grid;
            gap: 18px;
            padding: 28px;
            border: 1px solid var(--line);
            border-radius: var(--r-lg);
            background: var(--surface);
            backdrop-filter: blur(18px) saturate(1.15);
            -webkit-backdrop-filter: blur(18px) saturate(1.15);
        }
        .join-panel h2 {
            margin: 0;
            font-family: var(--font-display);
            font-size: 26px;
            font-weight: 500;
            line-height: 1.1;
            letter-spacing: -0.03em;
        }
        .join-panel h3 {
            margin: 0;
            font-family: var(--font-display);
            font-size: 17px;
            font-weight: 500;
            line-height: 1.3;
        }
        .join-panel p { margin: 0; color: var(--soft); font-size: 16px; line-height: 1.55; }
        .rule { height: 1px; margin: 4px 0; border: 0; background: var(--line); }
        .client-list { list-style: none; margin: 0; padding: 0; display: grid; }
        .client-list li {
            display: flex;
            align-items: baseline;
            justify-content: space-between;
            gap: 16px;
            padding: 12px 0;
            border-top: 1px solid var(--line);
            font-size: 15px;
        }
        .client-list li:first-child { border-top: 0; padding-top: 0; }
        .client-list li:last-child { padding-bottom: 0; }
        .client-list .name { color: var(--ink); font-weight: 500; }
        .client-list .path {
            color: var(--muted);
            font-family: var(--font-mono);
            font-size: 13px;
            text-align: right;
            overflow-wrap: anywhere;
        }

        .btn {
            display: inline-flex;
            align-items: center;
            justify-content: center;
            min-height: 52px;
            padding: 0 24px;
            border: 1px solid var(--accent);
            border-radius: var(--r-md);
            background: var(--accent);
            color: var(--accent-ink);
            font-family: var(--font-text);
            font-size: 16px;
            font-weight: 600;
            line-height: 1;
            text-decoration: none;
            cursor: pointer;
            transition: background 0.15s ease, transform 0.15s ease;
        }
        .btn:hover { background: #ffb57d; transform: translateY(-1px); }
        .btn:active { transform: translateY(1px); }
        .join-panel .btn { width: 100%; }

        .message {
            max-width: 640px;
            margin-inline: auto;
            padding: 40px;
            border: 1px solid var(--line);
            border-radius: var(--r-lg);
            background: var(--surface);
            backdrop-filter: blur(18px) saturate(1.15);
            -webkit-backdrop-filter: blur(18px) saturate(1.15);
        }
        .message h1 { max-width: 14ch; font-size: clamp(34px, 4vw, 52px); }
        .message .lead { max-width: 50ch; font-size: 17px; }
        .message .code-panel { margin-top: 28px; background: var(--surface-deep); }
        .message .room-code { color: var(--muted); }
        .message .btn { margin-top: 24px; }

        .site-footer { position: relative; z-index: 2; padding: 24px 0 32px; border-top: 1px solid var(--line); }
        .footer-inner {
            display: flex;
            align-items: center;
            justify-content: space-between;
            gap: 16px;
            flex-wrap: wrap;
            color: var(--muted);
            font-size: 13px;
        }
        .footer-brand {
            display: inline-flex;
            align-items: center;
            gap: 8px;
            color: var(--soft);
            font-weight: 500;
        }
        .footer-brand .brand-mark { width: 22px; height: 22px; }
        .footer-links a {
            color: var(--muted);
            text-decoration: none;
            border-bottom: 1px solid transparent;
            transition: color 0.15s ease, border-color 0.15s ease;
        }
        .footer-links a:hover { color: var(--ink); border-color: var(--accent); }

        @keyframes rise {
            from { opacity: 0; transform: translateY(14px); }
            to { opacity: 1; transform: none; }
        }
        @keyframes pulse {
            0%, 100% { opacity: 1; }
            50% { opacity: 0.35; }
        }
        .copy-block[data-enter], .join-panel[data-enter], .message[data-enter] {
            animation: rise 0.55s cubic-bezier(0.2, 0.7, 0.2, 1) both;
        }
        .code-panel[data-enter] { animation: rise 0.55s cubic-bezier(0.2, 0.7, 0.2, 1) 0.06s both; }
        .join-panel[data-enter] { animation-delay: 0.1s; }

        @media (max-width: 1100px) {
            :root { --gut: 48px; }
            .hero-grid { gap: 36px; }
        }
        @media (max-width: 900px) {
            .hero-grid { grid-template-columns: 1fr; gap: 32px; }
            h1 { max-width: 14ch; }
        }
        @media (max-width: 640px) {
            :root { --gut: 24px; --nav: 56px; }
            .brand { font-size: 18px; }
            .brand-mark { width: 27px; height: 27px; }
            .nav-link { font-size: 14px; }
            main { padding: calc(var(--nav) + 32px) 0 56px; align-items: flex-start; }
            h1 { font-size: clamp(34px, 10vw, 44px); }
            .lead { font-size: 17px; }
            .code-panel { padding: 20px; }
            .code-row { flex-direction: column; align-items: flex-start; }
            .alias { text-align: left; }
            .join-panel { padding: 22px; }
            .message { padding: 28px 22px; }
            .message .btn { width: 100%; }
            .footer-inner { align-items: flex-start; flex-direction: column; }
        }
        @media (prefers-reduced-motion: reduce) {
            *, *::before, *::after {
                animation: none !important;
                transition: none !important;
            }
        }
"##;

const ACTIVE_TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="UTF-8">
    <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
    <title>Join room {{CODE}} · Unified JAM Server</title>
    <meta name="description" content="Open room {{CODE}} in BitChord or enter the same code in Mochy Music and Metrolist.">
    <meta name="theme-color" content="#08100e">
    <link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 400 400' fill='none' stroke='%23ffa25c' stroke-width='44'%3E%3Crect x='80' y='80' width='170' height='170' rx='60'/%3E%3Crect x='150' y='150' width='170' height='170' rx='60'/%3E%3C/svg%3E">
    <link rel="preconnect" href="https://fonts.googleapis.com">
    <link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
    <link href="https://fonts.googleapis.com/css2?family=Host+Grotesk:wght@400..700&family=JetBrains+Mono:wght@400..500&display=swap" rel="stylesheet">
    <script src="/showcase/koi-pond.js" defer></script>
    <style>{{STYLE}}</style>
</head>
<body>
<div class="koi-pond" data-koi-pond aria-hidden="true"></div>
<header class="site-header">
    <div class="wrap header-inner">
        <a class="skip-link" href="#room">Skip to room details</a>
        <a class="brand" href="/">
            <svg class="brand-mark" viewBox="0 0 400 400" fill="none" stroke="currentColor" stroke-width="44" aria-hidden="true" focusable="false"><rect x="80" y="80" width="170" height="170" rx="60"/><rect x="150" y="150" width="170" height="170" rx="60"/></svg>
            <span>Unified JAM Server</span>
        </a>
        <a class="nav-link" href="/">Server homepage</a>
    </div>
</header>

<main id="room">
    <div class="wrap hero-grid">
        <div class="copy-block" data-enter>
            <span class="pill">
                <span class="status-dot" aria-hidden="true"></span>
                Unified JAM Server
                <span aria-hidden="true">·</span>
                {{MEMBER_COUNT}} in the room
            </span>
            <h1>Join the jam in BitChord.</h1>
            <p class="lead">This page opens BitChord with the room code and this server's address. Mochy Music and Metrolist can join the same room by code.</p>
            <div class="code-panel" data-enter>
                <div class="code-row">
                    <div>
                        <span class="label">Room code</span>
                        <div class="room-code">{{CODE}}</div>
                    </div>
                    <div class="alias">
                        <span class="label">Metrolist code</span>
                        <div class="alias-code">{{METROLIST_CODE}}</div>
                    </div>
                </div>
                {{NOW_PLAYING}}
            </div>
        </div>

        <aside class="join-panel" data-enter aria-labelledby="join-title">
            <h2 id="join-title">Join this room</h2>
            <p>BitChord opens on its own in a moment. If nothing happens, press the button below.</p>
            <a id="joinBtn" class="btn" href="{{DEEP_LINK_URI}}">Open in BitChord</a>
            <hr class="rule">
            <h3>Joining from another app</h3>
            <ul class="client-list">
                <li><span class="name">Mochy Music</span><span class="path">room {{CODE}}</span></li>
                <li><span class="name">Metrolist</span><span class="path">room {{METROLIST_CODE}}</span></li>
            </ul>
        </aside>
    </div>
</main>

<footer class="site-footer">
    <div class="wrap footer-inner">
        <span class="footer-brand">
            <svg class="brand-mark" viewBox="0 0 400 400" fill="none" stroke="currentColor" stroke-width="44" aria-hidden="true" focusable="false"><rect x="80" y="80" width="170" height="170" rx="60"/><rect x="150" y="150" width="170" height="170" rx="60"/></svg>
            <span>Unified JAM Server</span>
        </span>
        <span class="footer-links">
            <a href="/">Server homepage</a>
        </span>
    </div>
</footer>

<script>
    var intentUri = {{INTENT_JS}};
    var deepLink = {{DEEP_LINK_JS}};
    var isAndroid = /Android/i.test(navigator.userAgent);
    var joinBtn = document.getElementById('joinBtn');
    if (isAndroid) {
        joinBtn.href = intentUri;
    }
    function launch() {
        window.location.href = isAndroid ? intentUri : deepLink;
    }
    setTimeout(launch, 100);
</script>
</body>
</html>"##;

const INACTIVE_TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="UTF-8">
    <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
    <title>Room {{CODE}} not found · Unified JAM Server</title>
    <meta name="description" content="This room code has expired or does not exist on Unified JAM Server.">
    <meta name="theme-color" content="#08100e">
    <link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 400 400' fill='none' stroke='%23ffa25c' stroke-width='44'%3E%3Crect x='80' y='80' width='170' height='170' rx='60'/%3E%3Crect x='150' y='150' width='170' height='170' rx='60'/%3E%3C/svg%3E">
    <link rel="preconnect" href="https://fonts.googleapis.com">
    <link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
    <link href="https://fonts.googleapis.com/css2?family=Host+Grotesk:wght@400..700&family=JetBrains+Mono:wght@400..500&display=swap" rel="stylesheet">
    <script src="/showcase/koi-pond.js" defer></script>
    <style>{{STYLE}}</style>
</head>
<body>
<div class="koi-pond" data-koi-pond aria-hidden="true"></div>
<header class="site-header">
    <div class="wrap header-inner">
        <a class="skip-link" href="#room">Skip to room details</a>
        <a class="brand" href="/">
            <svg class="brand-mark" viewBox="0 0 400 400" fill="none" stroke="currentColor" stroke-width="44" aria-hidden="true" focusable="false"><rect x="80" y="80" width="170" height="170" rx="60"/><rect x="150" y="150" width="170" height="170" rx="60"/></svg>
            <span>Unified JAM Server</span>
        </a>
        <a class="nav-link" href="/">Server homepage</a>
    </div>
</header>

<main id="room">
    <div class="wrap">
        <section class="message" data-enter aria-labelledby="missing-title">
            <span class="pill">
                <span class="status-dot offline" aria-hidden="true"></span>
                Unified JAM Server
            </span>
            <h1 id="missing-title">This room isn't open.</h1>
            <p class="lead">Room code {{CODE}} has expired or was never created on this server. Ask the host for a new code, or open the homepage to check the server.</p>
            <div class="code-panel">
                <span class="label">Room code</span>
                <div class="room-code">{{CODE}}</div>
            </div>
            <a class="btn" href="/">Open Unified JAM Server</a>
        </section>
    </div>
</main>

<footer class="site-footer">
    <div class="wrap footer-inner">
        <span class="footer-brand">
            <svg class="brand-mark" viewBox="0 0 400 400" fill="none" stroke="currentColor" stroke-width="44" aria-hidden="true" focusable="false"><rect x="80" y="80" width="170" height="170" rx="60"/><rect x="150" y="150" width="170" height="170" rx="60"/></svg>
            <span>Unified JAM Server</span>
        </span>
        <span class="footer-links">
            <a href="/">Server homepage</a>
        </span>
    </div>
</footer>
</body>
</html>"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_encoding_is_stable() {
        assert_eq!(
            form_encode("https://party.example.com"),
            "https%3A%2F%2Fparty.example.com"
        );
    }
}
