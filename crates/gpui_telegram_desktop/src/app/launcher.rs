use crate::theme::TelegramAssetSource;
use crate::views::AppShell;
use crate::views::app_shell::account_isolation::AccountStorageLayout;
use gpui::*;
use gpui_telegram_client::{
    AccountScopeKey, ClientConfig, TelegramClient, ensure_rustls_crypto_provider,
};
use std::sync::Arc;

fn should_enable_macos_window_vibrancy() -> bool {
    std::env::var("FABUSHI_WINDOW_VIBRANCY")
        .ok()
        .map(|value| {
            let trimmed = value.trim();
            trimmed == "1"
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("yes")
                || trimmed.eq_ignore_ascii_case("on")
        })
        .unwrap_or(false)
}

/// Launches the Fabushi GPUI desktop application (including desktop `--version`, `--help`,
/// and `--probe-macos-permissions` flags).
pub fn run_desktop_gui() {
    let args: Vec<String> = std::env::args().collect();
    if args
        .iter()
        .any(|a| a == "--version" || a == "-V" || a == "-v")
    {
        println!("Fabushi Desktop v{}", env!("CARGO_PKG_VERSION"));
        println!("gpui_telegram_desktop {}", env!("CARGO_PKG_VERSION"));
        std::process::exit(0);
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("Fabushi Desktop Client");
        println!("Version: {}", env!("CARGO_PKG_VERSION"));
        println!();
        println!("USAGE:");
        println!("    gpui_telegram_desktop [OPTIONS]");
        println!("    fabushi <COMMAND> [ARGS...]");
        println!();
        println!("OPTIONS:");
        println!("    -s, --server-url <URL>    Set the remote server URL");
        println!("    --fabushi-cli <ARGS...>   Run the unified Fabushi CLI");
        println!("    -h, --help                Print help information");
        println!("    -V, --version             Print version information");
        std::process::exit(0);
    }
    if args.iter().any(|a| a == "--probe-macos-permissions") {
        let screen_preflight =
            fabushi_remote_engine::macos_permissions::preflight_screen_capture_access();
        let accessibility = fabushi_remote_engine::macos_permissions::is_accessibility_trusted();
        println!(
            "{{\"screen_preflight\":{},\"accessibility\":{}}}",
            screen_preflight, accessibility
        );
        std::process::exit(0);
    }

    // Side-by-side Beta isolation: keep `~/.fabushi-beta` completely separate from Stable's
    // `~/.fabushi` (SQLite harness DB, installed `.fapp`s, cache) before spawning any threads.
    if ClientConfig::is_prerelease_build()
        && std::env::var_os("FABUSHI_CONFIG_DIR").is_none()
        && std::env::var_os("FABUSHI_HOME").is_none()
    {
        if let Some(home) = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|v| !v.is_empty())
        {
            let beta_dir = std::path::PathBuf::from(home).join(".fabushi-beta");
            // SAFETY: Called once on the main thread before Tokio/GPUI worker threads start.
            unsafe {
                std::env::set_var("FABUSHI_CONFIG_DIR", &beta_dir);
            }
        }
    }

    ensure_rustls_crypto_provider();
    // Pre-warm the user's login-shell PATH & CLI env cache asynchronously (zero UI startup delay)
    // so Finder/Dock-launched macOS/Linux/Windows desktop sessions immediately find `gcloud`,
    // `gh`, Homebrew, and local developer CLIs on the first bot turn or MCP launch.
    gpui_telegram_core::shell_env::warm_login_shell_env_background();
    fabushi_harness::gateway::set_shell_env_proxy_resolver(Some(|| {
        fabushi_harness::gateway::parse_proxy_config_from_lookup(|name| {
            gpui_telegram_core::shell_env::resolve_env_var(name)
        })
    }));
    // Desktop hosts commonly run Clash/Mihomo/Surge/sing-box TUN Fake-IP (198.18.0.0/15);
    // tolerate Fake-IP answers strictly for validated multi-label public domains while keeping
    // loopback, RFC 1918 LAN, CGNAT, link-local/IMDS, ULA, and literal IP URLs unconditionally blocked.
    fabushi_harness::set_desktop_tun_fake_ip_allowed(true);

    let config = ClientConfig::resolve();
    println!(
        "[Fabushi] Resolved Server URL: {} (Source: {:?})",
        config.server_url, config.config_source
    );

    let app_root_dir = ClientConfig::get_app_dir();
    let storage_layout = AccountStorageLayout::new(&app_root_dir);
    let client =
        if let Some(active_session) = storage_layout.load_active_session(&config.server_url) {
            let scope = AccountScopeKey::new(&config.server_url, active_session.user_id);
            let account_dir = storage_layout.prepare_account_dir(&scope);
            Arc::new(
                TelegramClient::open_with_dir(config.clone(), account_dir)
                    .unwrap_or_else(|_| TelegramClient::new(config)),
            )
        } else {
            Arc::new(TelegramClient::new(config))
        };
    let _tokio_guard = client.runtime().enter();

    Application::new()
        .with_assets(TelegramAssetSource::new())
        .run(move |cx: &mut App| {
            cx.activate(true);
            let bounds = Bounds::centered(None, size(px(1280.0), px(820.0)), cx);
            let app_client = client.clone();
            let root_dir = app_root_dir.clone();

            let titlebar = if cfg!(target_os = "macos") {
                Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(16.0), px(18.0))),
                })
            } else {
                Some(TitlebarOptions {
                    title: Some(SharedString::from(if cfg!(target_os = "windows") {
                        if ClientConfig::is_prerelease_build() {
                            "Fabushi Beta"
                        } else {
                            "Fabushi"
                        }
                    } else {
                        ""
                    })),
                    ..Default::default()
                })
            };
            let window_background =
                if cfg!(target_os = "macos") && should_enable_macos_window_vibrancy() {
                    WindowBackgroundAppearance::Blurred
                } else {
                    WindowBackgroundAppearance::Opaque
                };

            let mut shell_weak: Option<WeakEntity<AppShell>> = None;
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar,
                    window_background,
                    focus: true,
                    show: true,
                    window_min_size: Some(size(px(800.0), px(560.0))),
                    ..Default::default()
                },
                |window, cx| {
                    window.activate_window();
                    let shell =
                        cx.new(|cx| AppShell::new_with_app_dir(root_dir.clone(), app_client, cx));
                    let weak_for_close = shell.downgrade();
                    shell_weak = Some(shell.downgrade());
                    window.on_window_should_close(cx, move |_window, app| {
                        let _ = weak_for_close.update(app, |shell, cx| {
                            shell.flush_persisted_chat_state_before_exit(cx);
                        });
                        true
                    });
                    shell
                },
            )
            .expect("Failed to open main window");
            if let Some(weak_for_quit) = shell_weak {
                cx.on_app_quit(move |app| {
                    let _ = weak_for_quit.update(app, |shell, cx| {
                        shell.flush_persisted_chat_state_before_exit(cx);
                    });
                    async {}
                })
                .detach();
            }
            cx.activate(true);
        });
}
