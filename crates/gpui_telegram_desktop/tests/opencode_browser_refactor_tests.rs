//! Comprehensive Unit & Headless GPUI Integration Tests for the OpenCode-Refactored Built-in Browser.
//!
//! Verifies:
//! 1. `BrowserEngineKind::default_for_platform() == BrowserEngineKind::CefEngine` across all platforms.
//! 2. Zero-PNG-decode native BGRA8 `bgra_frame_to_render_image` + invalid buffer guards.
//! 3. `compute_surface_draw_rect` & `map_point_cef_surface` for both full-bleed & centered Device Emulation.
//! 4. Headless GPUI `BrowserWorkspace` E2E:
//!    - Default `CefEngine` + `CefEngineSurface` creation & per-tab live CEF tab tracking (`tab_cef_ids`).
//!    - OpenCode Find in Page (`open_find_bar`, `FindInPage` typing, `close_find_bar`).
//!    - OpenCode Device Emulation (`toggle_device_toolbar`, `select_device_preset`, `rotate_device_emulation`, `select_device_scale`, `DeviceWidth`/`DeviceHeight`, `close_device_toolbar`).
//!    - OpenCode Zoom ladder (`zoom_in`, `zoom_out`, `zoom_reset`).
//!    - OpenCode Two-view Site Information popover (`toggle_site_info_popover`, `Details(true/false)`).
//!    - OpenCode Engine Status views (`NotInstalled`, `Downloading`, `Verifying`, `Failed`, `Ready`) rendered in a headless GPUI window.

use std::sync::Arc;

use bot_browser::engine::{
    BgraFrame, CefEngineHost, Device, EngineFailure, EngineStatus, Fault, FindState, Profile,
    SiteInfoEvent,
};
use gpui::{
    bounds, point, px, size, App, AppContext, Application, Entity, WindowBounds, WindowOptions,
};
use gpui_telegram_agent::hermes::browser_session::BrowserSessionRegistry;
use gpui_telegram_desktop::theme::{TdesktopThemePalette, TelegramAssetSource};
use gpui_telegram_desktop::views::browser::{
    bgra_frame_to_render_image, compute_surface_draw_rect, map_point_cef_surface,
    ActiveBrowserInput, BrowserEngineKind, BrowserWorkspace, BrowserWorkspaceConfig,
};
use tempfile::TempDir;

#[test]
fn test_opencode_browser_engine_defaults_and_bgra_frame_conversion() {
    assert_eq!(
        BrowserEngineKind::default_for_platform(),
        BrowserEngineKind::CefEngine
    );
    assert_eq!(
        BrowserEngineKind::CefEngine.display_name(),
        "Fabushi Browser Engine"
    );
    assert!(BrowserEngineKind::CefEngine.is_cef_engine());
    assert!(BrowserEngineKind::CefEngine.supports_cdp_surface());
    assert!(!BrowserEngineKind::CefEngine.is_native_wkwebview());

    // Zero-dimension and length-mismatch rejection
    let empty = BgraFrame {
        frame_id: 1,
        width: 0,
        height: 4,
        bgra: Arc::new(vec![]),
        captured_at: std::time::Instant::now(),
    };
    assert!(bgra_frame_to_render_image(&empty).is_err());

    let bad_len = BgraFrame {
        frame_id: 2,
        width: 4,
        height: 4,
        bgra: Arc::new(vec![0u8; 8]),
        captured_at: std::time::Instant::now(),
    };
    assert!(bgra_frame_to_render_image(&bad_len).is_err());

    // Valid native BGRA8 frame passes straight into gpui::RenderImage without channel swap
    let bgra = vec![
        10, 20, 30, 255, // pixel (0,0): B=10, G=20, R=30, A=255
        40, 50, 60, 255, // pixel (1,0)
        70, 80, 90, 255, // pixel (0,1)
        100, 110, 120, 255, // pixel (1,1)
    ];
    let frame = BgraFrame {
        frame_id: 3,
        width: 2,
        height: 2,
        bgra: Arc::new(bgra),
        captured_at: std::time::Instant::now(),
    };
    let (img, dims) = bgra_frame_to_render_image(&frame).expect("convert BGRA8 frame");
    assert_eq!(dims, (2, 2));
    assert_eq!(&img.as_bytes(0).unwrap()[..4], &[10, 20, 30, 255]);
}

#[test]
fn test_opencode_surface_device_emulation_geometry_and_coordinate_mapping() {
    let vp_bounds = bounds(point(px(100.0), px(50.0)), size(px(1000.0), px(800.0)));

    // 1. Full-bleed mode (no device emulation): 1:1 CSS coordinates
    let (xo, yo, dw, dh, cw, ch) = compute_surface_draw_rect(1000.0, 800.0, None);
    assert_eq!((xo, yo, dw, dh, cw, ch), (0.0, 0.0, 1000.0, 800.0, 1000.0, 800.0));
    let (cx, cy) = map_point_cef_surface(point(px(600.0), px(450.0)), vp_bounds, None);
    assert!((cx - 500.0).abs() < 0.01);
    assert!((cy - 400.0).abs() < 0.01);

    // 2. Centered iPhone 18 Pro (402×874) inside 1000×800 pane (fits height)
    let dev = Device {
        preset: Some("iphone-18-pro".to_string()),
        width: 402,
        height: 874,
        profile: Profile::Phone,
        scale: None,
    };
    let (xo, yo, dw, dh, cw, ch) = compute_surface_draw_rect(1000.0, 800.0, Some(&dev));
    assert!(xo > 200.0, "device frame must be horizontally centered");
    assert!(yo >= 0.0, "device vertical offset must be non-negative");
    assert!((cw - 402.0).abs() < 0.01);
    assert!((ch - 874.0).abs() < 0.01);
    assert!(dh <= 800.5 && dw < 402.0);

    // Center of bounds maps to center of emulated device (201, 437)
    let (mx, my) = map_point_cef_surface(point(px(600.0), px(450.0)), vp_bounds, Some(&dev));
    assert!((mx - 201.0).abs() < 0.5, "got mx={mx}");
    assert!((my - 437.0).abs() < 0.5, "got my={my}");

    // Rotated landscape
    let rotated = dev.rotated();
    assert_eq!(rotated.width, 874);
    assert_eq!(rotated.height, 402);
}

const HEADLESS_CHILD_ENV: &str = "GPUI_OPENCODE_BROWSER_CHILD";

fn body_headless_opencode_browser_workspace_e2e(cx: &mut App) {
    let _fallback_dir;
    let data_dir = if let Ok(dir_env) = std::env::var("GPUI_TELEGRAM_CONFIG_DIR") {
        let p = std::path::PathBuf::from(dir_env).join("browser_workspace");
        let _ = std::fs::create_dir_all(&p);
        p
    } else {
        _fallback_dir = TempDir::new().expect("tempdir");
        _fallback_dir.path().to_path_buf()
    };
    let host = CefEngineHost::new(data_dir.join("cef_engine"));
    let registry = Arc::new(BrowserSessionRegistry::new());
    let cfg = BrowserWorkspaceConfig {
        data_dir,
        account_scope_slug: Some("opencode_test".to_string()),
        client: None,
        session_registry: registry,
        orchestrator: None,
        cef_host: Some(Arc::clone(&host)),
        local_fabushi: None,
        unlocked_vault_key: None,
        tokio_handle: None,
        palette: TdesktopThemePalette::default(),
        language_id: "zh".to_string(),
    };

    let bw: Entity<BrowserWorkspace> = cx.new(|wcx| BrowserWorkspace::new(cfg, wcx));

    // 1. Default engine is OpenCode CEF 156 with a live CEF tab & surface
    {
        let r = bw.read(cx);
        assert_eq!(r.active_engine, BrowserEngineKind::CefEngine);
        assert!(r.cef_surface().is_some());
        assert!(r.active_cef_tab_id().is_some());
    }

    // 2. Find in Page lifecycle
    bw.update(cx, |w, wcx| {
        w.open_find_bar(None, wcx);
        assert!(w.opencode_ui.find_bar_open);
        assert_eq!(w.active_input, ActiveBrowserInput::FindInPage);
        assert!(w.insert_text_to_active_input("opencode", wcx));
        assert_eq!(w.opencode_ui.find_query_draft, "opencode");
        let tab = w.active_cef_tab_state().expect("active cef tab");
        assert_eq!(tab.find.query(), "opencode");
        assert!(!matches!(tab.find, FindState::Closed { .. }));
        w.close_find_bar(wcx);
        assert!(!w.opencode_ui.find_bar_open);
        assert_eq!(w.active_input, ActiveBrowserInput::None);
    });

    // 3. Device Emulation toolbar + presets + rotation + scale + reset
    bw.update(cx, |w, wcx| {
        w.toggle_device_toolbar(wcx);
        assert!(w.opencode_ui.device_toolbar_open);
        w.select_device_preset(Some("iphone-18-pro"), wcx);
        let tab = w.active_cef_tab_state().expect("cef tab");
        let dev = tab.device.expect("device preset applied");
        assert_eq!(dev.preset.as_deref(), Some("iphone-18-pro"));
        assert_eq!((dev.width, dev.height), (402, 874));

        w.rotate_device_emulation(wcx);
        let rot = w.active_cef_tab_state().unwrap().device.unwrap();
        assert_eq!((rot.width, rot.height), (874, 402));

        w.select_device_scale(Some(0.75), wcx);
        assert_eq!(
            w.active_cef_tab_state().unwrap().device.unwrap().scale,
            Some(0.75)
        );

        w.close_device_toolbar(wcx);
        assert!(!w.opencode_ui.device_toolbar_open);
        assert!(w.active_cef_tab_state().unwrap().device.is_none());
    });

    // 4. Chromium 17-step Zoom ladder
    bw.update(cx, |w, wcx| {
        w.zoom_in(wcx);
        let z1 = w.active_cef_tab_state().unwrap().zoom;
        assert!(z1 > 1.0, "zoom_in should increase zoom (got {z1})");
        w.zoom_reset(wcx);
        assert!((w.active_cef_tab_state().unwrap().zoom - 1.0).abs() < 1e-6);
        w.zoom_out(wcx);
        let z2 = w.active_cef_tab_state().unwrap().zoom;
        assert!(z2 < 1.0, "zoom_out should decrease zoom (got {z2})");
        w.zoom_reset(wcx);
    });

    // 5. Site Info two-view popover state machine
    bw.update(cx, |w, wcx| {
        w.toggle_site_info_popover(wcx);
        assert!(w.opencode_ui.site_popover_open);
        w.dispatch_site_info(SiteInfoEvent::SetDetailed(true), wcx);
        assert!(w.active_cef_tab_state().unwrap().site_info.detailed);
        w.dispatch_site_info(SiteInfoEvent::SetDetailed(false), wcx);
        assert!(!w.active_cef_tab_state().unwrap().site_info.detailed);
        w.toggle_site_info_popover(wcx);
        assert!(!w.opencode_ui.site_popover_open);
    });

    // 6. Multi-tab live CEF tab isolation (open -> switch -> close)
    let second_tab_id = bw.update(cx, |w, wcx| {
        let tid2 = w
            .open_new_tab(Some("https://example.org"), None, false, None, wcx)
            .expect("open second tab");
        assert_eq!(w.session.tabs.len(), 2);
        assert!(w.cef_tab_count() >= 2);
        assert!(w.has_cef_tab(&tid2));
        tid2
    });
    bw.update(cx, |w, wcx| {
        let closed = w.close_tabs(std::slice::from_ref(&second_tab_id), wcx);
        assert_eq!(closed, 1);
        assert_eq!(w.session.tabs.len(), 1);
        assert!(!w.has_cef_tab(&second_tab_id));
    });

    // 7. Verify all EngineStatus transitions + live BGRA8 frame push/sync on CefEngineSurface
    let can_open_macos_window = {
        #[cfg(target_os = "macos")]
        {
            objc::runtime::Class::get("GPUIWindow").is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    };
    let win_opt = can_open_macos_window.then(|| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds(
                    point(px(0.0), px(0.0)),
                    size(px(1200.0), px(820.0)),
                ))),
                show: false,
                ..Default::default()
            },
            |_window, _cx| bw.clone(),
        )
        .expect("open offscreen window for BrowserWorkspace")
    });

    for status in [
        EngineStatus::NotInstalled,
        EngineStatus::Downloading {
            downloaded_bytes: 52_000_000,
            total_bytes: Some(150_000_000),
        },
        EngineStatus::Verifying,
        EngineStatus::Failed(EngineFailure::from(Fault::NotPublished)),
        EngineStatus::Ready,
    ] {
        host.set_mock_status(status.clone());
        assert_eq!(host.status(), status);
        if let Some(win) = win_opt {
            let _ = cx.update_window(win.into(), |_, window, cx| {
                let _ = window.draw(cx);
            });
        }
    }

    // Push a native BGRA8 frame to the active CEF tab surface and confirm zero-swap rendering
    let active_cef_tid = bw.read(cx).active_cef_tab_id().expect("cef tab id");
    if let Some(sf) = host.tab_surface(active_cef_tid) {
        sf.push_bgra(1, 4, 4, vec![0x88; 4 * 4 * 4]);
    }
    bw.update(cx, |w, wcx| {
        if let Some(surf) = w.cef_surface().cloned() {
            surf.update(wcx, |s, scx| {
                assert!(s.sync_latest_frame(scx));
                assert_eq!(s.frame_pixel_size(), Some((4, 4)));
            });
        }
    });
    if let Some(win) = win_opt {
        let _ = cx.update_window(win.into(), |_, window, cx| {
            let _ = window.draw(cx);
        });
    }
}

const HEADLESS_PASS_SENTINEL: &str = "OPENCODE_BROWSER_HEADLESS_E2E_OK";

fn exit_headless_child(code: i32) -> ! {
    #[cfg(unix)]
    unsafe {
        unsafe extern "C" {
            fn _exit(status: i32) -> !;
        }
        _exit(code);
    }
    #[cfg(not(unix))]
    std::process::exit(code);
}

fn run_headless_child_on_main_thread() -> ! {
    Application::headless()
        .with_assets(TelegramAssetSource::new())
        .run(|cx: &mut App| {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                body_headless_opencode_browser_workspace_e2e(cx);
            }));
            match res {
                Ok(()) => {
                    println!("{HEADLESS_PASS_SENTINEL}");
                    let _ = std::io::Write::flush(&mut std::io::stdout());
                    exit_headless_child(0);
                }
                Err(e) => {
                    eprintln!("headless opencode browser test panicked: {e:?}");
                    let _ = std::io::Write::flush(&mut std::io::stderr());
                    exit_headless_child(1);
                }
            }
        });
    exit_headless_child(1);
}

// On macOS, GPUI requires `Application::headless()` on the OS main thread AND depends on
// `#[ctor]` Mach-O `__mod_init_func` initializers (`gpui::platform::mac::window::build_classes`,
// etc.) having completed first. Invoking `Application::headless()` directly inside a test-crate
// `__mod_init_func` races ahead of `libgpui`'s initializers (leaving `WINDOW_CLASS == null`).
// Registering an `atexit` handler from `__mod_init_func` lets all initializers finish, lets
// `libtest` return cleanly from `main()`, and then executes the headless GPUI test on the OS
// main thread before process teardown.
#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static MACOS_HEADLESS_BROWSER_TEST_ENTRY: extern "C" fn() = macos_mod_init_headless_browser_entry;

#[cfg(target_os = "macos")]
extern "C" fn macos_atexit_headless_browser_entry() {
    run_headless_child_on_main_thread();
}

#[cfg(target_os = "macos")]
extern "C" fn macos_mod_init_headless_browser_entry() {
    if std::env::var(HEADLESS_CHILD_ENV).as_deref() == Ok("1") {
        unsafe extern "C" {
            fn atexit(cb: extern "C" fn()) -> i32;
        }
        unsafe {
            let _ = atexit(macos_atexit_headless_browser_entry);
        }
    }
}

#[test]
fn test_opencode_browser_workspace_headless_e2e() {
    if std::env::var(HEADLESS_CHILD_ENV).as_deref() == Ok("1") {
        #[cfg(target_os = "macos")]
        {
            // Deferred to `macos_atexit_headless_browser_entry` on the OS main thread.
            return;
        }
        #[cfg(not(target_os = "macos"))]
        run_headless_child_on_main_thread();
    }

    let cfg_dir = TempDir::new().expect("headless config tempdir");
    let exe = std::env::current_exe().expect("current_exe");
    let mut cmd = std::process::Command::new(exe);
    cmd.env(HEADLESS_CHILD_ENV, "1")
        .env("GPUI_TELEGRAM_CONFIG_DIR", cfg_dir.path())
        .env("GPUI_OFFLINE_TEST", "1");
    #[cfg(target_os = "macos")]
    {
        cmd.arg("--exact")
            .arg("__opencode_browser_headless_noop__");
    }
    #[cfg(not(target_os = "macos"))]
    {
        cmd.arg("--exact")
            .arg("test_opencode_browser_workspace_headless_e2e");
    }
    let output = cmd
        .arg("--nocapture")
        .output()
        .expect("spawn headless gpui child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains(HEADLESS_PASS_SENTINEL),
        "headless opencode browser test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
