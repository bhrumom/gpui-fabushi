//! Standalone AT Protocol Personal Data Server binary (`atproto_pds`).

use std::net::SocketAddr;

use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use atproto_pds::{PdsConfig, PdsService};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,atproto_pds=debug")),
        )
        .init();

    let config = PdsConfig::from_env()?;
    let addr = SocketAddr::from(([0, 0, 0, 0], config.port));
    let hostname = config.hostname.clone();
    let service_did = config.service_did.clone();

    let service = PdsService::new(config)?;
    let router = service.router();

    let listener = TcpListener::bind(addr).await?;
    tracing::info!(
        %addr,
        %hostname,
        %service_did,
        "atproto_pds listening for XRPC and firehose traffic"
    );

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    tracing::info!("atproto_pds shut down cleanly");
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
