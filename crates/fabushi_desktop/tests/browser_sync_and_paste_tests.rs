//! Integration & regression tests for v2.0.17:
//! 1. Frame-1 synchronous BGRA8 `cached_png_render_image` + QR assist card expiry & Image 3
//!    `BrowserLivePreview` card model.
//! 2. Local media path registry + Frame-1 `ImageSource::Render` resolution for photo bubbles.
//! 3. Chat composer image staging, thumbnail removal, Enter-to-send without text, and caption+image coupling.
//! 4. Full Headless GPUI `AppShell` E2E:
//!    - `BrowserSessionRegistry` -> `AppShell::apply_browser_automation_event(FrameUpdated)`
//!    - Chat inline `BrowserLivePreview` card (Image 3 UX)
//!    - Built-in `BrowserWorkspace` + Right Side Panel + Bot Profile (`bot资料页`) real-time sync
//!    - `BotAssistCardAction::OpenBrowserPreview` + `OpenBotInspectorAction::{OpenBrowserPreview, OpenBuiltInBrowser}`
//!    - Clipboard image paste (`ClipboardItem::new_image`) -> `read_clipboard_image_paths` -> composer staging.

use std::future::Future;
use std::io::Cursor;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use bot_browser::types::BotBrowserError;
use bot_browser::{
    ActionOutcome, AssistCardPayload, AssistCardStatus, BrowserBackendKind, BrowserCookie,
    BrowserSessionBackend, BrowserSnapshot, KeyInputEvent, NavigationResult, PointerInputEvent,
    SemanticLocator,
};
use gpui::{
    App, AppContext, Application, ClipboardItem, Entity, Image, ImageFormat as GpuiImageFormat,
};
use fabushi_agent::hermes::browser_session::BrowserAutomationEvent;
use fabushi_client::{ClientConfig, TelegramClient};
use fabushi_desktop::theme::TelegramAssetSource;
use fabushi_desktop::views::composer::clipboard_image::{
    extract_image_paths_from_clipboard_item, is_image_path,
};
use fabushi_desktop::views::composer::composer_ui::ComposerBarAction;
use fabushi_desktop::views::drawer::inspector_tabs::OpenBotInspectorAction;
use fabushi_desktop::views::openbot::side_panel::SidePanelPaneKind;
use fabushi_desktop::views::shell::{ActiveWorkspacePanel, AppShell};
use fabushi_desktop::views::stage::cards::bot_assist_card::cached_png_render_image;
use fabushi_desktop::views::stage::cards::{
    BotAssistCardAction, BotAssistCardModel, MessageContent,
};
use fabushi_desktop::views::stage::rich_meta::{
    lookup_local_media_path, register_local_media_path, resolve_image_source,
};
use fabushi_desktop::views::{CanonicalComposer, KeyAction};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use tempfile::TempDir;

fn make_test_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let img = RgbaImage::from_pixel(width, height, Rgba(rgba));
    let mut buf = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, ImageFormat::Png)
        .expect("encode test png");
    buf.into_inner()
}

// ============================================================================
// 1. Frame-1 RenderImage cache + QR expiry + BrowserLivePreview card model
// ============================================================================

#[test]
fn test_cached_png_render_image_frame1_bgra8_and_cache_hit() {
    assert!(cached_png_render_image(&[]).is_none());
    assert!(cached_png_render_image(b"not a valid png").is_none());

    let png = make_test_png(32, 24, [0x22, 0x88, 0xEE, 0xFF]);
    let first = cached_png_render_image(&png).expect("valid PNG must decode synchronously");
    let second = cached_png_render_image(&png).expect("cache hit must succeed");
    assert!(
        Arc::ptr_eq(&first, &second),
        "identical PNG bytes should hit the bounded RenderImage cache"
    );
    let size = first.size(0);
    assert_eq!(size.width.0, 32);
    assert_eq!(size.height.0, 24);
}

#[test]
fn test_qr_card_terminal_expiry_and_browser_live_preview_model() {
    let png = make_test_png(16, 16, [0x10, 0x10, 0x10, 0xFF]);
    let mut qr = AssistCardPayload::QrLogin {
        card_id: "qr_test_1".to_string(),
        task_id: "task_qr_1".to_string(),
        session_id: "sess_wechat_1".to_string(),
        chat_id: Some(77),
        origin: "https://mp.weixin.qq.com".to_string(),
        target_url: "https://mp.weixin.qq.com/".to_string(),
        png_bytes: png.clone(),
        refresh_interval_secs: 5,
        countdown_secs: 2,
        poll_attempt: 1,
        redirected_url: None,
        status: AssistCardStatus::AwaitingUser,
        status_note: None,
        created_at_ms: 1_700_000_000_000,
    };
    qr.set_status(
        AssistCardStatus::Expired,
        Some("二维码轮询已超时".to_string()),
    );
    match &qr {
        AssistCardPayload::QrLogin {
            countdown_secs,
            status,
            ..
        } => {
            assert_eq!(*status, AssistCardStatus::Expired);
            assert_eq!(
                *countdown_secs, 0,
                "terminal expired QR card must zero out stale countdown_secs"
            );
        }
        _ => panic!("expected QrLogin"),
    }

    let live = AssistCardPayload::BrowserLivePreview {
        card_id: "browser_live_sess_wechat_1".to_string(),
        task_id: "sess_wechat_1".to_string(),
        session_id: "sess_wechat_1".to_string(),
        chat_id: Some(77),
        origin: "https://mp.weixin.qq.com".to_string(),
        target_url: "https://mp.weixin.qq.com/cgi-bin/loginpage".to_string(),
        page_title: "微信公众平台".to_string(),
        status_label: "等待中 · 须采取行动".to_string(),
        reason: Some("请扫码登录微信公众号".to_string()),
        png_bytes: png,
        status: AssistCardStatus::AwaitingUser,
        status_note: None,
        created_at_ms: 1_700_000_000_001,
    };
    let model = BotAssistCardModel::new(live);
    assert_eq!(model.card_id(), "browser_live_sess_wechat_1");
    assert_eq!(model.payload.session_id(), "sess_wechat_1");
    assert_eq!(
        model.payload.target_url(),
        "https://mp.weixin.qq.com/cgi-bin/loginpage"
    );
    assert_eq!(model.status(), AssistCardStatus::AwaitingUser);
}

// ============================================================================
// 2. Local media path registry + Frame-1 ImageSource::Render resolution
// ============================================================================

#[test]
fn test_local_media_path_registry_and_resolve_image_source_frame1() {
    let dir = TempDir::new().expect("tempdir");
    let png_path = dir.path().join("pasted_photo.png");
    std::fs::write(&png_path, make_test_png(24, 24, [0xEE, 0x44, 0x22, 0xFF])).expect("write png");

    assert!(is_image_path(&png_path));
    let fid = "file_v2017_test_photo_01";
    register_local_media_path(fid, png_path.clone());
    assert_eq!(lookup_local_media_path(fid), Some(png_path.clone()));

    let src = resolve_image_source(
        &format!("http://127.0.0.1:9/api/v1/media/{fid}"),
        Some(&png_path.to_string_lossy()),
    )
    .expect("local raster path must resolve synchronously");
    assert!(
        matches!(src, gpui::ImageSource::Render(_)),
        "local raster photos must resolve to synchronous ImageSource::Render for Frame-1 display"
    );
}

// ============================================================================
// 3. Composer attachment staging, Enter-to-send & caption coupling
// ============================================================================

#[test]
fn test_composer_stage_attachments_enter_to_send_and_caption_coupling() {
    let dir = TempDir::new().expect("tempdir");
    let img1 = dir.path().join("shot_1.png");
    let img2 = dir.path().join("shot_2.png");
    std::fs::write(&img1, make_test_png(12, 12, [0x11, 0x22, 0x33, 0xFF])).expect("write img1");
    std::fs::write(&img2, make_test_png(12, 12, [0x44, 0x55, 0x66, 0xFF])).expect("write img2");

    let mut composer = CanonicalComposer::new();
    assert_eq!(
        composer.stage_attachments(vec![img1.clone(), img2.clone()]),
        2
    );
    // Deduplicates existing staged paths
    assert_eq!(composer.stage_attachments(vec![img1.clone()]), 0);
    assert_eq!(composer.editor.attachments.len(), 2);

    // Removing index 0 leaves img2
    composer.editor.attachments.remove(0);
    assert_eq!(composer.editor.attachments, vec![img2.clone()]);
    let _ = ComposerBarAction::RemoveAttachment(0);

    // Empty text + staged image still submits on Enter
    assert_eq!(composer.text(), "");
    assert_eq!(
        composer.handle_enter(false),
        KeyAction::SendMessage,
        "pressing Enter with staged image attachments must submit even when text is empty"
    );

    // Caption + image couples into pending_attached_files + pending_attached_caption
    composer.set_text("帮我看一下这张截图");
    composer.submit_primary();
    assert_eq!(composer.pending_attached_files, Some(vec![img2]));
    assert_eq!(
        composer.pending_attached_caption.as_deref(),
        Some("帮我看一下这张截图")
    );
    assert!(composer.submitted_message.is_none());
    assert!(composer.editor.attachments.is_empty());
    assert!(composer.text().is_empty());
}

// ============================================================================
// 4. Full Headless GPUI E2E: Browser Live Preview + Bot Profile Sync + Paste
// ============================================================================

type MockFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

struct LiveSyncMockBackend {
    url: Mutex<String>,
    title: Mutex<String>,
    png: Vec<u8>,
}

impl LiveSyncMockBackend {
    fn new(url: &str, title: &str, png: Vec<u8>) -> Self {
        Self {
            url: Mutex::new(url.to_string()),
            title: Mutex::new(title.to_string()),
            png,
        }
    }
}

impl BrowserSessionBackend for LiveSyncMockBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        BrowserBackendKind::MockCdp
    }

    fn navigate<'life0, 'life1, 'async_trait>(
        &'life0 self,
        url: &'life1 str,
    ) -> MockFuture<'async_trait, Result<NavigationResult, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        let u = url.to_string();
        Box::pin(async move {
            *self.url.lock().unwrap() = u.clone();
            Ok(NavigationResult {
                url: u.clone(),
                origin: u,
                title: self.title.lock().unwrap().clone(),
                duration_ms: 1,
                backend: BrowserBackendKind::MockCdp,
            })
        })
    }

    fn go_back<'life0, 'async_trait>(
        &'life0 self,
    ) -> MockFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }

    fn go_forward<'life0, 'async_trait>(
        &'life0 self,
    ) -> MockFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }

    fn reload<'life0, 'async_trait>(
        &'life0 self,
    ) -> MockFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }

    fn current_url<'life0, 'async_trait>(
        &'life0 self,
    ) -> MockFuture<'async_trait, Result<String, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { Ok(self.url.lock().unwrap().clone()) })
    }

    fn page_title<'life0, 'async_trait>(
        &'life0 self,
    ) -> MockFuture<'async_trait, Result<String, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { Ok(self.title.lock().unwrap().clone()) })
    }

    fn snapshot_dom<'life0, 'async_trait>(
        &'life0 self,
    ) -> MockFuture<'async_trait, Result<BrowserSnapshot, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let url = self.url.lock().unwrap().clone();
            Ok(BrowserSnapshot {
                origin: url.clone(),
                url,
                title: self.title.lock().unwrap().clone(),
                text_excerpt: "微信公众平台扫码登录".to_string(),
                interactive_elements: Vec::new(),
                redacted_field_count: 0,
                ..Default::default()
            })
        })
    }

    fn eval_js<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _script: &'life1 str,
    ) -> MockFuture<'async_trait, Result<serde_json::Value, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(serde_json::Value::Null) })
    }

    fn click_locator<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _locator: &'life1 SemanticLocator,
    ) -> MockFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async {
            Ok(ActionOutcome {
                ok: true,
                operation: "click".to_string(),
                duration_ms: 1,
                matched_strategy: None,
                matched_selector: None,
                x: None,
                y: None,
                extracted_text: None,
            })
        })
    }

    fn fill_locator<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        _locator: &'life1 SemanticLocator,
        _value: &'life2 str,
        _is_secret: bool,
    ) -> MockFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async {
            Ok(ActionOutcome {
                ok: true,
                operation: "fill".to_string(),
                duration_ms: 1,
                matched_strategy: None,
                matched_selector: None,
                x: None,
                y: None,
                extracted_text: None,
            })
        })
    }

    fn press_key<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _key: &'life1 str,
    ) -> MockFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async {
            Ok(ActionOutcome {
                ok: true,
                operation: "press_key".to_string(),
                duration_ms: 1,
                matched_strategy: None,
                matched_selector: None,
                x: None,
                y: None,
                extracted_text: None,
            })
        })
    }

    fn scroll<'life0, 'async_trait>(
        &'life0 self,
        _delta_x: f64,
        _delta_y: f64,
    ) -> MockFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async {
            Ok(ActionOutcome {
                ok: true,
                operation: "scroll".to_string(),
                duration_ms: 1,
                matched_strategy: None,
                matched_selector: None,
                x: None,
                y: None,
                extracted_text: None,
            })
        })
    }

    fn wait_for_locator<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _locator: &'life1 SemanticLocator,
        _timeout_ms: u64,
    ) -> MockFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async {
            Ok(ActionOutcome {
                ok: true,
                operation: "wait_for".to_string(),
                duration_ms: 1,
                matched_strategy: None,
                matched_selector: None,
                x: None,
                y: None,
                extracted_text: None,
            })
        })
    }

    fn capture_screenshot<'life0, 'async_trait>(
        &'life0 self,
    ) -> MockFuture<'async_trait, Result<Vec<u8>, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        let png = self.png.clone();
        Box::pin(async move { Ok(png) })
    }

    fn export_cookies<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _domain_filter: Option<&'life1 str>,
    ) -> MockFuture<'async_trait, Result<Vec<BrowserCookie>, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn import_cookies<'life0, 'life1, 'async_trait>(
        &'life0 self,
        cookies: &'life1 [BrowserCookie],
    ) -> MockFuture<'async_trait, Result<usize, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        let n = cookies.len();
        Box::pin(async move { Ok(n) })
    }

    fn dispatch_pointer_event<'life0, 'async_trait>(
        &'life0 self,
        _event: PointerInputEvent,
    ) -> MockFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }

    fn dispatch_key_event<'life0, 'async_trait>(
        &'life0 self,
        _event: KeyInputEvent,
    ) -> MockFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }
}

#[cfg(unix)]
fn run_cef_surface_view_transition_and_atomic_visibility_sync(cx: &mut App) {
    use bot_browser::engine::{
        CefEngineHost, ContextKind, CursorKind, EngineMsg, HostMsg, TabSnapshot,
    };
    use gpui::{px, size, Bounds, Point};
    use fabushi_agent::hermes::browser_session::BrowserSessionRegistry;
    use fabushi_desktop::views::browser::{
        BrowserWorkspace, BrowserWorkspaceConfig, CefEngineSurface,
    };
    use fabushi_desktop::views::tdesktop_theme::{TdesktopThemeMode, TdesktopThemePalette};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().expect("tempdir");
    let sock_path = tmp.path().join("mock-gpui-view-switch.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
    let received_msgs: Arc<Mutex<Vec<HostMsg>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_for_server = Arc::clone(&received_msgs);

    let server_thread = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept mock engine connection");
        let mut writer = stream.try_clone().expect("clone stream");
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let mut send_engine = |msg: EngineMsg| {
            let mut payload = serde_json::to_string(&msg).expect("serialize EngineMsg");
            payload.push('\n');
            let _ = writer.write_all(payload.as_bytes());
            let _ = writer.flush();
        };
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                line.clear();
                continue;
            }
            if let Ok(msg) = serde_json::from_str::<HostMsg>(trimmed) {
                recorded_for_server.lock().unwrap().push(msg.clone());
                match msg {
                    HostMsg::Hello { .. } => {
                        send_engine(EngineMsg::Ready {
                            chromium_major: 156,
                            pid: 99996,
                            downloads: true,
                            policy: true,
                            prompts: true,
                            popups: true,
                            find: true,
                            context_menu: true,
                            partitions: true,
                            remote_proxy: false,
                            agent_tools: true,
                            preview: false,
                            permission_sync: true,
                            preview_credit: false,
                            frame_authority: true,
                            extensions: false,
                            cookies: true,
                            agent_files: true,
                            passkeys: true,
                            trace_isolation: true,
                            menu_extras: true,
                            tab_lifecycle: true,
                            tab_hibernation: true,
                            host_clipboard: true,
                            x11_clipboard: false,
                            fingerprint_profiles: true,
                            host_file_dialogs: true,
                            profile_dir: None,
                            temporary_profile: false,
                            profile_fallback_reason: None,
                        });
                    }
                    HostMsg::OpenTab { tab_id, url, .. } => {
                        send_engine(EngineMsg::TabUpdate {
                            tab: TabSnapshot {
                                tab_id,
                                url,
                                title: "View Switch Tab".to_string(),
                                loading: false,
                                audible: false,
                                can_go_back: false,
                                can_go_forward: false,
                                zoom: 1.0,
                                cursor: CursorKind::Default,
                                load_error: None,
                                favicon: None,
                                context: ContextKind::Default,
                                preview: None,
                                agent_driven: false,
                                document: 1,
                            },
                        });
                    }
                    HostMsg::Shutdown => break,
                    _ => {}
                }
            }
            line.clear();
        }
    });

    let host = Arc::new(CefEngineHost::new(tmp.path()));
    host.connect_to_existing_socket(&sock_path)
        .expect("connect mock CEF host");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !host.status().is_ready() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(host.status().is_ready(), "mock engine must reach Ready");

    let palette = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3b82f6, 14, 10);

    // 1. Test `CefEngineSurface` Full View (1400x900) -> Split View (460x729) view transition
    //    and automatic resize convergence watchdog recovery when a stale wide frame remains.
    let tab_id = host.open_tab("https://x.com/home", false, false);
    let surface_frame = host.tab_surface(tab_id).expect("tab surface frame");
    // Simulate a wide Full-View frame (140x90 -> aspect 1.555) already painted on the tab.
    surface_frame.push_bgra(1, 140, 90, vec![0x33u8; 140 * 90 * 4]);

    let surface = cx.new(|scx| {
        CefEngineSurface::new(
            Arc::clone(&host),
            tab_id,
            None,
            palette,
            "zh-CN".to_string(),
            scx,
        )
    });

    let full_bounds = Bounds {
        origin: Point::default(),
        size: size(px(1400.0), px(900.0)),
    };
    surface.update(cx, |s, scx| {
        s.sync_bounds_and_resize(full_bounds, 2.0, scx);
    });
    assert_eq!(surface.read(cx).frame_pixel_size(), Some((140, 90)));

    // Simulate view transition to tall narrow Split View (460x729) while the frame stays 140x90.
    let split_bounds = Bounds {
        origin: Point::default(),
        size: size(px(460.0), px(729.0)),
    };
    let mark_before_switch = received_msgs.lock().unwrap().len();
    surface.update(cx, |s, scx| {
        s.notify_view_transition(scx);
        s.sync_bounds_and_resize(split_bounds, 2.0, scx);
    });
    assert_eq!(host.tab(tab_id).unwrap().viewport_pt, (460.0, 729.0));

    // Give the async convergence watchdog time to fire its forced repair nudge even without
    // any further GPUI paint or user input!
    let host_for_async = Arc::clone(&host);
    let msgs_for_async = Arc::clone(&received_msgs);
    let surface_for_async = surface.clone();
    let workspace = cx.new(|wcx| {
        BrowserWorkspace::new(
            BrowserWorkspaceConfig {
                data_dir: tmp.path().to_path_buf(),
                account_scope_slug: None,
                client: None,
                session_registry: Arc::new(BrowserSessionRegistry::new()),
                orchestrator: None,
                cef_host: Some(Arc::clone(&host)),
                local_fabushi: None,
                unlocked_vault_key: None,
                tokio_handle: None,
                palette,
                language_id: "zh-CN".to_string(),
                preferred_engine: "cef".to_string(),
            },
            wcx,
        )
    });

    // 2. Test `BrowserWorkspace::sync_visibility_state` moving from Full View -> Split View
    //    WITHOUT ever emitting `SetVisibleTabs { tab_ids: [] }` (zero sleep/wake thrashing!).
    workspace.update(cx, |w, wcx| {
        w.sync_visibility_state(true, false, false, false, wcx);
    });
    std::thread::sleep(Duration::from_millis(30));
    let mark_before_atomic_switch = received_msgs.lock().unwrap().len();
    workspace.update(cx, |w, wcx| {
        w.sync_visibility_state(false, false, false, true, wcx);
    });
    std::thread::sleep(Duration::from_millis(30));
    {
        let msgs = received_msgs.lock().unwrap();
        let switch_slice = &msgs[mark_before_atomic_switch..];
        assert!(
            !switch_slice
                .iter()
                .any(|m| matches!(m, HostMsg::SetVisibleTabs { tab_ids } if tab_ids.is_empty())),
            "atomic Browser->SidePanel switch must NEVER emit empty SetVisibleTabs([]): {switch_slice:?}"
        );
    }

    cx.spawn(async move |app: &mut gpui::AsyncApp| {
        // Watchdog retries at 90/180/350/650ms. Poll instead of a single 220ms sample so a
        // loaded CI runner still observes the forced 1pt nudge once the watchdog fires.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut watchdog_sent_nudge = false;
        while Instant::now() < deadline {
            app.background_executor()
                .timer(Duration::from_millis(40))
                .await;
            let msgs = msgs_for_async.lock().unwrap();
            let tail = &msgs[mark_before_switch..];
            watchdog_sent_nudge = tail.iter().any(|m| {
                matches!(
                    m,
                    HostMsg::Resize { tab_id: tid, width_pt, height_pt, .. }
                        if *tid == tab_id
                            && (*width_pt - 459.0).abs() < 0.5
                            && (*height_pt - 729.0).abs() < 0.5
                )
            }) && tail.iter().any(|m| {
                matches!(
                    m,
                    HostMsg::Resize { tab_id: tid, width_pt, height_pt, .. }
                        if *tid == tab_id
                            && (*width_pt - 460.0).abs() < 0.5
                            && (*height_pt - 729.0).abs() < 0.5
                )
            });
            if watchdog_sent_nudge {
                break;
            }
        }
        assert!(
            watchdog_sent_nudge,
            "CefEngineSurface convergence watchdog must fire forced 1pt nudge resize (459x729 -> 460x729) when stale wide frame persists"
        );

        // Deliver a converged narrow Split-View frame (46x73 -> aspect 0.630 matching 460x729).
        surface_frame.push_bgra(2, 46, 73, vec![0x77u8; 46 * 73 * 4]);
        let _ = surface_for_async.update(app, |s, scx| {
            assert!(s.sync_latest_frame(scx));
            assert_eq!(s.frame_pixel_size(), Some((46, 73)));
        });

        host_for_async.shutdown();
        let _ = server_thread.join();
        std::process::exit(0);
    })
    .detach();
}

const HEADLESS_CHILD_ENV: &str = "GPUI_SYNC_PASTE_HEADLESS_CHILD";
const HEADLESS_TARGET_ENV: &str = "GPUI_SYNC_PASTE_HEADLESS_TARGET";

#[cfg(unix)]
fn run_domain_approval_never_preloads_site_queues_approvals_and_syncs_side_panel(cx: &mut App) {
    use fabushi_agent::hermes::browser_session::OriginApprovalDecision;

    let tmp = TempDir::new().expect("tempdir");
    let client = Arc::new(TelegramClient::new(ClientConfig::default()));
    let shell = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client, cx);
        s.preferences_dir = tmp.path().to_path_buf();
        s.preferences.browser.auto_open_agent_pages = true;
        s.is_authenticated = true;
        s.session_sync.user_id = Some(42);
        s.active_panel = ActiveWorkspacePanel::Chats;
        s
    });

    shell.update(cx, |s, scx| {
        s.stage.update(scx, |st, _| {
            st.active_chat_id = Some(777);
        });

        // 1. Seed a private user tab (`bot_visible = false`) in BrowserWorkspace at a sensitive URL.
        let bw = s.ensure_browser_workspace_background(scx);
        bw.update(scx, |w, wcx| {
            let mut user_tab = fabushi_desktop::views::browser::BrowserTabEntry::new(
                "user_private_tab".to_string(),
                "https://bank.private.example/account".to_string(),
                None,
                None,
                "default".to_string(),
            );
            user_tab.title = "My Bank".to_string();
            w.session.tabs.push(user_tab);
            w.session.active_tab_id = Some("user_private_tab".to_string());
            w.current_url = "https://bank.private.example/account".to_string();
            w.url_input = "https://bank.private.example/account".to_string();
            wcx.notify();
        });
        s.bot_browser
            .browser_registry
            .set_tab_visibility("user_private_tab", Some(777), false);

        // 2. Subagent step 0 fires with an UNAPPROVED `start_url` BEFORE domain approval.
        //    Desktop MUST open the side panel onto a blank `about:blank` placeholder tab,
        //    MUST NOT load the target URL or Google, and MUST NOT steal `user_private_tab`!
        s.handle_browser_subagent_step_event(
            777,
            "bsub_login_1".to_string(),
            "btab_login_1".to_string(),
            0,
            "browser_subagent_start".to_string(),
            Some("https://login.unapproved.example/signin".to_string()),
            "running".to_string(),
            None,
            scx,
        );
        assert!(s.bot_fusion.side_panel.state.open);
        assert!(
            s.bot_fusion
                .side_panel
                .state
                .active_splits
                .contains(&SidePanelPaneKind::Browser)
        );
        {
            let r = bw.read(scx);
            let bot_tab = r
                .session
                .tab_by_id("btab_login_1")
                .expect("blank placeholder tab must exist for btab_login_1");
            assert_eq!(
                bot_tab.url, "about:blank",
                "subagent step 0 must NEVER preload unapproved start_url or Google: got {}",
                bot_tab.url
            );
            assert!(
                r.current_url.is_empty() || r.current_url.eq_ignore_ascii_case("about:blank"),
                "workspace current_url must remain blank before approval, got {}",
                r.current_url
            );
            let private_tab = r
                .session
                .tab_by_id("user_private_tab")
                .expect("user private tab must remain untouched");
            assert_eq!(private_tab.url, "https://bank.private.example/account");
        }

        // 3. Domain approval prompt arrives for `https://login.unapproved.example`.
        //    Both BrowserWorkspace AND SideBrowserPaneState must display it, and tab stays blank!
        s.handle_browser_domain_approval_requested(
            Some(777),
            "appr_1".to_string(),
            Some("bsub_login_1".to_string()),
            "btab_login_1".to_string(),
            "https://login.unapproved.example".to_string(),
            "login.unapproved.example".to_string(),
            false,
            None,
            scx,
        );
        {
            let r = bw.read(scx);
            assert_eq!(
                r.pending_domain_approval
                    .as_ref()
                    .map(|c| c.approval_id.as_str()),
                Some("appr_1")
            );
            assert!(r.has_pending_domain_approval_for_session("btab_login_1"));
            let bot_tab = r.session.tab_by_id("btab_login_1").expect("bot tab");
            assert_eq!(
                bot_tab.url, "about:blank",
                "DomainApprovalRequested must NEVER preload origin into tab: got {}",
                bot_tab.url
            );
            assert!(
                r.current_url.is_empty() || r.current_url.eq_ignore_ascii_case("about:blank"),
                "current_url must stay blank while awaiting approval: got {}",
                r.current_url
            );
        }
        assert_eq!(
            s.bot_fusion
                .side_panel
                .state
                .browser
                .pending_domain_approval
                .as_ref()
                .map(|b| b.approval_id.as_str()),
            Some("appr_1"),
            "side panel banner state must mirror pending domain approval"
        );

        // 4. Even if StepStarted arrives with a URL or OpenBrowserPreview is clicked while
        //    pending approval, the tab MUST remain blank!
        let mock_backend = Arc::new(LiveSyncMockBackend::new("about:blank", "", Vec::new()));
        let _sess = s
            .bot_browser
            .browser_registry
            .register_active_backend("btab_login_1", mock_backend);
        s.apply_browser_automation_event(
            BrowserAutomationEvent::StepStarted {
                session_id: "btab_login_1".to_string(),
                step_index: 1,
                operation: "browser_navigate".to_string(),
                locator: None,
                url: Some("https://login.unapproved.example/signin".to_string()),
            },
            scx,
        );
        s.open_browser_live_preview_in_side_panel(
            Some("btab_login_1"),
            Some("https://login.unapproved.example/signin"),
            scx,
        );
        {
            let r = bw.read(scx);
            let bot_tab = r.session.tab_by_id("btab_login_1").expect("bot tab");
            assert_eq!(
                bot_tab.url, "about:blank",
                "StepStarted / preview click while pending approval must NEVER overwrite tab URL"
            );
        }

        // 5. A second concurrent approval queues instead of overwriting `appr_1`.
        s.handle_browser_domain_approval_requested(
            Some(777),
            "appr_2".to_string(),
            Some("bsub_login_2".to_string()),
            "btab_login_2".to_string(),
            "https://mp.weixin.qq.com".to_string(),
            "mp.weixin.qq.com".to_string(),
            false,
            None,
            scx,
        );
        {
            let r = bw.read(scx);
            assert_eq!(
                r.pending_domain_approval
                    .as_ref()
                    .map(|c| c.approval_id.as_str()),
                Some("appr_1"),
                "second approval must queue behind active appr_1"
            );
            assert_eq!(r.pending_domain_approval_queue.len(), 1);
        }

        // 6. Cancellation of `appr_1` clears it from UI and promotes `appr_2` automatically!
        s.apply_browser_automation_event(
            BrowserAutomationEvent::DomainApprovalResolved {
                approval_id: "appr_1".to_string(),
                subagent_session_id: Some("bsub_login_1".to_string()),
                session_id: "btab_login_1".to_string(),
                origin: "https://login.unapproved.example".to_string(),
                host: "login.unapproved.example".to_string(),
                decision: OriginApprovalDecision::Deny {
                    note: Some("cancelled".to_string()),
                },
                timed_out: false,
                cancelled: true,
            },
            scx,
        );
        assert!(
            !s.bot_browser.pending_domain_approvals.contains_key("appr_1"),
            "cancelled approval must be removed from pending_domain_approvals"
        );
        assert_eq!(
            bw.read(scx)
                .pending_domain_approval
                .as_ref()
                .map(|c| c.approval_id.as_str()),
            Some("appr_2"),
            "appr_2 must be promoted when appr_1 clears"
        );
        assert_eq!(
            s.bot_fusion
                .side_panel
                .state
                .browser
                .pending_domain_approval
                .as_ref()
                .map(|b| b.approval_id.as_str()),
            Some("appr_2")
        );

        // 7. Resolving `appr_2` with AllowAlways persists canonical `"mp.weixin.qq.com"` once
        //    (no duplicate `"https://mp.weixin.qq.com"` entry) and clears the banner!
        s.apply_browser_automation_event(
            BrowserAutomationEvent::DomainApprovalResolved {
                approval_id: "appr_2".to_string(),
                subagent_session_id: Some("bsub_login_2".to_string()),
                session_id: "btab_login_2".to_string(),
                origin: "https://mp.weixin.qq.com".to_string(),
                host: "mp.weixin.qq.com".to_string(),
                decision: OriginApprovalDecision::AllowAlways,
                timed_out: false,
                cancelled: false,
            },
            scx,
        );
        assert!(bw.read(scx).pending_domain_approval.is_none());
        assert!(
            s.bot_fusion
                .side_panel
                .state
                .browser
                .pending_domain_approval
                .is_none()
        );
        assert!(
            s.preferences
                .browser
                .agent_allowed_origins
                .iter()
                .any(|r| r == "mp.weixin.qq.com"),
            "AllowAlways must persist canonical host rule: {:?}",
            s.preferences.browser.agent_allowed_origins
        );
        assert!(
            !s.preferences
                .browser
                .agent_allowed_origins
                .iter()
                .any(|r| r == "https://mp.weixin.qq.com"),
            "AllowAlways must NOT persist duplicate scheme-prefixed origin rule: {:?}",
            s.preferences.browser.agent_allowed_origins
        );

        // 8. Stage fallback in handle_browser_domain_approval_resolved: even if an approval card
        //    is no longer in `pending_domain_approvals` (e.g. sibling auto-resolved or out-of-order),
        //    receiving `DomainApprovalResolved` cleanly transitions the stage card to Completed
        //    and persists the canonical allowlist rule.
        s.handle_browser_domain_approval_requested(
            Some(777),
            "appr_3_sibling".to_string(),
            Some("bsub_login_3".to_string()),
            "btab_login_3".to_string(),
            "https://accounts.google.com".to_string(),
            "accounts.google.com".to_string(),
            false,
            None,
            scx,
        );
        s.bot_browser.pending_domain_approvals.remove("appr_3_sibling");
        s.apply_browser_automation_event(
            BrowserAutomationEvent::DomainApprovalResolved {
                approval_id: "appr_3_sibling".to_string(),
                subagent_session_id: Some("bsub_login_3".to_string()),
                session_id: "btab_login_3".to_string(),
                origin: "https://accounts.google.com".to_string(),
                host: "accounts.google.com".to_string(),
                decision: OriginApprovalDecision::AllowAlways,
                timed_out: false,
                cancelled: false,
            },
            scx,
        );
        let stage_card_status = s
            .stage
            .read(scx)
            .find_bot_assist_card("browser_domain_approval_appr_3_sibling")
            .map(|c| c.status());
        assert_eq!(
            stage_card_status,
            Some(bot_browser::AssistCardStatus::Completed),
            "sibling/out-of-order DomainApprovalResolved must still finalize stage card to Completed"
        );
        assert!(
            s.preferences
                .browser
                .agent_allowed_origins
                .iter()
                .any(|r| r == "accounts.google.com"),
            "fallback DomainApprovalResolved(AllowAlways) must persist accounts.google.com: {:?}",
            s.preferences.browser.agent_allowed_origins
        );
    });

    std::process::exit(0);
}

#[cfg(unix)]
fn run_pooled_fingerprint_cef_host_sync_and_cloud_sync_isolation(cx: &mut App) {
    use bot_browser::engine::{CefEngineBackend, CefEngineHost, ContextKind, OpenTabOptions};
    use bot_browser::{CefEngineHostPool, FingerprintProfileManager, ProxyBridgeManager};
    use fabushi_agent::hermes::browser_session::BrowserSessionRegistry;
    use fabushi_desktop::views::browser::{
        BrowserEngineKind, BrowserWorkspace, BrowserWorkspaceConfig,
    };
    use fabushi_desktop::views::tdesktop_theme::{TdesktopThemeMode, TdesktopThemePalette};

    let tmp = TempDir::new().expect("tempdir");
    let data_dir = tmp.path().join("bot_browser");
    let engine_root = tmp.path().join("shared_engine");
    std::fs::create_dir_all(&data_dir).expect("mkdir data_dir");
    std::fs::create_dir_all(&engine_root).expect("mkdir engine_root");

    let default_host = CefEngineHost::new_with_engine_root(data_dir.join("cef_engine"), &engine_root);
    let mgr = Arc::new(FingerprintProfileManager::open_default(&data_dir).expect("open fp mgr"));
    let rec = mgr
        .create_profile(bot_browser::CreateFingerprintProfileInput {
            name: Some("ChatGPT Second Account".to_string()),
            bot_accessible: Some(true),
            ..Default::default()
        })
        .expect("create fp profile");
    let pid = rec.spec.profile_id.clone();

    let pool = Arc::new(CefEngineHostPool::new(&data_dir, &engine_root));
    let bridges = Arc::new(ProxyBridgeManager::new());
    let pooled_host = pool
        .get_or_create_host(&pid, &rec.spec.locale_geo.locale)
        .expect("create pooled host");
    assert!(
        !Arc::ptr_eq(&default_host, &pooled_host),
        "pooled profile host must be distinct from default host"
    );

    let registry = Arc::new(BrowserSessionRegistry::new());
    let palette = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3b82f6, 14, 10);
    let workspace = cx.new(|wcx| {
        let mut w = BrowserWorkspace::new(
            BrowserWorkspaceConfig {
                data_dir: data_dir.clone(),
                account_scope_slug: None,
                client: None,
                session_registry: Arc::clone(&registry),
                orchestrator: None,
                cef_host: Some(Arc::clone(&default_host)),
                local_fabushi: None,
                unlocked_vault_key: None,
                tokio_handle: None,
                palette,
                language_id: "zh-CN".to_string(),
                preferred_engine: "cef".to_string(),
            },
            wcx,
        );
        w.set_fingerprint_runtime(Arc::clone(&mgr), Arc::clone(&bridges), Arc::clone(&pool));
        w
    });

    // Open a default-profile HTTP tab on default host and a fingerprint-profile tab on pooled host.
    let fp_tid = pooled_host.open_tab_with_options(
        "https://chatgpt.com/auth/login",
        OpenTabOptions::default()
            .with_agent_driven(true)
            .with_profile_id(&pid)
            .with_context(ContextKind::FingerprintProfile {
                profile_id: pid.clone(),
                proxy: None,
                accept_language: Some("en-US,en;q=0.9".to_string()),
            }),
    );
    let fp_backend: Arc<dyn bot_browser::BrowserSessionBackend> =
        Arc::new(CefEngineBackend::new(Arc::clone(&pooled_host), fp_tid));
    registry.set_tab_profile("btab_fp_chatgpt2", &pid);
    let fp_sess = registry.register_active_backend("btab_fp_chatgpt2", Arc::clone(&fp_backend));

    workspace.update(cx, |w, wcx| {
        // Navigate the untouched default tab first so it stays as a default HTTP tab.
        w.navigate("https://chatgpt.com/c/account1", wcx);
        let default_tab_id = w.session.active_tab_id.clone().expect("default tab");
        assert!(!w.is_tab_isolated_fingerprint(&default_tab_id));

        // Sync the live bot session backed by the pooled CefEngineHost into BrowserWorkspace.
        w.sync_live_bot_session(
            "btab_fp_chatgpt2".to_string(),
            Arc::clone(&fp_backend),
            Arc::clone(&fp_sess),
            Some("https://chatgpt.com/auth/login".to_string()),
            Some("ChatGPT Login".to_string()),
            None,
            None,
            true,
            wcx,
        );

        // 1. Pooled host is accepted directly as native CefEngine (NEVER demoted to RustCdp!).
        assert_eq!(w.active_engine, BrowserEngineKind::CefEngine);
        assert!(Arc::ptr_eq(&w.cef_host_for_tab("btab_fp_chatgpt2"), &pooled_host));
        assert!(!Arc::ptr_eq(&w.cef_host_for_tab("btab_fp_chatgpt2"), &w.cef_host));
        assert_eq!(w.tab_profile_id("btab_fp_chatgpt2"), pid);
        assert!(w.is_tab_isolated_fingerprint("btab_fp_chatgpt2"));
        assert_eq!(w.active_profile_id, pid);

        // 2. CefEngineSurface switched its bound host to `pooled_host` and `fp_tid`.
        let surf = w.cef_surface().expect("cef_surface");
        assert!(Arc::ptr_eq(surf.read(wcx).host(), &pooled_host));
        assert_eq!(surf.read(wcx).tab_id(), fp_tid);

        // 3. Cloud Browser Sync MUST exclude the isolated fingerprint tab & pooled backend.
        assert!(
            w.live_sync_backends().is_empty(),
            "live_sync_backends MUST exclude isolated pooled fingerprint backend"
        );
        let http_tabs = w.open_cef_http_tabs();
        assert!(
            http_tabs.iter().all(|(_, u)| !u.contains("/auth/login")),
            "open_cef_http_tabs MUST exclude isolated fingerprint tabs: {http_tabs:?}"
        );

        // 4. Attempting to downgrade an isolated fingerprint tab to WKWebView stays on CefEngine.
        w.set_engine_kind(BrowserEngineKind::WkWebView, wcx);
        assert_eq!(w.active_engine, BrowserEngineKind::CefEngine);
    });

    std::process::exit(0);
}

#[cfg(unix)]
fn run_context_menu_link_copy_open_and_background_tab_isolation(cx: &mut App) {
    use bot_browser::engine::{CefEngineBackend, CefEngineHost, ContextKind, OpenTabOptions};
    use bot_browser::{CefEngineHostPool, FingerprintProfileManager, ProxyBridgeManager};
    use gpui::{point, px};
    use fabushi_agent::hermes::browser_session::BrowserSessionRegistry;
    use fabushi_desktop::views::browser::{
        BrowserWorkspace, BrowserWorkspaceConfig,
    };
    use fabushi_desktop::views::stage::cards::models::{
        DeliveryStatus, MessageDirection, MessageItemModel, BOT_ASSIST_LOCAL_MSG_ID_BASE,
    };
    use fabushi_desktop::views::stage::stage_bubble::BubbleUiAction;
    use fabushi_desktop::views::stage::stage_context_menu::ContextMenuAction;
    use fabushi_desktop::views::tdesktop_theme::{TdesktopThemeMode, TdesktopThemePalette};
    use fabushi_desktop::views::ConversationStage;

    // ------------------------------------------------------------------------
    // Part A: Chat message link right-click (local AI bot + WebPage + no_forwards)
    // ------------------------------------------------------------------------
    let stage = cx.new(|_scx| {
        let mut st = ConversationStage::new();
        st.lang_id = "zh-CN".to_string();
        st.messages.push(MessageItemModel {
            id: BOT_ASSIST_LOCAL_MSG_ID_BASE + 101,
            sender_id: 42,
            sender_name: "openai".to_string(),
            avatar_initials: "AI".to_string(),
            avatar_color: 0x3b82f6,
            direction: MessageDirection::Incoming,
            timestamp: "10:12".to_string(),
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::Text {
                text: "请点开 [Google 授权窗口](https://accounts.google.com/o/oauth2/auth) 完成登录".to_string(),
                is_edited: false,
            },
            bot_keyboard: None,
            is_pinned: false,
        });
        st.messages.push(MessageItemModel {
            id: BOT_ASSIST_LOCAL_MSG_ID_BASE + 102,
            sender_id: 42,
            sender_name: "openai".to_string(),
            avatar_initials: "AI".to_string(),
            avatar_color: 0x3b82f6,
            direction: MessageDirection::Incoming,
            timestamp: "10:13".to_string(),
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::LocalBotAssistCard(BotAssistCardModel::new(
                AssistCardPayload::BrowserLivePreview {
                    card_id: "card_local_sys".to_string(),
                    task_id: "task_local_sys".to_string(),
                    session_id: "sess_local_sys".to_string(),
                    chat_id: Some(42),
                    origin: "https://example.com".to_string(),
                    target_url: "https://example.com/app".to_string(),
                    page_title: "Example".to_string(),
                    status_label: "Ready".to_string(),
                    reason: None,
                    png_bytes: Vec::new(),
                    status: AssistCardStatus::AwaitingUser,
                    status_note: None,
                    created_at_ms: 1_700_000_000_000,
                },
            )),
            bot_keyboard: None,
            is_pinned: false,
        });
        st.messages.push(MessageItemModel {
            id: 505,
            sender_id: 7,
            sender_name: "Alice".to_string(),
            avatar_initials: "A".to_string(),
            avatar_color: 0x22c55e,
            direction: MessageDirection::Incoming,
            timestamp: "10:14".to_string(),
            delivery_status: DeliveryStatus::Read,
            reply_to: None,
            reactions: Vec::new(),
            content: MessageContent::WebPage {
                url: "https://fabushi.app/docs".to_string(),
                display_url: Some("fabushi.app/docs".to_string()),
                site_name: Some("Fabushi".to_string()),
                title: Some("Fabushi Docs".to_string()),
                description: Some("Unified docs".to_string()),
                image_file_id: None,
                has_instant_view: false,
            },
            bot_keyboard: None,
            is_pinned: false,
        });
        st
    });

    stage.update(cx, |st, scx| {
        // 1. Local AI bot reply text message MUST open context menu with is_local_only = true & resolved link_url.
        st.handle_bubble_action(
            BubbleUiAction::OpenLinkContextMenu(
                BOT_ASSIST_LOCAL_MSG_ID_BASE + 101,
                "https://accounts.google.com/o/oauth2/auth".to_string(),
                point(px(240.0), px(310.0)),
            ),
            scx,
        );
        let menu = st
            .active_context_menu
            .clone()
            .expect("local AI bot text message must open context menu");
        assert!(menu.is_local_only);
        assert_eq!(
            menu.link_url.as_deref(),
            Some("https://accounts.google.com/o/oauth2/auth")
        );

        // 2. CopyLink writes link to clipboard, shows localized toast, and closes context menu.
        st.handle_context_action(
            ContextMenuAction::CopyLink("https://accounts.google.com/o/oauth2/auth".to_string()),
            scx,
        );
        assert!(st.active_context_menu.is_none());
        assert_eq!(st.toast_banner.as_deref(), Some("已复制链接"));
        if let Some(clip) = scx.read_from_clipboard().and_then(|item| item.text()) {
            assert_eq!(clip, "https://accounts.google.com/o/oauth2/auth");
        }

        // 3. CopyLink MUST refuse copying and surface restriction toast when no_forwards is true.
        st.no_forwards = true;
        st.handle_context_action(
            ContextMenuAction::CopyLink("https://secret.example.com/private".to_string()),
            scx,
        );
        assert_eq!(
            st.toast_banner.as_deref(),
            Some("此会话禁止转发和复制内容")
        );
        if let Some(clip) = scx.read_from_clipboard().and_then(|item| item.text()) {
            assert_eq!(
                clip, "https://accounts.google.com/o/oauth2/auth",
                "no_forwards must prevent CopyLink from overwriting clipboard"
            );
        }
        st.no_forwards = false;

        // 4. OpenLinkInBuiltinBrowser sets force_builtin=true & external=false;
        //    OpenLinkInSystemBrowser sets external=true & force_builtin=false.
        st.handle_context_action(
            ContextMenuAction::OpenLinkInBuiltinBrowser("https://fabushi.app/a".to_string()),
            scx,
        );
        assert_eq!(st.pending_open_url.as_deref(), Some("https://fabushi.app/a"));
        assert!(st.pending_open_url_force_builtin);
        assert!(!st.pending_open_url_external);

        st.handle_context_action(
            ContextMenuAction::OpenLinkInSystemBrowser("https://fabushi.app/b".to_string()),
            scx,
        );
        assert_eq!(st.pending_open_url.as_deref(), Some("https://fabushi.app/b"));
        assert!(!st.pending_open_url_force_builtin);
        assert!(st.pending_open_url_external);

        // 5. Pure local system card without explicit link stays closed.
        st.handle_bubble_action(
            BubbleUiAction::OpenContextMenu(
                BOT_ASSIST_LOCAL_MSG_ID_BASE + 102,
                point(px(120.0), px(180.0)),
            ),
            scx,
        );
        assert!(
            st.active_context_menu.is_none(),
            "LocalBotAssistCard without explicit link must not open generic message context menu"
        );

        // 6. Standard WebPage message automatically resolves link_url on OpenContextMenu.
        st.handle_bubble_action(
            BubbleUiAction::OpenContextMenu(505, point(px(180.0), px(220.0))),
            scx,
        );
        let wp_menu = st
            .active_context_menu
            .clone()
            .expect("WebPage message must open context menu");
        assert!(!wp_menu.is_local_only);
        assert_eq!(wp_menu.link_url.as_deref(), Some("https://fabushi.app/docs"));
    });

    // ------------------------------------------------------------------------
    // Part B: BrowserWorkspace::open_new_background_tab preserves active tab & fingerprint isolation
    // ------------------------------------------------------------------------
    let tmp = TempDir::new().expect("tempdir");
    let data_dir = tmp.path().join("bot_browser_bg");
    let engine_root = tmp.path().join("shared_engine_bg");
    std::fs::create_dir_all(&data_dir).expect("mkdir data_dir");
    std::fs::create_dir_all(&engine_root).expect("mkdir engine_root");

    let default_host = CefEngineHost::new_with_engine_root(data_dir.join("cef_engine"), &engine_root);
    let mgr = Arc::new(FingerprintProfileManager::open_default(&data_dir).expect("open fp mgr"));
    let rec = mgr
        .create_profile(bot_browser::CreateFingerprintProfileInput {
            name: Some("Isolated Profile".to_string()),
            bot_accessible: Some(true),
            ..Default::default()
        })
        .expect("create fp profile");
    let pid = rec.spec.profile_id.clone();

    let pool = Arc::new(CefEngineHostPool::new(&data_dir, &engine_root));
    let bridges = Arc::new(ProxyBridgeManager::new());
    let pooled_host = pool
        .get_or_create_host(&pid, &rec.spec.locale_geo.locale)
        .expect("create pooled host");
    let registry = Arc::new(BrowserSessionRegistry::new());
    let palette = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3b82f6, 14, 10);

    let workspace = cx.new(|wcx| {
        let mut w = BrowserWorkspace::new(
            BrowserWorkspaceConfig {
                data_dir: data_dir.clone(),
                account_scope_slug: None,
                client: None,
                session_registry: Arc::clone(&registry),
                orchestrator: None,
                cef_host: Some(Arc::clone(&default_host)),
                local_fabushi: None,
                unlocked_vault_key: None,
                tokio_handle: None,
                palette,
                language_id: "zh-CN".to_string(),
                preferred_engine: "cef".to_string(),
            },
            wcx,
        );
        w.set_fingerprint_runtime(Arc::clone(&mgr), Arc::clone(&bridges), Arc::clone(&pool));
        w
    });

    let fp_tid = pooled_host.open_tab_with_options(
        "https://chatgpt.com/c/isolated",
        OpenTabOptions::default()
            .with_agent_driven(false)
            .with_profile_id(&pid)
            .with_context(ContextKind::FingerprintProfile {
                profile_id: pid.clone(),
                proxy: None,
                accept_language: Some("en-US,en;q=0.9".to_string()),
            }),
    );
    let fp_backend: Arc<dyn bot_browser::BrowserSessionBackend> =
        Arc::new(CefEngineBackend::new(Arc::clone(&pooled_host), fp_tid));
    registry.set_tab_profile("btab_fp_bg_src", &pid);
    let fp_sess = registry.register_active_backend("btab_fp_bg_src", Arc::clone(&fp_backend));

    workspace.update(cx, |w, wcx| {
        // 1. Default profile tab: open_new_background_tab keeps current active tab focused.
        w.navigate("https://chatgpt.com/", wcx);
        let first_tab_id = w.session.active_tab_id.clone().expect("default active tab");
        let bg_default_id = w
            .open_new_background_tab("https://accounts.google.com/o/oauth2/auth", None, wcx)
            .expect("background tab should open on default profile");
        assert_eq!(
            w.session.active_tab_id.as_deref(),
            Some(first_tab_id.as_str()),
            "opening a background tab must preserve active tab focus"
        );
        assert_ne!(bg_default_id, first_tab_id);
        assert!(!w.is_tab_isolated_fingerprint(&bg_default_id));

        // 2. Isolated fingerprint tab: background tab MUST stay on the same pooled fingerprint host.
        w.sync_live_bot_session(
            "btab_fp_bg_src".to_string(),
            Arc::clone(&fp_backend),
            Arc::clone(&fp_sess),
            Some("https://chatgpt.com/c/isolated".to_string()),
            Some("ChatGPT Isolated".to_string()),
            None,
            None,
            true,
            wcx,
        );
        assert_eq!(w.session.active_tab_id.as_deref(), Some("btab_fp_bg_src"));
        let bg_fp_id = w
            .open_new_background_tab("https://accounts.google.com/signin", None, wcx)
            .expect("background tab should open on pooled fingerprint host");
        assert_eq!(
            w.session.active_tab_id.as_deref(),
            Some("btab_fp_bg_src"),
            "background tab from fingerprint tab must preserve active tab focus"
        );
        assert_eq!(w.tab_profile_id(&bg_fp_id), pid);
        assert!(w.is_tab_isolated_fingerprint(&bg_fp_id));
        assert!(
            Arc::ptr_eq(&w.cef_host_for_tab(&bg_fp_id), &pooled_host),
            "background tab from fingerprint tab must NEVER leak onto default CEF host"
        );
    });

    std::process::exit(0);
}

fn dispatch_headless_target(target: &str) -> ! {
    let target_owned = target.to_string();
    let outer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        Application::headless()
            .with_assets(TelegramAssetSource::new())
            .run(move |cx: &mut App| {
                let inner = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match target_owned.as_str() {
                        #[cfg(unix)]
                        "test_cef_surface_view_transition_and_atomic_visibility_sync" => {
                            run_cef_surface_view_transition_and_atomic_visibility_sync(cx);
                        }
                        #[cfg(unix)]
                        "test_domain_approval_never_preloads_site_queues_approvals_and_syncs_side_panel" => {
                            run_domain_approval_never_preloads_site_queues_approvals_and_syncs_side_panel(cx);
                        }
                        #[cfg(unix)]
                        "test_pooled_fingerprint_cef_host_sync_and_cloud_sync_isolation" => {
                            run_pooled_fingerprint_cef_host_sync_and_cloud_sync_isolation(cx);
                        }
                        #[cfg(unix)]
                        "test_context_menu_link_copy_open_and_background_tab_isolation" => {
                            run_context_menu_link_copy_open_and_background_tab_isolation(cx);
                        }
                        #[cfg(unix)]
                        "test_side_panel_claims_bot_popup_preserving_visibility_and_tab_focused_syncs_workspace" => {
                            run_side_panel_claims_bot_popup_preserving_visibility_and_tab_focused_syncs_workspace(cx);
                        }
                        _ => panic!("unknown headless sync/paste test target: {target_owned}"),
                    }
                }));
                if let Err(payload) = inner {
                    let msg = payload
                        .downcast_ref::<&str>()
                        .copied()
                        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                        .unwrap_or("panic");
                    eprintln!("[headless sync/paste panic] {target_owned}: {msg}");
                    std::process::exit(101);
                }
            });
    }));
    if let Err(payload) = outer {
        let msg = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("panic");
        eprintln!("[headless outer panic] {target}: {msg}");
        std::process::exit(101);
    }
    std::process::exit(0);
}

#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static MACOS_SYNC_PASTE_HEADLESS_ENTRY: extern "C" fn() = macos_sync_paste_headless_entry;

#[cfg(target_os = "macos")]
extern "C" fn macos_sync_paste_headless_entry() {
    if std::env::var(HEADLESS_CHILD_ENV).as_deref() == Ok("1") {
        if let Ok(target) = std::env::var(HEADLESS_TARGET_ENV) {
            dispatch_headless_target(&target);
        }
    }
}

fn run_headless_subprocess(test_fn_name: &str) {
    if std::env::var(HEADLESS_CHILD_ENV).as_deref() == Ok("1") {
        dispatch_headless_target(test_fn_name);
    }
    let cfg_dir = TempDir::new().expect("headless config tempdir");
    let exe = std::env::current_exe().expect("current_exe");
    let output = std::process::Command::new(exe)
        .env(HEADLESS_CHILD_ENV, "1")
        .env(HEADLESS_TARGET_ENV, test_fn_name)
        .env("GPUI_TELEGRAM_CONFIG_DIR", cfg_dir.path())
        .env("GPUI_OFFLINE_TEST", "1")
        .arg("--exact")
        .arg(test_fn_name)
        .arg("--nocapture")
        .output()
        .expect("spawn headless gpui child");
    assert!(
        output.status.success(),
        "headless gpui child failed for {test_fn_name}:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn test_cef_surface_view_transition_and_atomic_visibility_sync() {
    run_headless_subprocess("test_cef_surface_view_transition_and_atomic_visibility_sync");
}

#[cfg(unix)]
#[test]
fn test_domain_approval_never_preloads_site_queues_approvals_and_syncs_side_panel() {
    run_headless_subprocess(
        "test_domain_approval_never_preloads_site_queues_approvals_and_syncs_side_panel",
    );
}

#[cfg(unix)]
#[test]
fn test_pooled_fingerprint_cef_host_sync_and_cloud_sync_isolation() {
    run_headless_subprocess("test_pooled_fingerprint_cef_host_sync_and_cloud_sync_isolation");
}

#[cfg(unix)]
#[test]
fn test_context_menu_link_copy_open_and_background_tab_isolation() {
    run_headless_subprocess("test_context_menu_link_copy_open_and_background_tab_isolation");
}

#[cfg(unix)]
#[test]
fn test_side_panel_claims_bot_popup_preserving_visibility_and_tab_focused_syncs_workspace() {
    run_headless_subprocess(
        "test_side_panel_claims_bot_popup_preserving_visibility_and_tab_focused_syncs_workspace",
    );
}

#[cfg(unix)]
fn run_side_panel_claims_bot_popup_preserving_visibility_and_tab_focused_syncs_workspace(
    cx: &mut App,
) {
    let tmp = TempDir::new().expect("tempdir");
    let client = Arc::new(TelegramClient::new(ClientConfig::default()));
    let shell = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client, cx);
        s.preferences_dir = tmp.path().to_path_buf();
        s.preferences.browser.auto_open_agent_pages = true;
        s.is_authenticated = true;
        s.session_sync.user_id = Some(42);
        s.active_panel = ActiveWorkspacePanel::Chats;
        s
    });

    let png = make_test_png(32, 24, [0x22, 0x66, 0xCC, 0xFF]);
    shell.update(cx, |s, scx| {
        s.stage.update(scx, |st, _| {
            st.active_chat_id = Some(777);
        });

        let bw = s.ensure_browser_workspace_background(scx);
        let opener_backend = Arc::new(LiveSyncMockBackend::new(
            "https://mp.weixin.qq.com/cgi-bin/home",
            "公众号",
            png.clone(),
        ));
        let popup_backend = Arc::new(LiveSyncMockBackend::new(
            "https://mp.weixin.qq.com/cgi-bin/appmsg?action=edit&type=video",
            "发表视频",
            png.clone(),
        ));

        s.bot_browser
            .browser_registry
            .register_active_backend("atab_7972892581", opener_backend);
        s.bot_browser.browser_registry.set_tab_visibility(
            "atab_7972892581",
            Some(777),
            true,
        );
        s.bot_browser
            .browser_registry
            .register_backend("atab_pop_video_2", popup_backend);
        s.bot_browser.browser_registry.set_tab_visibility(
            "atab_pop_video_2",
            Some(777),
            true,
        );

        // Add both a bot-visible popup tab AND a user-opened private tab to BrowserWorkspace.
        bw.update(scx, |w, wcx| {
            w.session.tabs.push(
                fabushi_desktop::views::browser::BrowserTabEntry::new(
                    "atab_7972892581",
                    "https://mp.weixin.qq.com/cgi-bin/home",
                    None,
                    None,
                    "default",
                ),
            );
            w.session.tabs.push(
                fabushi_desktop::views::browser::BrowserTabEntry::new(
                    "atab_pop_video_2",
                    "https://mp.weixin.qq.com/cgi-bin/appmsg?action=edit&type=video",
                    None,
                    None,
                    "default",
                ),
            );
            w.session.tabs.push(
                fabushi_desktop::views::browser::BrowserTabEntry::new(
                    "tab_user_private",
                    "https://bank.private.example/",
                    None,
                    None,
                    "default",
                ),
            );
            w.session.active_tab_id = Some("atab_pop_video_2".to_string());
            wcx.notify();
        });

        // Open the side panel Browser pane (matching real user/bot chat side-panel state).
        s.bot_fusion.side_panel.state.open = true;
        s.bot_fusion.side_panel.active_top_tab = Some(SidePanelPaneKind::Browser);

        // 1. `claim_new_side_browser_tab_if_unowned` MUST preserve `bot_visible = true`
        //    for bot-visible popup tabs while keeping user tabs `bot_visible = false`!
        s.claim_new_side_browser_tab_if_unowned(scx);
        assert_eq!(
            s.bot_browser
                .browser_registry
                .tab_visibility("atab_pop_video_2")
                .map(|v| v.bot_visible),
            Some(true),
            "claiming a bot-visible popup tab into the side panel must NEVER flip bot_visible to false"
        );
        assert_eq!(
            s.bot_browser
                .browser_registry
                .tab_visibility("tab_user_private")
                .map(|v| v.bot_visible),
            Some(false),
            "claiming a user-opened private tab must remain bot_visible = false"
        );

        // 2. `BrowserAutomationEvent::TabFocused` activates the tab in BrowserWorkspace
        //    and registers it in the side panel without clearing `bot_visible = true`.
        s.apply_browser_automation_event(
            BrowserAutomationEvent::TabFocused {
                session_id: "atab_pop_video_2".to_string(),
                url: Some(
                    "https://mp.weixin.qq.com/cgi-bin/appmsg?action=edit&type=video".to_string(),
                ),
                title: Some("发表视频".to_string()),
            },
            scx,
        );
        assert_eq!(
            s.bot_browser
                .browser_registry
                .tab_visibility("atab_pop_video_2")
                .map(|v| v.bot_visible),
            Some(true),
            "TabFocused event must preserve bot_visible = true"
        );
        assert!(
            s.bot_fusion
                .side_panel
                .browser_tab_ids
                .iter()
                .any(|id| id == "atab_pop_video_2"),
            "side panel must include the focused popup tab"
        );
        assert_eq!(
            bw.read(scx).session.active_tab_id.as_deref(),
            Some("atab_pop_video_2"),
            "BrowserWorkspace must focus the switched popup tab"
        );
    });

    std::process::exit(0);
}

#[test]
fn test_desktop_local_ipc_routes_browser_rpc_to_live_registry_and_enforces_trust_boundary() {
    use fabushi_remote_engine::ipc::LocalIpcHandler;
    use fabushi_agent::hermes::browser_session::BrowserSessionRegistry;
    use fabushi_client::TelegramClient;
    use fabushi_desktop::views::app_shell::desktop_ipc_host::{
        DesktopBrowserRpcAdapter, DesktopLocalIpcHandler,
    };
    use fabushi_proto::remote_control_contracts::LocalIpcRequest;

    let tmp = TempDir::new().expect("tempdir");
    let client = Arc::new(
        TelegramClient::open_with_dir(fabushi_client::ClientConfig::default(), tmp.path())
            .expect("open isolated TelegramClient"),
    );
    let ipc = DesktopLocalIpcHandler::new(client);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    rt.block_on(async {
        let mk_req = |id: &str, method: &str, params: serde_json::Value| LocalIpcRequest {
            jsonrpc: "2.0".to_string(),
            id: id.to_string(),
            method: method.to_string(),
            params,
        };

        // 1. Without an attached browser RPC runtime, browser.* fails closed with `browser_unavailable`
        //    (never `method_not_found`, never fake success).
        let unattached = ipc
            .handle(mk_req("req-unattached", "browser.status", serde_json::json!({})))
            .await;
        assert!(!unattached.success);
        assert_eq!(
            unattached.error.as_ref().map(|e| e.code.as_str()),
            Some("browser_unavailable")
        );

        // 2. Attach live DesktopBrowserRpcAdapter backed by BrowserSessionRegistry + mock tab.
        let registry = Arc::new(BrowserSessionRegistry::new());
        registry.set_page_ledger_dir(tmp.path().join("ledger"));
        let backend = Arc::new(LiveSyncMockBackend::new(
            "https://docs.example.com/start",
            "Docs",
            Vec::new(),
        ));
        registry.register_active_backend("atab_desktop_1", backend);

        let adapter = Arc::new(DesktopBrowserRpcAdapter::new(
            tmp.path().join("browser_rpc"),
            "user-99",
            Arc::clone(&registry),
            None,
            None,
            None,
        ));
        ipc.set_browser_rpc(Some(adapter));

        // 3. `browser.status` reports live desktop session count & connected status.
        let status = ipc
            .handle(mk_req("req-status", "browser.status", serde_json::json!({})))
            .await;
        assert!(status.success, "browser.status failed: {:?}", status.error);
        let res = status.data.expect("status data");
        assert_eq!(res["desktop_session_count"], 1);
        assert_eq!(res["connected"], true);

        // 4. Untrusted privilege spoofing fields MUST fail closed with `permission_denied`.
        let spoofed = ipc
            .handle(mk_req(
                "req-spoof",
                "browser.spaces",
                serde_json::json!({ "action": "list", "allowedRoots": ["/"], "bypassPolicy": true }),
            ))
            .await;
        assert!(!spoofed.success);
        assert_eq!(
            spoofed.error.as_ref().map(|e| e.code.as_str()),
            Some("permission_denied")
        );

        // 5. `browser.spaces` create -> hand_off -> claim -> finish synchronizes Desktop BrowserSessionRegistry!
        let created = ipc
            .handle(mk_req(
                "req-space-create",
                "browser.spaces",
                serde_json::json!({ "action": "create", "name": "Desktop IPC Audit" }),
            ))
            .await;
        assert!(created.success, "browser.spaces create failed: {:?}", created.error);
        let sp_id = created
            .data
            .as_ref()
            .and_then(|v| v["space"]["space_id"].as_str())
            .expect("space_id")
            .to_string();
        assert!(
            registry.get_task_space(&sp_id).is_some(),
            "Desktop BrowserSessionRegistry must mirror TaskSpace created via Local IPC"
        );

        let handed = ipc
            .handle(mk_req(
                "req-space-handoff",
                "browser.spaces",
                serde_json::json!({ "action": "hand_off", "space_id": sp_id }),
            ))
            .await;
        assert!(handed.success, "hand_off failed: {:?}", handed.error);
        assert_eq!(
            registry.get_task_space(&sp_id).map(|r| r.status),
            Some("user_control".to_string())
        );

        // 6. `browser.snapshot` falls back cleanly onto Desktop's live registered tab.
        let snap = ipc
            .handle(mk_req(
                "req-snap",
                "browser.snapshot",
                serde_json::json!({ "scope": "viewport" }),
            ))
            .await;
        assert!(snap.success, "browser.snapshot failed: {:?}", snap.error);
        assert_eq!(
            snap.data.as_ref().and_then(|v| v["source"].as_str()),
            Some("desktop_cef")
        );

        // 7. `browser.emergency_stop` halts active Desktop sessions cleanly.
        let stop = ipc
            .handle(mk_req(
                "req-stop",
                "browser.emergency_stop",
                serde_json::json!({ "reason": "operator halt" }),
            ))
            .await;
        assert!(stop.success, "emergency_stop failed: {:?}", stop.error);
        assert_eq!(
            stop.data
                .as_ref()
                .and_then(|v| v["stopped_desktop_sessions"].as_u64()),
            Some(1)
        );
    });
}
