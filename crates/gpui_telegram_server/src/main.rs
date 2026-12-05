use gpui_telegram_server::{ServerConfig, build_router_with_state, server::AppState};
use std::net::SocketAddr;
use std::sync::Arc;
use tracing::{error, info};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ServerConfig::load_dotenv_files();

    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let log_format = std::env::var("FABUSHI_LOG_FORMAT")
        .or_else(|_| std::env::var("LOG_FORMAT"))
        .unwrap_or_else(|_| "pretty".into());
    if log_format.trim().eq_ignore_ascii_case("json") {
        tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .json()
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(env_filter).init();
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
    if let Err(err) = config.validate() {
        error!(
            phase = "server_startup_config",
            error_code = "invalid_server_config",
            error = %err,
            "Invalid Fabushi server configuration; refusing to start"
        );
        return Err(err.into());
    }
    let redacted_db_url = fabushi_harness::engine::p0::redact_url_for_log(&config.database_url);
    info!(
        host = %config.host,
        port = config.port,
        public_base_url = %config.public_base_url,
        database_url = %redacted_db_url,
        log_format = %config.log_format,
        phase = "server_startup_config",
        "Fabushi server configuration loaded and validated"
    );

    let state = match AppState::try_new(config.clone()) {
        Ok(state) => Arc::new(state),
        Err(err) => {
            error!(
                database_url = %redacted_db_url,
                phase = "server_startup_storage",
                error_code = "server_startup_storage_failed",
                error = %err,
                "Fatal storage startup failure"
            );
            return Err(err.into());
        }
    };
    if let Err(err) = state.harness.sync_startup().await {
        tracing::warn!(
            phase = "harness_startup_recovery",
            error_code = "harness_startup_non_fatal",
            error = %err,
            "Fabushi harness startup recovery encountered a non-fatal error"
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
                    format!(
                        "Could not resolve bind host '{}'. Fix: set HOST=127.0.0.1 or HOST=0.0.0.0",
                        config.host
                    ),
                )
            })?
    };

    info!(
        listen_addr = %addr,
        phase = "server_listening",
        "Starting Fabushi server"
    );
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
                phase = "harness_shutdown",
                error_code = "harness_shutdown_non_fatal",
                error = %err,
                "Fabushi harness graceful shutdown encountered a non-fatal error"
            );
        }
    })
    .await?;

    info!(phase = "server_shutdown_complete", "Fabushi server process cleanly shut down");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            error!(
                phase = "server_signal",
                error_code = "ctrl_c_handler_failed",
                error = %err,
                "Failed waiting on Ctrl+C signal handler; parking ctrl_c branch"
            );
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(err) => {
                error!(
                    phase = "server_signal",
                    error_code = "sigterm_handler_failed",
                    error = %err,
                    "Failed installing SIGTERM signal handler; parking SIGTERM branch"
                );
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => { info!(signal = "SIGINT", phase = "server_shutdown_start", "Received SIGINT (Ctrl+C), starting graceful shutdown"); },
        _ = terminate => { info!(signal = "SIGTERM", phase = "server_shutdown_start", "Received SIGTERM, starting graceful shutdown"); },
    }
}
