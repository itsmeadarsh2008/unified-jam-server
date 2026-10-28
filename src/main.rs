//! Binary entry point.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::serve::ListenerExt;
use unified_jam_server::app::{self, AppState};
use unified_jam_server::clock;
use unified_jam_server::config::Config;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    // Read the wall clock once before serving; every anchor after this is
    // derived from a monotonic instant.
    clock::init();

    let config = Config::from_env();
    let port = config.port;
    let state: Arc<AppState> = AppState::new(config);
    app::spawn_background_tasks(state.clone());

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    tracing::info!(
        address = %listener.local_addr()?,
        "BitChord Listen Together (Rust) starting"
    );

    // `tap_io` runs before the first byte is read, so TCP_NODELAY applies to
    // the WebSocket handshake and every frame after it.
    let listener = listener.tap_io(app::tune_stream);

    axum::serve(
        listener,
        app::router(state.clone()).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal(state.clone()))
    .await?;

    tracing::info!("shutdown complete");
    Ok(())
}

/// Resolves once SIGINT or SIGTERM arrives, then tells every live socket to
/// finish so `with_graceful_shutdown` is not left waiting on WebSockets that
/// would otherwise stay open forever.
async fn shutdown_signal(state: Arc<AppState>) {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::warn!(%err, "failed to install Ctrl-C handler");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::warn!(%err, "failed to install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    tracing::info!("shutdown signal received");
    state.hub.close_all();
}
