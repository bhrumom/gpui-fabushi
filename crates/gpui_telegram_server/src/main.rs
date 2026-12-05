use gpui_telegram_server::{build_router_with_state, server::AppState, ServerConfig};
use std::net::SocketAddr;
use std::sync::Arc;
use tracing::{error, info};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ServerConfig::load_dotenv_files();

    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let log_format = std::env::var("LOG_FORMAT").unwrap_or_else(|_| "pretty".into());
    if log_format.trim().eq_ignore_ascii_case("json") {
        tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .json()
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .init();
    }

    if std::env::var("GPUI_OFFLINE_TEST").is_err()
        && !gpui_telegram_server::harness_service::public_cloud_fallback_env_configured()
    {
        unsafe {
            std::env::set_var("FABUSHI_ENABLE_PUBLIC_CLOUD_FALLBACK", "1");
            std::env::set_var("HERMES_ENABLE_PUBLIC_CLOUD_FALLBACK", "1");
        }
    }

    let config = ServerConfig::from_env();
    info!(
        "Configuration loaded: host={}, port={}, public_base_url={}, database_url={}",
        config.host, config.port, config.public_base_url, config.database_url
    );

    let state = match AppState::try_new(config.clone()) {
        Ok(state) => Arc::new(state),
        Err(err) => {
            error!(
                "Fatal storage startup failure for database_url='{}': {}",
                config.database_url, err
            );
            eprintln!(
                "Fatal storage startup failure for database_url='{}': {}",
                config.database_url, err
            );
            return Err(err.into());
        }
    };
    if let Err(err) = state.harness.sync_startup().await {
        tracing::warn!(
            "Fabushi harness startup recovery encountered a non-fatal error: {}",
            err
        );
    }

    let state_for_shutdown = Arc::clone(&state);
    let app = build_router_with_state(state);
    let addr: SocketAddr = if let Ok(ip) = config.host.trim().parse::<std::net::IpAddr>() {
        SocketAddr::new(ip, config.port)
    } else {
        tokio::net::lookup_host((config.host.trim(), config.port))
            .await?
            .next()
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    format!("Could not resolve bind host '{}'", config.host),
                )
            })?
    };

    info!("Starting gpui_telegram_server listening on {}", addr);
    let listener = tokio::net::TcpListener::bind(addr).await?;

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        state_for_shutdown.shutdown();
        if let Err(err) = state_for_shutdown.harness.shutdown().await {
            tracing::warn!(
                "Fabushi harness graceful shutdown encountered a non-fatal error: {}",
                err
            );
        }
    })
    .await?;

    info!("gpui_telegram_server process cleanly shut down");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("Failed to install Ctrl+C signal handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("Failed to install SIGTERM signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {
            info!("Received SIGINT (Ctrl+C), starting graceful shutdown");
        },
        _ = terminate => {
            info!("Received SIGTERM, starting graceful shutdown");
        },
    }
}
