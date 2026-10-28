//! The web invite landing page.
//!
//! `bitchord://party/CODE?server=ORIGIN` is the canonical deep link, and the
//! Android intent URI is the same target wrapped for Chrome. Both carry the
//! server origin so a guest's app knows which host issued the code.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{
    header::{CONTENT_TYPE, HOST},
    HeaderMap, StatusCode,
};
use axum::response::{IntoResponse, Response};

use crate::app::AppState;
use crate::codes;

pub async fn handler(
    State(state): State<Arc<AppState>>,
    Path(raw_code): Path<String>,
    headers: HeaderMap,
) -> Response {
    let origin = request_origin(&headers, &state.config);
    let code = codes::normalise(&raw_code);

    if code.len() != codes::CODE_LENGTH {
        let body = INACTIVE_TEMPLATE.replace("{{CODE}}", &escape_html(&raw_code));
        return html(StatusCode::BAD_REQUEST, body);
    }

    let Some(party) = state.store.get(&code) else {
        let body = INACTIVE_TEMPLATE.replace("{{CODE}}", &escape_html(&code));
        return html(StatusCode::NOT_FOUND, body);
    };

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
        format!(
            r#"<div class="now-playing">🎵 {} - {}</div>"#,
            escape_html(&title),
            escape_html(&artist)
        )
    };

    let body = ACTIVE_TEMPLATE
        .replace("{{CODE}}", &escape_html(&code))
        .replace("{{MEMBER_COUNT}}", &member_count.to_string())
        .replace("{{NOW_PLAYING}}", &now_playing)
        .replace("{{INTENT_URI}}", &escape_html(&intent))
        .replace("{{INTENT_JS}}", &js_string(&intent))
        .replace("{{DEEP_LINK_JS}}", &js_string(&deep_link));

    html(StatusCode::OK, body)
}

fn html(status: StatusCode, body: String) -> Response {
    (status, [(CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

/// An explicit public origin wins; otherwise infer from the request. Behind a
/// trusted proxy the first `X-Forwarded-Proto` decides http/https.
fn request_origin(headers: &HeaderMap, config: &crate::config::Config) -> String {
    if let Some(origin) = &config.public_origin {
        return origin.clone();
    }
    let mut proto = "http";
    if config.trust_proxy {
        if let Some(value) = headers
            .get("x-forwarded-proto")
            .and_then(|value| value.to_str().ok())
        {
            let first = value.split(',').next().unwrap_or("").trim();
            if !first.is_empty() {
                proto = first;
            }
        }
    }
    let host = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .unwrap_or("localhost");
    format!("{proto}://{host}")
}

/// `url.QueryEscape` equivalent for the server origin.
fn form_encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// A quoted JavaScript string literal.
fn js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

const ACTIVE_TEMPLATE: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="UTF-8">
    <meta name="viewport" content="width=device-width, initial-scale=1.0">
    <title>BitChord Listen Together - Party {{CODE}}</title>
    <style>
        * { box-sizing: border-box; margin: 0; padding: 0; }
        body {
            background-color: #0b0b0e;
            color: #f3f3f7;
            font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif;
            min-height: 100vh;
            display: flex;
            align-items: center;
            justify-content: center;
            padding: 24px;
        }
        .container {
            background: rgba(22, 22, 30, 0.85);
            backdrop-filter: blur(24px);
            -webkit-backdrop-filter: blur(24px);
            border: 1px solid rgba(255, 255, 255, 0.08);
            border-radius: 28px;
            max-width: 440px;
            width: 100%;
            padding: 36px 28px;
            text-align: center;
            box-shadow: 0 20px 50px rgba(0, 0, 0, 0.5), 0 0 40px rgba(124, 77, 255, 0.1);
        }
        .badge {
            display: inline-flex;
            align-items: center;
            gap: 6px;
            background: rgba(124, 77, 255, 0.15);
            color: #b388ff;
            font-size: 13px;
            font-weight: 600;
            padding: 6px 14px;
            border-radius: 9999px;
            margin-bottom: 20px;
            letter-spacing: 0.5px;
        }
        .badge-dot {
            width: 8px;
            height: 8px;
            background: #00e676;
            border-radius: 50%;
            box-shadow: 0 0 8px #00e676;
        }
        .badge-dot.offline {
            background: #ff5252;
            box-shadow: 0 0 8px #ff5252;
        }
        h1 {
            font-size: 24px;
            font-weight: 700;
            margin-bottom: 8px;
            letter-spacing: -0.5px;
        }
        .subtitle {
            color: #9e9ea7;
            font-size: 15px;
            line-height: 1.5;
            margin-bottom: 28px;
        }
        .code-box {
            background: rgba(255, 255, 255, 0.04);
            border: 1px solid rgba(255, 255, 255, 0.1);
            border-radius: 18px;
            padding: 16px 20px;
            margin-bottom: 28px;
        }
        .code-label {
            font-size: 12px;
            color: #71717a;
            text-transform: uppercase;
            letter-spacing: 1.5px;
            margin-bottom: 6px;
        }
        .code-val {
            font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
            font-size: 32px;
            font-weight: 800;
            letter-spacing: 6px;
            color: #ffffff;
        }
        .now-playing {
            font-size: 14px;
            color: #d1d1d6;
            margin-top: 10px;
            overflow: hidden;
            text-overflow: ellipsis;
            white-space: nowrap;
        }
        .btn {
            display: block;
            width: 100%;
            padding: 16px 24px;
            background: linear-gradient(135deg, #7c4dff 0%, #3d5afe 100%);
            color: #ffffff;
            font-size: 16px;
            font-weight: 600;
            text-decoration: none;
            border-radius: 16px;
            border: none;
            cursor: pointer;
            transition: transform 0.15s ease, opacity 0.15s ease;
            box-shadow: 0 8px 24px rgba(124, 77, 255, 0.35);
        }
        .btn:hover {
            transform: translateY(-1px);
            opacity: 0.95;
        }
        .btn:active {
            transform: scale(0.98);
        }
        .footer-note {
            margin-top: 24px;
            font-size: 13px;
            color: #71717a;
            line-height: 1.5;
        }
        .footer-note a {
            color: #b388ff;
            text-decoration: none;
        }
        .footer-note a:hover {
            text-decoration: underline;
        }
    </style>
</head>
<body>
    <div class="container">
        <div class="badge">
            <span class="badge-dot"></span>
            <span>Listen Together • {{MEMBER_COUNT}} in party</span>
        </div>
        <h1>Join the Music Party</h1>
        <p class="subtitle">Opening BitChord to sync playback in real time.</p>
        <div class="code-box">
            <div class="code-label">Party Code</div>
            <div class="code-val">{{CODE}}</div>
            {{NOW_PLAYING}}
        </div>
        <a id="joinBtn" href="{{INTENT_URI}}" class="btn">Join Party in BitChord</a>
        <p class="footer-note">
            Didn’t open automatically? Tap the button above.<br>
            Don't have BitChord yet? <a href="https://github.com/kushagrasinghx/BitChord/releases" target="_blank" rel="noopener">Download it here</a>.
        </p>
        <script>
            var intentUri = {{INTENT_JS}};
            var deepLink = {{DEEP_LINK_JS}};
            function launch() {
                if (/Android/i.test(navigator.userAgent)) {
                    window.location.href = intentUri;
                } else {
                    window.location.href = deepLink;
                }
            }
            setTimeout(launch, 100);
        </script>
    </div>
</body>
</html>"#;

const INACTIVE_TEMPLATE: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="UTF-8">
    <meta name="viewport" content="width=device-width, initial-scale=1.0">
    <title>BitChord Listen Together - Party {{CODE}}</title>
    <style>
        * { box-sizing: border-box; margin: 0; padding: 0; }
        body {
            background-color: #0b0b0e;
            color: #f3f3f7;
            font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif;
            min-height: 100vh;
            display: flex;
            align-items: center;
            justify-content: center;
            padding: 24px;
        }
        .container {
            background: rgba(22, 22, 30, 0.85);
            backdrop-filter: blur(24px);
            -webkit-backdrop-filter: blur(24px);
            border: 1px solid rgba(255, 255, 255, 0.08);
            border-radius: 28px;
            max-width: 440px;
            width: 100%;
            padding: 36px 28px;
            text-align: center;
            box-shadow: 0 20px 50px rgba(0, 0, 0, 0.5), 0 0 40px rgba(124, 77, 255, 0.1);
        }
        .badge {
            display: inline-flex;
            align-items: center;
            gap: 6px;
            background: rgba(124, 77, 255, 0.15);
            color: #b388ff;
            font-size: 13px;
            font-weight: 600;
            padding: 6px 14px;
            border-radius: 9999px;
            margin-bottom: 20px;
            letter-spacing: 0.5px;
        }
        .badge-dot.offline {
            width: 8px;
            height: 8px;
            background: #ff5252;
            border-radius: 50%;
            box-shadow: 0 0 8px #ff5252;
        }
        h1 {
            font-size: 24px;
            font-weight: 700;
            margin-bottom: 8px;
            letter-spacing: -0.5px;
        }
        .subtitle {
            color: #9e9ea7;
            font-size: 15px;
            line-height: 1.5;
            margin-bottom: 28px;
        }
        .code-box {
            background: rgba(255, 255, 255, 0.04);
            border: 1px solid rgba(255, 255, 255, 0.1);
            border-radius: 18px;
            padding: 16px 20px;
            margin-bottom: 28px;
        }
        .code-label {
            font-size: 12px;
            color: #71717a;
            text-transform: uppercase;
            letter-spacing: 1.5px;
            margin-bottom: 6px;
        }
        .code-val {
            font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
            font-size: 32px;
            font-weight: 800;
            letter-spacing: 6px;
            color: #ffffff;
        }
        .footer-note {
            margin-top: 24px;
            font-size: 13px;
            color: #71717a;
            line-height: 1.5;
        }
    </style>
</head>
<body>
    <div class="container">
        <div class="badge">
            <span class="badge-dot offline"></span>
            <span>Party Inactive</span>
        </div>
        <h1>Party Not Found</h1>
        <p class="subtitle">This party code has expired or does not exist on this server.</p>
        <div class="code-box">
            <div class="code-label">Party Code</div>
            <div class="code-val" style="color: #a1a1aa;">{{CODE}}</div>
        </div>
        <p class="footer-note">
            Please ask the host for a new invite link or check your server configuration.
        </p>
    </div>
</body>
</html>"#;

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

    #[test]
    fn escaping_blocks_markup() {
        assert_eq!(escape_html(r#"<b>&"'"#), "&lt;b&gt;&amp;&quot;&#39;");
    }
}
