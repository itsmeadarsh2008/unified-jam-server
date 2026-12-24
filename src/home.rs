//! The browser-facing onboarding homepage for Unified JAM Server.
//!
//! Browsers asking for HTML at `/` get this page; API clients still receive
//! the JSON status payload, so existing health checks and scripts are
//! unaffected.

use axum::http::{header::ACCEPT, HeaderMap, StatusCode};
use axum::response::Response;

use crate::app::AppState;
use crate::html::{escape_html, request_origin, response};

/// True when the request asks for an HTML document (a normal browser visit).
pub fn wants_html(headers: &HeaderMap) -> bool {
    let Some(accept) = headers.get(ACCEPT).and_then(|value| value.to_str().ok()) else {
        return false;
    };
    accept.split(',').any(|part| {
        part.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("text/html")
    })
}

pub fn render(state: &AppState, headers: &HeaderMap) -> Response {
    let origin = display_origin(&request_origin(headers, &state.config));
    let ws_url = websocket_url(&origin);
    let body = HOME_TEMPLATE
        .replace("{{ORIGIN}}", &escape_html(&origin))
        .replace("{{WS_URL}}", &escape_html(&ws_url))
        .replace("{{PARTIES}}", &state.store.len().to_string())
        .replace("{{MEMBERS}}", &state.store.member_count().to_string());
    response(StatusCode::OK, body)
}

/// Browsers and Metrolist need TLS everywhere except local targets, so a
/// public `http` origin is displayed (and copied) as `https`. Local and LAN
/// hosts keep `http`, which is all they can serve.
fn display_origin(origin: &str) -> String {
    let Some(rest) = origin.strip_prefix("http://") else {
        return origin.to_string();
    };
    if is_local_target(rest) {
        return origin.to_string();
    }
    format!("https://{rest}")
}

fn is_local_target(rest: &str) -> bool {
    let host = rest.split('/').next().unwrap_or("");
    if host.eq_ignore_ascii_case("localhost") || host.starts_with("localhost:") {
        return true;
    }
    if host.starts_with('[') {
        return host.starts_with("[::1]");
    }
    let base = host.split(':').next().unwrap_or("");
    if base == "127.0.0.1" {
        return true;
    }
    let mut octets = base.split('.');
    let nums: Vec<u8> = octets
        .by_ref()
        .take(4)
        .map(|o| o.parse().unwrap_or(255))
        .collect();
    if nums.len() != 4 || octets.next().is_some() {
        return false;
    }
    nums[0] == 10
        || (nums[0] == 172 && (16..32).contains(&nums[1]))
        || (nums[0] == 192 && nums[1] == 168)
}

fn websocket_url(origin: &str) -> String {
    if let Some(rest) = origin.strip_prefix("https://") {
        format!("wss://{rest}/ws")
    } else if let Some(rest) = origin.strip_prefix("http://") {
        format!("ws://{rest}/ws")
    } else {
        format!("{}/ws", origin.trim_end_matches('/'))
    }
}

const HOME_TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="en" data-type="software" data-radius="soft">
<head>
    <meta charset="UTF-8">
    <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
    <meta name="page-type" content="software">
    <meta name="site-kind" content="software">
    <title>Unified JAM Server: synced listening rooms for three music apps</title>
    <meta name="description" content="Create one six-digit room and play music in sync across BitChord, Mochy Music and Metrolist.">
    <meta property="og:title" content="Unified JAM Server">
    <meta property="og:description" content="Synced listening rooms for BitChord, Mochy Music and Metrolist.">
    <meta property="og:type" content="website">
    <meta name="theme-color" content="#08100e">
    <link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 400 400' fill='none' stroke='%23ffa25c' stroke-width='44'%3E%3Crect x='80' y='80' width='170' height='170' rx='60'/%3E%3Crect x='150' y='150' width='170' height='170' rx='60'/%3E%3C/svg%3E">
    <link rel="preconnect" href="https://fonts.googleapis.com">
    <link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
    <link href="https://fonts.googleapis.com/css2?family=Host+Grotesk:wght@400..700&family=JetBrains+Mono:wght@400..500&display=swap" rel="stylesheet">
    <script src="/showcase/koi-pond.js" defer></script>
    <style>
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
            --line-accent: rgba(255, 162, 92, 0.4);
            --font-display: "Host Grotesk", system-ui, sans-serif;
            --font-text: "Host Grotesk", system-ui, sans-serif;
            --font-mono: "JetBrains Mono", ui-monospace, "SFMono-Regular", Menlo, Consolas, monospace;
            --r-sm: 8px;
            --r-md: 12px;
            --r-lg: 20px;
            --wrap: 1280px;
            --gut: 80px;
            --nav: 72px;
        }
        * { box-sizing: border-box; margin: 0; padding: 0; }
        html { scroll-behavior: auto; background: var(--bg); }
        body {
            min-height: 100vh;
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
        a, button, input { -webkit-tap-highlight-color: transparent; }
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
            transform: translateY(-140%);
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

        main { position: relative; z-index: 2; }
        .hero {
            min-height: calc(100svh - var(--nav));
            padding: 56px 0 64px;
            display: flex;
            align-items: center;
        }
        .hero-grid {
            display: grid;
            grid-template-columns: minmax(0, 1.04fr) minmax(0, 0.96fr);
            gap: 56px;
            align-items: center;
        }
        h1 {
            max-width: 11ch;
            font-family: var(--font-display);
            font-size: clamp(42px, 4.7vw, 68px);
            font-weight: 500;
            line-height: 1.02;
            letter-spacing: -0.045em;
        }
        .lead {
            max-width: 54ch;
            margin-top: 22px;
            color: var(--soft);
            font-size: 19px;
            line-height: 1.55;
        }
        .join-form { margin-top: 30px; max-width: 500px; }
        .field-label {
            display: block;
            margin-bottom: 8px;
            color: var(--ink);
            font-size: 14px;
            font-weight: 500;
        }
        .field-row { display: flex; gap: 10px; }
        .field-input {
            min-width: 0;
            flex: 1;
            height: 52px;
            padding: 0 16px;
            border: 1px solid var(--line);
            border-radius: var(--r-md);
            background: var(--surface);
            color: var(--ink);
            font-family: var(--font-mono);
            font-size: 20px;
            font-weight: 500;
            letter-spacing: 0.12em;
        }
        .field-input::placeholder { color: #77747b; }
        .field-input:hover { border-color: rgba(255, 255, 255, 0.22); }
        .field-input[aria-invalid="true"] { border-color: #f3a69b; }
        .field-input:focus-visible {
            outline: 2px solid var(--accent);
            outline-offset: 2px;
            border-color: var(--accent);
        }
        .btn {
            display: inline-flex;
            align-items: center;
            justify-content: center;
            min-height: 48px;
            padding: 0 22px;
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
            white-space: nowrap;
            transition: background 0.15s ease, transform 0.15s ease;
        }
        .btn:hover { background: #ffb57d; transform: translateY(-1px); }
        .btn:active { transform: translateY(1px); }
        .join-form .btn { height: 52px; }
        .field-error {
            min-height: 21px;
            margin-top: 8px;
            color: #f3b0a6;
            font-size: 14px;
            line-height: 1.45;
        }
        .field-hint {
            margin-top: 4px;
            color: var(--muted);
            font-size: 14px;
            line-height: 1.5;
        }
        code {
            font-family: var(--font-mono);
            font-size: 0.92em;
        }
        .field-hint code { color: var(--accent); }

        .server-panel {
            position: relative;
            overflow: hidden;
            padding: 26px 28px 24px;
            border: 1px solid var(--line);
            border-radius: var(--r-lg);
            background: var(--surface);
            backdrop-filter: blur(18px) saturate(1.15);
            -webkit-backdrop-filter: blur(18px) saturate(1.15);
        }
        .panel-top {
            display: flex;
            align-items: center;
            justify-content: space-between;
            gap: 16px;
        }
        .panel-kicker {
            color: var(--muted);
            font-size: 13px;
            font-weight: 500;
        }
        .panel-status {
            display: inline-flex;
            align-items: center;
            gap: 7px;
            color: var(--accent);
            font-family: var(--font-mono);
            font-size: 12px;
        }
        .live-dot {
            width: 6px;
            height: 6px;
            border-radius: 50%;
            background: var(--accent);
            animation: pulse 2.8s ease-in-out infinite;
        }
        .room-pass {
            display: flex;
            align-items: flex-end;
            justify-content: space-between;
            gap: 20px;
            margin-top: 16px;
            padding-bottom: 22px;
            border-bottom: 1px solid var(--line);
        }
        .panel-label {
            display: block;
            color: var(--muted);
            font-size: 13px;
            font-weight: 500;
        }
        .room-code {
            margin-top: 5px;
            color: var(--accent);
            font-family: var(--font-mono);
            font-size: 34px;
            font-weight: 500;
            line-height: 1.05;
            letter-spacing: 0.13em;
        }
        .alias { text-align: right; }
        .alias-code {
            margin-top: 5px;
            color: var(--soft);
            font-family: var(--font-mono);
            font-size: 16px;
            letter-spacing: 0.07em;
        }
        .endpoint-list { margin: 0; padding: 0; }
        .endpoint-row {
            display: grid;
            gap: 5px;
            padding: 15px 0;
            border-bottom: 1px solid var(--line);
        }
        .endpoint-row dt {
            color: var(--muted);
            font-size: 13px;
            font-weight: 500;
        }
        .endpoint-row dd {
            margin: 0;
            color: #e9e6e1;
            font-family: var(--font-mono);
            font-size: 13px;
            line-height: 1.5;
            overflow-wrap: anywhere;
        }
        .endpoint-value {
            display: flex;
            align-items: center;
            justify-content: space-between;
            gap: 12px;
        }
        .endpoint-value code { min-width: 0; }
        .copy-btn {
            flex: none;
            min-height: 36px;
            padding: 0 14px;
            border: 1px solid var(--line-accent);
            border-radius: var(--r-sm);
            background: transparent;
            color: var(--accent);
            font-family: var(--font-text);
            font-size: 13px;
            font-weight: 600;
            line-height: 1;
            cursor: pointer;
            transition: background 0.15s ease;
        }
        .copy-btn:hover { background: rgba(255, 162, 92, 0.14); }
        .copy-btn:active { transform: translateY(1px); }
        .client-list { list-style: none; margin: 0; padding: 0; }
        .client-list li {
            display: flex;
            align-items: center;
            justify-content: space-between;
            gap: 12px;
            padding: 11px 0;
            border-bottom: 1px solid var(--line);
            font-size: 14px;
        }
        .client-name { display: inline-flex; align-items: center; gap: 9px; font-weight: 500; }
        .panel-logo {
            width: 18px;
            height: 18px;
            flex: none;
            border-radius: 5px;
        }
        .client-path {
            color: var(--muted);
            font-family: var(--font-mono);
            font-size: 12px;
        }
        .panel-stats {
            display: grid;
            grid-template-columns: 1fr 1fr;
            gap: 20px;
            padding-top: 20px;
        }
        .panel-stat strong {
            display: block;
            font-family: var(--font-display);
            font-size: 32px;
            font-weight: 500;
            line-height: 1.05;
            letter-spacing: -0.03em;
        }
        .panel-stat span { color: var(--muted); font-size: 13px; }

        .clients { padding: 32px 0 96px; }
        .section-head { max-width: 640px; margin-bottom: 36px; }
        h2 {
            font-family: var(--font-display);
            font-size: clamp(30px, 3vw, 44px);
            font-weight: 500;
            line-height: 1.08;
            letter-spacing: -0.035em;
        }
        .section-head p {
            margin-top: 14px;
            color: var(--soft);
            font-size: 17px;
            line-height: 1.6;
            max-width: 60ch;
        }
        .client-grid {
            display: grid;
            grid-template-columns: repeat(3, minmax(0, 1fr));
            gap: 20px;
        }
        .client-card {
            display: flex;
            flex-direction: column;
            gap: 16px;
            min-height: 280px;
            padding: 26px;
            border: 1px solid var(--line);
            border-radius: var(--r-lg);
            background: var(--surface);
            backdrop-filter: blur(18px) saturate(1.15);
            -webkit-backdrop-filter: blur(18px) saturate(1.15);
            transition: transform 0.15s ease, border-color 0.15s ease;
        }
        .client-card:hover { transform: translateY(-2px); border-color: rgba(255, 255, 255, 0.2); }
        .client-card h3 {
            font-family: var(--font-display);
            font-size: 22px;
            font-weight: 500;
            line-height: 1.15;
            letter-spacing: -0.02em;
        }
        .client-head {
            display: flex;
            align-items: center;
            gap: 12px;
        }
        .client-logo {
            width: 32px;
            height: 32px;
            flex: none;
            border-radius: 8px;
        }
        .client-kind { color: var(--muted); font-family: var(--font-mono); font-size: 12px; }
        .endpoint { margin-top: 2px; padding-bottom: 16px; border-bottom: 1px solid var(--line); }
        .endpoint-label {
            display: block;
            margin-bottom: 6px;
            color: var(--muted);
            font-size: 13px;
            font-weight: 500;
        }
        .endpoint-url {
            display: block;
            color: #e9e6e1;
            font-family: var(--font-mono);
            font-size: 13px;
            line-height: 1.5;
            overflow-wrap: anywhere;
        }
        .client-card p { margin-top: auto; color: var(--soft); font-size: 15px; line-height: 1.6; }
        .client-card p code { color: var(--accent); }

        .site-footer { position: relative; z-index: 2; padding: 24px 0 36px; border-top: 1px solid var(--line); }
        .footer-inner {
            display: flex;
            align-items: center;
            justify-content: space-between;
            gap: 16px;
            flex-wrap: wrap;
            color: var(--muted);
            font-size: 13px;
        }
        .footer-brand { display: inline-flex; align-items: center; gap: 9px; font-weight: 500; }
        .footer-brand .brand-mark { width: 22px; height: 22px; }
        .footer-links { display: flex; gap: 20px; }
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
        .hero-copy[data-enter], .server-panel[data-enter] {
            animation: rise 0.6s cubic-bezier(0.2, 0.7, 0.2, 1) both;
        }
        .server-panel[data-enter] { animation-delay: 0.08s; }

        @media (max-width: 1100px) {
            :root { --gut: 48px; }
            .hero-grid { gap: 40px; }
        }
        @media (max-width: 900px) {
            .hero { min-height: 0; padding: 48px 0 56px; }
            .hero-grid { grid-template-columns: 1fr; }
            h1 { max-width: 14ch; }
            .client-grid { grid-template-columns: 1fr; }
            .client-card { min-height: 0; }
        }
        @media (max-width: 640px) {
            :root { --gut: 24px; --nav: 56px; }
            .brand { font-size: 18px; }
            .brand-mark { width: 27px; height: 27px; }
            .nav-link { font-size: 14px; }
            .hero { padding: 40px 0 48px; }
            h1 { max-width: none; font-size: clamp(36px, 10vw, 46px); }
            .lead { margin-top: 18px; font-size: 17px; }
            .join-form { margin-top: 24px; }
            .field-row { flex-direction: column; }
            .join-form .btn { width: 100%; }
            .room-pass { align-items: flex-start; flex-direction: column; gap: 14px; }
            .alias { text-align: left; }
            .server-panel { padding: 22px 20px; }
            .clients { padding: 20px 0 64px; }
            .client-card { padding: 22px 20px; }
            .footer-inner { align-items: flex-start; flex-direction: column; }
        }
        @media (prefers-reduced-motion: reduce) {
            *, *::before, *::after {
                animation: none !important;
                transition: none !important;
                scroll-behavior: auto !important;
            }
        }
    </style>
</head>
<body>
<div class="koi-pond" data-koi-pond aria-hidden="true"></div>
<header class="site-header">
    <div class="wrap header-inner">
        <a class="skip-link" href="#connect">Skip to client setup</a>
        <a class="brand" href="/" aria-label="Unified JAM Server home">
            <svg class="brand-mark" viewBox="0 0 400 400" fill="none" stroke="currentColor" stroke-width="44" aria-hidden="true" focusable="false"><rect x="80" y="80" width="170" height="170" rx="60"/><rect x="150" y="150" width="170" height="170" rx="60"/></svg>
            <span>Unified JAM Server</span>
        </a>
        <a class="nav-link" href="#connect">Connect a client</a>
    </div>
</header>

<main id="top">
    <section class="hero" aria-labelledby="hero-title">
        <div class="wrap hero-grid">
            <div class="hero-copy" data-enter>
                <h1 id="hero-title">Listening rooms for three music apps</h1>
                <p class="lead">Create one six-digit room and play music in sync across BitChord, Mochy Music and Metrolist. Every client joins the same queue, members and playback state.</p>
                <form class="join-form" id="joinForm" novalidate>
                    <label class="field-label" for="code">Room code</label>
                    <div class="field-row">
                        <input class="field-input" id="code" name="code" type="text" inputmode="numeric" autocomplete="off" maxlength="8" placeholder="123456" aria-describedby="codeError codeHint" required>
                        <button class="btn" type="submit">Open room</button>
                    </div>
                    <p class="field-error" id="codeError" role="status" aria-live="polite"></p>
                    <p class="field-hint" id="codeHint">Six digits work everywhere. Metrolist uses the same code with <code>00</code> added.</p>
                </form>
            </div>

            <aside class="server-panel" data-enter aria-label="Live server connection details">
                <div class="panel-top">
                    <span class="panel-kicker">Live server</span>
                    <span class="panel-status"><span class="live-dot" aria-hidden="true"></span>online</span>
                </div>
                <div class="room-pass">
                    <div>
                        <span class="panel-label">Example room code</span>
                        <div class="room-code">123456</div>
                    </div>
                    <div class="alias">
                        <span class="panel-label">Metrolist alias</span>
                        <div class="alias-code">12345600</div>
                    </div>
                </div>
                <dl class="endpoint-list">
                    <div class="endpoint-row">
                        <dt>Server address</dt>
                        <dd class="endpoint-value"><code>{{ORIGIN}}</code><button class="copy-btn" type="button" data-copy aria-label="Copy server address">Copy</button></dd>
                    </div>
                    <div class="endpoint-row">
                        <dt>WebSocket endpoint</dt>
                        <dd class="endpoint-value"><code>{{WS_URL}}</code><button class="copy-btn" type="button" data-copy aria-label="Copy WebSocket endpoint">Copy</button></dd>
                    </div>
                </dl>
                <ul class="client-list" aria-label="Supported client paths">
                    <li><span class="client-name"><img class="panel-logo" src="/showcase/bitchord-icon.webp" alt="" width="18" height="18" loading="lazy">BitChord</span><span class="client-path">/api/parties</span></li>
                    <li><span class="client-name"><img class="panel-logo" src="/showcase/mochy-logo.svg" alt="" width="18" height="18" loading="lazy">Mochy Music</span><span class="client-path">/l2g/rooms</span></li>
                    <li><span class="client-name"><img class="panel-logo" src="/showcase/metrolist-icon.png" alt="" width="18" height="18" loading="lazy">Metrolist</span><span class="client-path">/ws</span></li>
                </ul>
                <div class="panel-stats">
                    <div class="panel-stat"><strong>{{PARTIES}}</strong><span>live rooms</span></div>
                    <div class="panel-stat"><strong>{{MEMBERS}}</strong><span>listeners connected</span></div>
                </div>
            </aside>
        </div>
    </section>

    <section class="clients" id="connect" aria-labelledby="connect-title">
        <div class="wrap">
            <div class="section-head">
                <h2 id="connect-title">Connect a client</h2>
                <p>Point every app at the same server address. Room codes are six digits; Metrolist accepts the same room with a trailing 00.</p>
            </div>
            <div class="client-grid">
                <article class="client-card">
                    <div class="client-head">
                        <img class="client-logo" src="/showcase/bitchord-icon.webp" alt="BitChord logo" width="32" height="32" loading="lazy">
                        <h3>BitChord</h3>
                    </div>
                    <span class="client-kind">JSON + REST</span>
                    <div class="endpoint">
                        <span class="endpoint-label">Server address</span>
                        <code class="endpoint-url">{{ORIGIN}}</code>
                    </div>
                    <p>Create or join a room with the six-digit code. Invite links open BitChord directly when the app is installed.</p>
                </article>
                <article class="client-card">
                    <div class="client-head">
                        <img class="client-logo" src="/showcase/mochy-logo.svg" alt="Mochy Music logo" width="32" height="32" loading="lazy">
                        <h3>Mochy Music</h3>
                    </div>
                    <span class="client-kind">JSON + REST</span>
                    <div class="endpoint">
                        <span class="endpoint-label">Server address</span>
                        <code class="endpoint-url">{{ORIGIN}}</code>
                    </div>
                    <p>Add this address in Mochy. The app appends <code>/l2g</code> itself and joins the same six-digit room code.</p>
                </article>
                <article class="client-card">
                    <div class="client-head">
                        <img class="client-logo" src="/showcase/metrolist-icon.png" alt="Metrolist logo" width="32" height="32" loading="lazy">
                        <h3>Metrolist</h3>
                    </div>
                    <span class="client-kind">Protobuf</span>
                    <div class="endpoint">
                        <span class="endpoint-label">WebSocket URL</span>
                        <code class="endpoint-url">{{WS_URL}}</code>
                    </div>
                    <p>Use <code>wss://</code> with the <code>/ws</code> path. Enter the six-digit room code followed by <code>00</code>, such as <code>12345600</code>.</p>
                </article>
            </div>
        </div>
    </section>
</main>

<footer class="site-footer">
    <div class="wrap footer-inner">
        <span class="footer-brand">
            <svg class="brand-mark" viewBox="0 0 400 400" fill="none" stroke="currentColor" stroke-width="44" aria-hidden="true" focusable="false"><rect x="80" y="80" width="170" height="170" rx="60"/><rect x="150" y="150" width="170" height="170" rx="60"/></svg>
            <span>Unified JAM Server</span>
        </span>
        <span class="footer-links">
            <a href="/healthz">Health check</a>
            <a href="/api/time">Server time</a>
        </span>
    </div>
</footer>

<script>
    (function () {
        var form = document.getElementById('joinForm');
        var input = document.getElementById('code');
        var error = document.getElementById('codeError');

        function clearError() {
            error.textContent = '';
            input.removeAttribute('aria-invalid');
        }

        input.addEventListener('input', function () {
            input.value = input.value.replace(/\D/g, '').slice(0, 8);
            clearError();
        });

        form.addEventListener('submit', function (event) {
            event.preventDefault();
            var code = input.value.replace(/\D/g, '');
            if (code.length === 8 && code.slice(6) === '00') {
                code = code.slice(0, 6);
            }
            if (!/^\d{6}$/.test(code)) {
                input.setAttribute('aria-invalid', 'true');
                error.textContent = 'Enter a six-digit room code, or an eight-digit Metrolist code ending in 00.';
                input.focus();
                return;
            }
            window.location.href = '/invite/' + code;
        });
    })();
    (function () {
        function copyText(text, done) {
            function fallback() {
                var area = document.createElement('textarea');
                area.value = text;
                area.setAttribute('readonly', '');
                area.style.position = 'fixed';
                area.style.opacity = '0';
                document.body.appendChild(area);
                area.select();
                try { document.execCommand('copy'); } catch (err) {}
                document.body.removeChild(area);
                done();
            }
            if (navigator.clipboard && navigator.clipboard.writeText) {
                navigator.clipboard.writeText(text).then(done, fallback);
            } else {
                fallback();
            }
        }
        document.querySelectorAll('[data-copy]').forEach(function (btn) {
            btn.addEventListener('click', function () {
                var row = btn.closest('.endpoint-row');
                var code = row ? row.querySelector('code') : null;
                var text = code ? code.textContent : '';
                if (!text) { return; }
                copyText(text, function () {
                    var original = btn.getAttribute('data-label') || btn.textContent;
                    btn.setAttribute('data-label', original);
                    btn.textContent = 'Copied';
                    setTimeout(function () { btn.textContent = original; }, 1500);
                });
            });
        });
    })();
</script>
</body>
</html>"##;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn display_origin_upgrades_public_http_to_https() {
        assert_eq!(
            display_origin("http://unified-jam.env.pm"),
            "https://unified-jam.env.pm"
        );
        assert_eq!(
            display_origin("https://unified-jam.env.pm"),
            "https://unified-jam.env.pm"
        );
        assert_eq!(
            display_origin("http://localhost:8000"),
            "http://localhost:8000"
        );
        assert_eq!(
            display_origin("http://127.0.0.1:8000"),
            "http://127.0.0.1:8000"
        );
        assert_eq!(
            display_origin("http://192.168.1.20:8000"),
            "http://192.168.1.20:8000"
        );
        assert_eq!(
            websocket_url(&display_origin("http://unified-jam.env.pm")),
            "wss://unified-jam.env.pm/ws"
        );
    }

    #[test]
    fn websocket_url_matches_origin_scheme() {
        assert_eq!(
            websocket_url("https://jam.example.com"),
            "wss://jam.example.com/ws"
        );
        assert_eq!(
            websocket_url("http://localhost:8000"),
            "ws://localhost:8000/ws"
        );
    }

    #[test]
    fn browser_accept_header_selects_html() {
        let mut headers = HeaderMap::new();
        assert!(!wants_html(&headers));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, */*;q=0.8"),
        );
        assert!(!wants_html(&headers));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static(
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            ),
        );
        assert!(wants_html(&headers));
    }
}
