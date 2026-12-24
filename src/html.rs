//! Small HTML helpers shared by the onboarding homepage and invite pages.

use axum::http::{
    header::{CONTENT_TYPE, HOST},
    HeaderMap, StatusCode,
};
use axum::response::{IntoResponse, Response};

pub(crate) fn response(status: StatusCode, body: String) -> Response {
    (status, [(CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

/// An explicit public origin wins; otherwise infer from the request. Behind a
/// trusted proxy the first `X-Forwarded-Proto` decides http/https.
pub(crate) fn request_origin(headers: &HeaderMap, config: &crate::config::Config) -> String {
    if let Some(origin) = &config.public_origin {
        return origin.trim_end_matches('/').to_string();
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

pub(crate) fn escape_html(value: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_blocks_markup() {
        assert_eq!(escape_html(r#"<b>&"'"#), "&lt;b&gt;&amp;&quot;&#39;");
    }
}
