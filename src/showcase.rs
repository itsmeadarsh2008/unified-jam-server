//! Static browser assets embedded in the binary: the Koi Pond scene, its
//! script, and the two paintings it is built from.
//!
//! They live under `public/showcase/` so the paths match the scene's own
//! `/showcase/...` references, and are compiled in so deployment stays a
//! single self-contained executable.

use axum::http::{
    header::{CACHE_CONTROL, CONTENT_TYPE},
    StatusCode,
};
use axum::response::{IntoResponse, Response};

pub const KOI_SCRIPT: &str = include_str!("../public/showcase/koi-pond.js");
pub const KOI_WIDE: &[u8] = include_bytes!("../public/showcase/koi-wide.avif");
pub const KOI_TALL: &[u8] = include_bytes!("../public/showcase/koi-tall.avif");
pub const BITCHORD_ICON: &[u8] = include_bytes!("../public/showcase/bitchord-icon.webp");
pub const MOCHY_LOGO: &str = include_str!("../public/showcase/mochy-logo.svg");
pub const METROLIST_ICON: &[u8] = include_bytes!("../public/showcase/metrolist-icon.png");

fn asset(content_type: &'static str, body: axum::body::Body) -> Response {
    (
        StatusCode::OK,
        [
            (CONTENT_TYPE, content_type),
            (CACHE_CONTROL, "public, max-age=86400"),
        ],
        body,
    )
        .into_response()
}

pub async fn koi_script() -> Response {
    asset("text/javascript; charset=utf-8", KOI_SCRIPT.into())
}

pub async fn koi_wide() -> Response {
    asset(
        "image/avif",
        axum::body::Bytes::from_static(KOI_WIDE).into(),
    )
}

pub async fn koi_tall() -> Response {
    asset(
        "image/avif",
        axum::body::Bytes::from_static(KOI_TALL).into(),
    )
}

pub async fn bitchord_icon() -> Response {
    asset(
        "image/webp",
        axum::body::Bytes::from_static(BITCHORD_ICON).into(),
    )
}

pub async fn mochy_logo() -> Response {
    asset("image/svg+xml; charset=utf-8", MOCHY_LOGO.into())
}

pub async fn metrolist_icon() -> Response {
    asset(
        "image/png",
        axum::body::Bytes::from_static(METROLIST_ICON).into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pond_stays_off_touch_devices() {
        assert!(KOI_SCRIPT.contains("pointer: coarse"));
    }
}
