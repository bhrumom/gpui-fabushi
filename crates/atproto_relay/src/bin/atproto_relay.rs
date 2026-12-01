//! Standalone AT Protocol Relay + Jetstream WebSocket server binary (`atproto_relay`).

use std::net::SocketAddr;

use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use atproto_relay::{RelayConfig, RelayService};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,atproto_relay=debug")),
        )
        .init();

    let config = RelayConfig::from_env()?;
    let addr = SocketAddr::from(([0, 0, 0, 0], config.port));
    let hostname = config.hostname.clone();

    let service = RelayService::new(config)?;
    let router = service.router();

    let listener = TcpListener::bind(addr).await?;
    tracing::info!(
        %addr,
        %hostname,
        "atproto_relay listening for Sync 1.1 firehose and Jetstream traffic"
    );

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    service.shutdown();
    tracing::info!("atproto_relay shut down cleanly");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sigterm.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}
