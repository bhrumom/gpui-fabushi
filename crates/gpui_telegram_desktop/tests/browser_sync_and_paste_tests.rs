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
use gpui::{App, AppContext, Application, ClipboardItem, Entity, Image, ImageFormat as GpuiImageFormat};
use gpui_telegram_agent::hermes::browser_session::BrowserAutomationEvent;
use gpui_telegram_client::{ClientConfig, TelegramClient};
use gpui_telegram_desktop::theme::TelegramAssetSource;
use gpui_telegram_desktop::views::composer::clipboard_image::{
    extract_image_paths_from_clipboard_item, is_image_path,
};
use gpui_telegram_desktop::views::composer::composer_ui::ComposerBarAction;
use gpui_telegram_desktop::views::drawer::inspector_tabs::OpenBotInspectorAction;
use gpui_telegram_desktop::views::openbot::side_panel::SidePanelPaneKind;
use gpui_telegram_desktop::views::shell::{ActiveWorkspacePanel, AppShell};
use gpui_telegram_desktop::views::stage::cards::bot_assist_card::cached_png_render_image;
use gpui_telegram_desktop::views::stage::cards::{
    BotAssistCardAction, BotAssistCardModel, MessageContent,
};
use gpui_telegram_desktop::views::stage::rich_meta::{
    lookup_local_media_path, register_local_media_path, resolve_image_source,
};
use gpui_telegram_desktop::views::{CanonicalComposer, KeyAction};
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
    qr.set_status(AssistCardStatus::Expired, Some("二维码轮询已超时".to_string()));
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
    assert_eq!(composer.stage_attachments(vec![img1.clone(), img2.clone()]), 2);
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

const HEADLESS_CHILD_ENV: &str = "GPUI_SYNC_PASTE_HEADLESS_CHILD";
const HEADLESS_TARGET_ENV: &str = "GPUI_SYNC_PASTE_HEADLESS_TARGET";

fn dispatch_headless_target(target: &str) -> ! {
    let target_owned = target.to_string();
    let outer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        Application::headless()
            .with_assets(TelegramAssetSource::new())
            .run(move |cx: &mut App| {
                let inner = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match target_owned.as_str() {
                        "test_browser_live_preview_bot_profile_sync_and_clipboard_paste_e2e" => {
                            body_browser_live_preview_bot_profile_sync_and_clipboard_paste_e2e(cx);
                        }
                        "test_v2110_native_browser_side_panel_live_cef_inline_address_and_control_mode_e2e" => {
                            body_v2110_native_browser_side_panel_live_cef_inline_address_and_control_mode_e2e(cx);
                        }
                        "test_codex_smart_search_browser_fit_and_takeover_preview_e2e" => {
                            body_codex_smart_search_browser_fit_and_takeover_preview_e2e(cx);
                        }
                        "test_v2121_cef_respawn_rebind_and_tab_interactivity_isolation_e2e" => {
                            body_v2121_cef_respawn_rebind_and_tab_interactivity_isolation_e2e(cx);
                        }
                        "test_v2127_fullscreen_bot_browser_does_not_switch_displayed_page_e2e" => {
                            body_v2127_fullscreen_bot_browser_does_not_switch_displayed_page_e2e(cx);
                        }
                        other => panic!("unknown headless sync/paste test target: {other}"),
                    }
                }));
                match inner {
                    Ok(()) => std::process::exit(0),
                    Err(payload) => {
                        let msg = payload
                            .downcast_ref::<&str>()
                            .copied()
                            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                            .unwrap_or("panic");
                        eprintln!("[headless sync/paste panic] {target_owned}: {msg}");
                        std::process::exit(101);
                    }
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

#[test]
fn test_browser_live_preview_bot_profile_sync_and_clipboard_paste_e2e() {
    run_headless_subprocess("test_browser_live_preview_bot_profile_sync_and_clipboard_paste_e2e");
}

fn body_browser_live_preview_bot_profile_sync_and_clipboard_paste_e2e(cx: &mut App) {
    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = Arc::new(TelegramClient::new(cfg));
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client.clone(), cx);
        s.is_authenticated = true;
        s
    });

    // Select active 1-on-1 bot chat 88 with an existing incoming bot message so chat stream
    // receives inline BrowserLivePreview card without flipping into group-chat mode.
    shell.update(cx, |s, scx| {
        s.stage.update(scx, |st, _| {
            st.set_chat(88, "Bot 88", "online", "B8", 0xEF4444);
            st.is_bot_chat = true;
            st.is_group_chat = false;
            st.add_incoming_message(8800, "准备打开内置浏览器…");
        });
    });

    // 0. OpenBot alignment: routine page navigation (`needs_takeover: false`) MUST NOT spam a
    //    `BrowserLivePreview` chat card into the transcript; instead it syncs BrowserWorkspace
    //    (auto-opening the right side panel if `auto_open_agent_pages` is on, or surfacing as an
    //    unseen tab for `ConversationBrowserTabNotice` when closed).
    let routine_png = make_test_png(64, 40, [0x22, 0x66, 0xEE, 0xFF]);
    let routine_sid = "chat_88_routine_browse".to_string();
    let routine_backend: Arc<dyn BrowserSessionBackend> = Arc::new(LiveSyncMockBackend::new(
        "https://www.baidu.com/",
        "百度一下，你就知道",
        routine_png.clone(),
    ));
    let _routine_sess = shell
        .read(cx)
        .bot_browser
        .browser_registry
        .register_active_backend(routine_sid.clone(), routine_backend);

    shell.update(cx, |s, scx| {
        s.preferences.browser.auto_open_agent_pages = false;
        s.apply_browser_automation_event(
            BrowserAutomationEvent::FrameUpdated {
                session_id: routine_sid.clone(),
                url: "https://www.baidu.com/".to_string(),
                title: "百度一下，你就知道".to_string(),
                png_bytes: routine_png.clone(),
                status_label: "运行中 · 已打开页面".to_string(),
                needs_takeover: false,
                takeover_reason: None,
            },
            scx,
        );
    });
    {
        let s = shell.read(cx);
        let stage = s.stage.read(cx);
        assert!(
            !stage.messages.iter().any(|m| matches!(
                &m.content,
                MessageContent::LocalBotAssistCard(card)
                    if matches!(card.payload, AssistCardPayload::BrowserLivePreview { .. })
            )),
            "OpenBot alignment: routine browser navigation (needs_takeover=false) must NOT insert a chat-stream BrowserLivePreview card"
        );
        assert!(!stage.is_effective_group_chat());
        assert!(!stage.has_pending_browser_takeover());
        let bw = s.browser_workspace().unwrap().read(cx);
        assert!(
            bw.session.unseen_tabs().iter().any(|t| t.id == routine_sid),
            "when browser side panel is closed, routine bot tab must be tracked in unseen_tabs() for ConversationBrowserTabNotice"
        );
    }

    let live_png = make_test_png(64, 40, [0x14, 0xA8, 0x58, 0xFF]);
    let session_id = "chat_88_mp_login".to_string();
    let mock_backend: Arc<dyn BrowserSessionBackend> = Arc::new(LiveSyncMockBackend::new(
        "https://mp.weixin.qq.com/",
        "微信公众平台",
        live_png.clone(),
    ));

    // 1. Register live bot browser session and emit takeover FrameUpdated + TakeoverRequested
    let _session = shell
        .read(cx)
        .bot_browser
        .browser_registry
        .register_active_backend(session_id.clone(), mock_backend);

    shell.update(cx, |s, scx| {
        s.preferences.browser.auto_open_agent_pages = true;
        s.apply_browser_automation_event(
            BrowserAutomationEvent::FrameUpdated {
                session_id: session_id.clone(),
                url: "https://mp.weixin.qq.com/".to_string(),
                title: "微信公众平台".to_string(),
                png_bytes: live_png.clone(),
                status_label: "等待中 · 须采取行动".to_string(),
                needs_takeover: true,
                takeover_reason: Some("请扫码登录微信公众号".to_string()),
            },
            scx,
        );
        s.apply_browser_automation_event(
            BrowserAutomationEvent::TakeoverRequested {
                session_id: session_id.clone(),
                reason: "请扫码登录微信公众号".to_string(),
                paused_at_step: 1,
                takeover_reason: None,
            },
            scx,
        );
    });

    // Verify Chat stream received OpenBot inline BrowserTakeoverCard (preserving PNG bytes!)
    // and did NOT misclassify the 1-on-1 bot DM as a group chat (which would replace the top
    // bot avatar with `#` and render group avatars/names next to every bubble).
    {
        let s = shell.read(cx);
        let stage = s.stage.read(cx);
        assert!(
            !stage.is_effective_group_chat(),
            "BrowserLivePreview card (sender_id=0) must not flip a 1-on-1 bot chat into group mode"
        );
        assert!(
            stage.has_pending_browser_takeover(),
            "active takeover card must set has_pending_browser_takeover() so tab notice is suppressed"
        );
        if let Some(snap) = s.capture_profile_avatar_snapshot(cx) {
            assert!(
                !snap.is_group && snap.is_bot,
                "header/profile avatar snapshot must preserve bot DM identity instead of group `#`"
            );
        }
        let has_live_card = stage.messages.iter().any(|m| {
            matches!(
                &m.content,
                MessageContent::LocalBotAssistCard(card)
                    if matches!(
                        &card.payload,
                        AssistCardPayload::BrowserLivePreview {
                            session_id: sid,
                            status_label,
                            png_bytes,
                            status: AssistCardStatus::AwaitingUser,
                            ..
                        } if sid == &session_id
                            && status_label == "等待中 · 须采取行动"
                            && !png_bytes.is_empty()
                    )
            )
        });
        assert!(
            has_live_card,
            "chat transcript must contain inline BrowserTakeoverCard with preserved live PNG bytes"
        );
    }

    // Verify Built-in BrowserWorkspace AND Bot Profile (ContextInspector) are synchronized
    {
        let s = shell.read(cx);
        let bw = s
            .browser_workspace()
            .expect("BrowserWorkspace must be synchronized automatically")
            .read(cx);
        assert_eq!(bw.current_url, "https://mp.weixin.qq.com/");
        assert_eq!(bw.page_title, "微信公众平台");
        assert!(
            bw.cdp_surface()
                .and_then(|surf| surf.read(cx).rendered_image())
                .is_some(),
            "CdpViewportSurface must hold the synchronized Frame-1 RenderImage"
        );

        let insp = s.inspector.read(cx);
        let synced = &insp.synced_browser;
        assert_eq!(synced.active_url, "https://mp.weixin.qq.com/");
        assert_eq!(synced.active_title, "微信公众平台");
        assert!(synced.needs_takeover);
        assert!(
            synced.preview_image.is_some(),
            "Bot Profile synced browser card must receive live preview thumbnail"
        );
        assert!(!synced.tabs.is_empty());
    }

    // 2. Clicking chat card `打开` (`OpenBrowserPreview`) opens Right Side Panel in live interactive preview mode
    let takeover_card_id = format!("browser_live_{session_id}");
    shell.update(cx, |s, scx| {
        s.handle_bot_assist_card_action(
            BotAssistCardAction::OpenBrowserPreview {
                card_id: takeover_card_id.clone(),
                session_id: session_id.clone(),
                target_url: "https://mp.weixin.qq.com/".to_string(),
            },
            scx,
        );
    });
    {
        let s = shell.read(cx);
        assert_eq!(s.active_panel, ActiveWorkspacePanel::Chats);
        assert_eq!(
            s.bot_fusion.side_panel.active_top_tab,
            Some(SidePanelPaneKind::Browser)
        );
        let bw = s.browser_workspace().unwrap().read(cx);
        assert!(
            bw.is_workspace_occluded(),
            "workspace occlusion invariant must remain true while in Side Panel preview"
        );
        assert!(
            bw.is_cdp_surface_visible(),
            "interactive CdpViewportSurface must be active while Side Panel preview is open"
        );
    }

    // 2b. Clicking OpenBot `我已完成` (`CompleteBrowserTakeover`) resolves the takeover card cleanly
    shell.update(cx, |s, scx| {
        s.handle_bot_assist_card_action(
            BotAssistCardAction::CompleteBrowserTakeover {
                card_id: takeover_card_id.clone(),
                session_id: session_id.clone(),
            },
            scx,
        );
    });
    {
        let stage = shell.read(cx).stage.read(cx);
        assert!(
            !stage.has_pending_browser_takeover(),
            "CompleteBrowserTakeover must resolve pending takeover state"
        );
        assert_eq!(
            stage.find_bot_assist_card(&takeover_card_id).map(|c| c.status()),
            Some(AssistCardStatus::Completed)
        );
    }

    // 2c. Clicking OpenBot `取消` (`CancelBrowserTakeover`) on a subsequent takeover resolves it to Cancelled
    let cancel_sid = "chat_88_cancel_test".to_string();
    let cancel_card_id = format!("browser_live_{cancel_sid}");
    shell.update(cx, |s, scx| {
        s.apply_browser_automation_event(
            BrowserAutomationEvent::TakeoverRequested {
                session_id: cancel_sid.clone(),
                reason: "请完成验证".to_string(),
                paused_at_step: 2,
                takeover_reason: None,
            },
            scx,
        );
        s.handle_bot_assist_card_action(
            BotAssistCardAction::CancelBrowserTakeover {
                card_id: cancel_card_id.clone(),
                session_id: cancel_sid.clone(),
            },
            scx,
        );
    });
    {
        let stage = shell.read(cx).stage.read(cx);
        assert_eq!(
            stage.find_bot_assist_card(&cancel_card_id).map(|c| c.status()),
            Some(AssistCardStatus::Cancelled)
        );
    }

    // 3. Bot Profile actions: `OpenBuiltInBrowser` enters full built-in browser; `OpenBrowserPreview` returns to Side Panel
    shell.update(cx, |s, scx| {
        s.inspector.update(scx, |insp, _| {
            insp.pending_openbot_action = Some(OpenBotInspectorAction::OpenBuiltInBrowser {
                session_id: Some(session_id.clone()),
            });
        });
        s.drain_and_handle_openbot_inspector_action(scx);
    });
    assert_eq!(shell.read(cx).active_panel, ActiveWorkspacePanel::Browser);

    shell.update(cx, |s, scx| {
        s.active_panel = ActiveWorkspacePanel::Chats;
        s.inspector.update(scx, |insp, _| {
            insp.pending_openbot_action = Some(OpenBotInspectorAction::OpenBrowserPreview {
                session_id: Some(session_id.clone()),
            });
        });
        s.drain_and_handle_openbot_inspector_action(scx);
    });
    assert_eq!(
        shell.read(cx).bot_fusion.side_panel.active_top_tab,
        Some(SidePanelPaneKind::Browser)
    );
    assert!(shell
        .read(cx)
        .browser_workspace()
        .unwrap()
        .read(cx)
        .is_cdp_surface_visible());

    // 4. Clipboard image paste (ClipboardEntry::Image + file:// URI + plain text rejection)
    //    -> composer staging & cleanup
    let paste_png = make_test_png(28, 28, [0xFA, 0x64, 0x10, 0xFF]);
    let gpui_img = Image::from_bytes(GpuiImageFormat::Png, paste_png);
    let img_item = ClipboardItem::new_image(&gpui_img);
    let pasted_paths = extract_image_paths_from_clipboard_item(&img_item);
    assert_eq!(
        pasted_paths.len(),
        1,
        "extract_image_paths_from_clipboard_item must extract GPUI ClipboardEntry::Image into a staged PNG"
    );
    assert!(pasted_paths[0].is_file());
    assert!(is_image_path(&pasted_paths[0]));

    // Plain text clipboard items must NOT be hijacked as image pastes
    let plain_text_item = ClipboardItem::new_string("普通文本内容 https://example.com".to_string());
    assert!(extract_image_paths_from_clipboard_item(&plain_text_item).is_empty());

    // file:// URI pointing to an existing PNG file must resolve cleanly
    let uri_item = ClipboardItem::new_string(format!("file://{}", pasted_paths[0].display()));
    assert_eq!(
        extract_image_paths_from_clipboard_item(&uri_item),
        pasted_paths
    );

    let composer_ent = shell.read(cx).composer.clone();
    composer_ent.update(cx, |comp, _| {
        assert_eq!(comp.stage_attachments(pasted_paths.clone()), 1);
        assert_eq!(comp.editor.attachments.len(), 1);
        assert_eq!(comp.handle_enter(false), KeyAction::SendMessage);
        comp.set_text("粘贴的截图");
        comp.submit_primary();
        assert_eq!(comp.pending_attached_files, Some(pasted_paths.clone()));
        assert_eq!(comp.pending_attached_caption.as_deref(), Some("粘贴的截图"));
    });

    // Zero temp accumulation: explicitly clean up the staged pasted PNG file
    for p in pasted_paths {
        let _ = std::fs::remove_file(p);
    }
}

// ============================================================================
// 5. v2.1.10 Native Browser Side Panel & Full View UX Regression Tests
// ============================================================================

#[test]
fn test_v2110_native_browser_compact_host_label_and_full_view_dock_defaults() {
    use gpui_telegram_desktop::views::app_shell::shell_bot_fusion::{
        browser_compact_host_label, FullViewBotDockMode, OpenBotRightSidePanelState,
    };

    assert_eq!(
        browser_compact_host_label(
            "https://github.com/bhrumom/fabushi-chrome-extension/releases/tag/v0.6.23"
        ),
        "github.com"
    );
    assert_eq!(
        browser_compact_host_label("https://www.google.com/search?q=gpui"),
        "google.com"
    );
    assert_eq!(
        browser_compact_host_label("https://mp.weixin.qq.com/cgi-bin/home"),
        "mp.weixin.qq.com"
    );
    assert_eq!(browser_compact_host_label("about:blank"), "");
    assert_eq!(browser_compact_host_label("   "), "");

    // Entering Full View from Browser pane collapses Bot dock to subtle bottom-right MinimizedIcon (图3)
    let mut sp = OpenBotRightSidePanelState::default();
    sp.open_pane(SidePanelPaneKind::Browser);
    sp.enter_full_view();
    assert!(sp.state.maximized);
    assert_eq!(sp.full_view_bot_dock_mode, FullViewBotDockMode::MinimizedIcon);

    // Entering Full View from New Tab still preserves ComposerBar for Muse alignment tests
    let mut sp_new = OpenBotRightSidePanelState::default();
    sp_new.open_new_tab_page();
    sp_new.enter_full_view();
    assert!(sp_new.state.maximized);
    assert_eq!(sp_new.full_view_bot_dock_mode, FullViewBotDockMode::ComposerBar);
}

#[test]
fn test_v2110_native_browser_side_panel_live_cef_inline_address_and_control_mode_e2e() {
    run_headless_subprocess(
        "test_v2110_native_browser_side_panel_live_cef_inline_address_and_control_mode_e2e",
    );
}

fn body_v2110_native_browser_side_panel_live_cef_inline_address_and_control_mode_e2e(cx: &mut App) {
    use bot_browser::engine::CefEngineBackend;
    use bot_browser::BrowserControlMode;
    use gpui_telegram_desktop::views::app_shell::shell_bot_fusion::FullViewBotDockMode;
    use gpui_telegram_desktop::views::browser::BrowserEngineKind;

    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = Arc::new(TelegramClient::new(cfg));
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client.clone(), cx);
        s.is_authenticated = true;
        s
    });

    // 1. Opening Browser in Side Panel activates live native CEF surface immediately (图1)
    shell.update(cx, |s, scx| {
        s.open_unified_side_panel_pane(SidePanelPaneKind::Browser, scx);
    });
    {
        let s = shell.read(cx);
        assert_eq!(s.active_panel, ActiveWorkspacePanel::Chats);
        assert!(s.is_side_panel_browser_visible());
        let bw = s
            .browser_workspace()
            .expect("BrowserWorkspace must exist")
            .read(cx);
        assert!(
            bw.is_side_panel_preview_active(),
            "Side Panel Browser must activate live native preview immediately on open"
        );
        assert!(bw.is_cdp_surface_visible());
        assert_eq!(bw.active_engine, BrowserEngineKind::CefEngine);
        assert!(bw.cef_surface().is_some());
        assert!(
            bw.cef_host().is_ui_visible(),
            "CefEngineHost ui_visible must be true while Side Panel Browser is shown (prevents blank X.com / dropped frames)"
        );
        assert!(
            bw.cef_surface().unwrap().read(cx).is_visible(),
            "CefEngineSurface visible must be true while Side Panel Browser is shown (prevents frozen frames & dead reload)"
        );
    }

    // 1b. Modal occlusion over Side Panel pauses CEF visibility, and clearing it immediately resumes
    if let Some(bw_ent) = shell.read(cx).browser_workspace().cloned() {
        bw_ent.update(cx, |bw, wcx| bw.set_side_panel_occluded(true, wcx));
        {
            let bw = bw_ent.read(cx);
            assert!(!bw.cef_host().is_ui_visible());
            assert!(!bw.cef_surface().unwrap().read(cx).is_visible());
        }
        bw_ent.update(cx, |bw, wcx| bw.set_side_panel_occluded(false, wcx));
        {
            let bw = bw_ent.read(cx);
            assert!(bw.cef_host().is_ui_visible());
            assert!(bw.cef_surface().unwrap().read(cx).is_visible());
        }
        // Reload in Side Panel keeps CEF visible and immediately updates active tab loading state
        bw_ent.update(cx, |bw, wcx| bw.reload(wcx));
        {
            let bw = bw_ent.read(cx);
            assert!(bw.is_loading);
            assert!(bw.session.active_tab().is_some_and(|t| t.loading));
            assert!(bw.cef_host().is_ui_visible());
            assert!(bw.cef_surface().unwrap().read(cx).is_visible());
        }
    }

    // 2. Inline address bar editing right inside Side Panel (focus, Escape blur, Enter navigate in-place)
    shell.update(cx, |s, scx| {
        s.focus_side_panel_browser_address("https://google.com", scx);
        assert!(s.bot_fusion.side_panel.browser_address_focused);
        assert_eq!(s.bot_fusion.side_panel.browser_url_draft, "https://google.com");
        s.blur_side_panel_browser_address(scx);
        assert!(!s.bot_fusion.side_panel.browser_address_focused);

        s.focus_side_panel_browser_address("https://google.com", scx);
        s.bot_fusion.side_panel.browser_url_draft =
            "https://github.com/bhrumom/gpui-telegram".to_string();
        s.submit_side_panel_browser_address(scx);
    });
    {
        let s = shell.read(cx);
        assert!(!s.bot_fusion.side_panel.browser_address_focused);
        assert_eq!(
            s.active_panel,
            ActiveWorkspacePanel::Chats,
            "inline Side Panel address submit must navigate in-place without leaving Chats"
        );
        let bw = s.browser_workspace().unwrap().read(cx);
        assert_eq!(bw.current_url, "https://github.com/bhrumom/gpui-telegram");
    }

    // 3. Full View expand (图3): MinimizedIcon bottom-right dock, Bot switch pauses, tab return resumes
    shell.update(cx, |s, scx| {
        s.toggle_unified_side_panel_maximize(scx);
    });
    {
        let s = shell.read(cx);
        assert!(s.bot_fusion.side_panel.state.maximized);
        assert_eq!(
            s.bot_fusion.side_panel.full_view_bot_dock_mode,
            FullViewBotDockMode::MinimizedIcon
        );
        assert!(s.browser_workspace().unwrap().read(cx).is_side_panel_preview_active());
    }
    shell.update(cx, |s, scx| {
        s.switch_full_view_to_bot(scx);
    });
    assert!(!shell.read(cx).browser_workspace().unwrap().read(cx).is_side_panel_preview_active());
    shell.update(cx, |s, scx| {
        s.switch_full_view_to_tabs(scx);
    });
    assert!(
        shell.read(cx).browser_workspace().unwrap().read(cx).is_side_panel_preview_active(),
        "returning from Bot to Browser tab in Full View must re-activate live browser surface"
    );

    // 4. Shared CefEngineHost live bot session preserves CefEngine (zero downgrade to RustCdp)
    //    AND control_mode() clears stale AiControlling once automation_session returns to Idle.
    let (shared_host, bot_tab_id, session) = shell.update(cx, |s, _| {
        let host = s.ensure_cef_host();
        let tab_id = host.open_tab("https://github.com/bhrumom/gpui-telegram/releases", false, false);
        let backend: Arc<dyn BrowserSessionBackend> =
            Arc::new(CefEngineBackend::new(Arc::clone(&host), tab_id));
        let sess = s
            .bot_browser
            .browser_registry
            .register_active_backend("bot_shared_cef_session".to_string(), backend);
        (host, tab_id, sess)
    });
    let png = make_test_png(48, 32, [0x20, 0x60, 0xCC, 0xFF]);
    let backend_for_attach: Arc<dyn BrowserSessionBackend> =
        Arc::new(CefEngineBackend::new(Arc::clone(&shared_host), bot_tab_id));

    let bw_ent = shell.read(cx).browser_workspace().cloned().unwrap();
    bw_ent.update(cx, |bw, wcx| {
        bw.attach_live_bot_session(
            "bot_shared_cef_session".to_string(),
            backend_for_attach,
            session.clone(),
            Some("https://github.com/bhrumom/gpui-telegram/releases".to_string()),
            Some("Releases · gpui-telegram".to_string()),
            Some(png),
            Some(BrowserControlMode::AiControlling {
                active_step: 1,
                status_text: "Checking release".to_string(),
            }),
            wcx,
        );
    });
    {
        let bw = bw_ent.read(cx);
        assert_eq!(
            bw.active_engine,
            BrowserEngineKind::CefEngine,
            "shared CefEngineHost bot session must stay on native CefEngine instead of downgrading to RustCdp"
        );
        let surf_tid = bw.cef_surface().expect("cef_surface").read(cx).tab_id();
        assert_eq!(
            surf_tid, bot_tab_id,
            "cef_surface must bind directly to the live bot CEF tab ID"
        );
    }

    // Stale AiControlling clears immediately once automation_session transitions to Idle
    session.user_cancel_ai();
    assert_eq!(session.control_mode(), BrowserControlMode::Idle);
    assert_eq!(
        bw_ent.read(cx).control_mode(),
        BrowserControlMode::Idle,
        "BrowserWorkspace::control_mode must not stay stuck in AiControlling after automation finishes"
    );
}

#[test]
fn test_codex_smart_search_browser_fit_and_takeover_preview_e2e() {
    run_headless_subprocess("test_codex_smart_search_browser_fit_and_takeover_preview_e2e");
}

fn body_codex_smart_search_browser_fit_and_takeover_preview_e2e(cx: &mut App) {
    use bot_browser::engine::CefEngineBackend;
    use gpui_telegram_desktop::views::openbot::side_panel::BROWSER_SIDE_PANEL_DEFAULT;

    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = Arc::new(TelegramClient::new(cfg));
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client.clone(), cx);
        s.is_authenticated = true;
        s
    });

    // 1. Smart-routing search: typing "微信" in New Tab omnibox routes directly to Google web search
    //    in the Browser pane (NOT empty Files pane) and opens Browser at Codex-aligned width (440px).
    shell.update(cx, |s, scx| {
        s.bot_fusion.side_panel.open_new_tab_page();
        s.bot_fusion.side_panel.new_tab_search_query = "微信".to_string();
        s.bot_fusion.side_panel.new_tab_search_focused = true;
        s.submit_side_panel_new_tab_search(scx);
    });
    {
        let s = shell.read(cx);
        assert_eq!(
            s.bot_fusion.side_panel.active_top_tab,
            Some(SidePanelPaneKind::Browser),
            "natural-language search query '微信' must route to Browser pane, not Files"
        );
        assert!(
            s.bot_fusion.side_panel.state.width_px >= BROWSER_SIDE_PANEL_DEFAULT,
            "Browser side panel must default to comfortable Codex-aligned width (>= {BROWSER_SIDE_PANEL_DEFAULT}px)"
        );
        let bw = s.browser_workspace().expect("BrowserWorkspace created").read(cx);
        assert!(
            bw.current_url.starts_with("https://www.google.com/search?q="),
            "expected Google search URL, got '{}'",
            bw.current_url
        );
    }

    // 2. Direct domain / localhost routing in New Tab omnibox opens URL directly in Browser.
    shell.update(cx, |s, scx| {
        s.bot_fusion.side_panel.open_new_tab_page();
        s.bot_fusion.side_panel.new_tab_search_query = "mp.weixin.qq.com".to_string();
        s.submit_side_panel_new_tab_search(scx);
    });
    {
        let s = shell.read(cx);
        assert_eq!(s.bot_fusion.side_panel.active_top_tab, Some(SidePanelPaneKind::Browser));
        let bw = s.browser_workspace().unwrap().read(cx);
        assert_eq!(bw.current_url, "https://mp.weixin.qq.com");
    }

    // 3. Explicit file prefix ("file:季度报告") routes to Files pane with filter populated.
    shell.update(cx, |s, scx| {
        s.bot_fusion.side_panel.open_new_tab_page();
        s.bot_fusion.side_panel.new_tab_search_query = "file:季度报告".to_string();
        s.submit_side_panel_new_tab_search(scx);
    });
    {
        let s = shell.read(cx);
        assert_eq!(s.bot_fusion.side_panel.active_top_tab, Some(SidePanelPaneKind::Files));
        assert_eq!(s.bot_fusion.side_panel.files_filter_draft, "季度报告");
    }

    // 4. TakeoverRequested MUST preserve screenshot PNG bytes from FrameUpdated (never wipe to black)
    //    AND when arriving alone with a live CEF BGRA frame, must populate the takeover card preview!
    let chat_id: u64 = 778899;
    let sid = format!("bot_browser_chat_{chat_id}_wechat");
    let png = make_test_png(64, 40, [0x22, 0xAA, 0x55, 0xFF]);

    let (shared_host, bot_tid) = shell.update(cx, |s, scx| {
        s.stage.update(scx, |st, _| {
            st.active_chat_id = Some(chat_id);
        });
        let host = s.ensure_cef_host();
        let tid = host.open_tab("https://mp.weixin.qq.com/", false, true);
        let backend: Arc<dyn BrowserSessionBackend> =
            Arc::new(CefEngineBackend::new(Arc::clone(&host), tid));
        let _sess = s
            .bot_browser
            .browser_registry
            .register_active_backend(sid.clone(), backend);
        (host, tid)
    });

    shell.update(cx, |s, scx| {
        s.apply_browser_automation_event(
            BrowserAutomationEvent::FrameUpdated {
                session_id: sid.clone(),
                url: "https://mp.weixin.qq.com/".to_string(),
                title: "微信公众平台".to_string(),
                png_bytes: png.clone(),
                status_label: "等待中 · 须采取行动".to_string(),
                needs_takeover: true,
                takeover_reason: Some("请扫码登录微信公众号".to_string()),
            },
            scx,
        );
        // Subsequent TakeoverRequested MUST NOT overwrite png_bytes with Vec::new()!
        s.apply_browser_automation_event(
            BrowserAutomationEvent::TakeoverRequested {
                session_id: sid.clone(),
                reason: "请扫码登录微信公众号".to_string(),
                paused_at_step: 2,
                takeover_reason: None,
            },
            scx,
        );
    });

    let card_id = format!("browser_live_{sid}");
    {
        let st = shell.read(cx).stage.read(cx);
        let card = st
            .find_bot_assist_card(&card_id)
            .expect("BrowserTakeoverCard must exist in chat stage");
        match &card.payload {
            AssistCardPayload::BrowserLivePreview {
                target_url,
                page_title,
                png_bytes,
                status,
                ..
            } => {
                assert_eq!(target_url, "https://mp.weixin.qq.com/");
                assert_eq!(page_title, "微信公众平台");
                assert_eq!(
                    png_bytes, &png,
                    "TakeoverRequested must preserve FrameUpdated PNG preview bytes instead of wiping to black"
                );
                assert_eq!(*status, AssistCardStatus::AwaitingUser);
            }
            other => panic!("expected BrowserLivePreview card, got {other:?}"),
        }
    }

    // 5. Even without a prior FrameUpdated, TakeoverRequested must grab a live CEF BGRA frame
    //    synchronously so the preview box is never black/blank.
    let sid2 = format!("bot_browser_chat_{chat_id}_wechat_direct");
    let tid2 = shared_host.open_tab("https://mp.weixin.qq.com/cgi-bin/loginpage", false, true);
    shared_host
        .tab_surface(tid2)
        .expect("cef surface")
        .push_bgra(1, 8, 8, vec![0xEE; 8 * 8 * 4]);
    shell.update(cx, |s, scx| {
        let backend: Arc<dyn BrowserSessionBackend> =
            Arc::new(CefEngineBackend::new(Arc::clone(&shared_host), tid2));
        let _ = s
            .bot_browser
            .browser_registry
            .register_active_backend(sid2.clone(), backend);
        s.apply_browser_automation_event(
            BrowserAutomationEvent::TakeoverRequested {
                session_id: sid2.clone(),
                reason: "请完成登录".to_string(),
                paused_at_step: 1,
                takeover_reason: None,
            },
            scx,
        );
    });
    let card_id2 = format!("browser_live_{sid2}");
    {
        let st = shell.read(cx).stage.read(cx);
        let card = st
            .find_bot_assist_card(&card_id2)
            .expect("direct TakeoverRequested card must exist");
        match &card.payload {
            AssistCardPayload::BrowserLivePreview {
                png_bytes,
                target_url,
                ..
            } => {
                assert!(
                    !png_bytes.is_empty() && png_bytes.starts_with(&[0x89, b'P', b'N', b'G']),
                    "TakeoverRequested must synchronously capture live CEF BGRA frame into PNG preview"
                );
                assert_eq!(target_url, "https://mp.weixin.qq.com/cgi-bin/loginpage");
            }
            other => panic!("expected BrowserLivePreview card, got {other:?}"),
        }
    }
    let _ = bot_tid;
}

// ============================================================================
// 6. v2.1.21 Single-Tab Freeze Root-Cause & Adaptive Viewport Regression Tests
// ============================================================================

#[test]
fn test_map_point_cef_surface_with_frame_letterboxed_and_adaptive() {
    use gpui::{bounds, point, px, size};
    use gpui_telegram_desktop::views::browser::map_point_cef_surface_with_frame;

    let pane = bounds(point(px(100.0), px(50.0)), size(px(440.0), px(800.0)));

    // 1. Matching adaptive aspect ratio (880x1600 @ 2x inside 440x800 pane) maps 1:1 to CSS pts.
    let (cx, cy) = map_point_cef_surface_with_frame(
        point(px(320.0), px(450.0)),
        pane,
        None,
        Some((880, 1600)),
        Some((440.0, 800.0)),
    );
    assert!((cx - 220.0).abs() < 0.5, "expected x=220, got {cx}");
    assert!((cy - 400.0).abs() < 0.5, "expected y=400, got {cy}");

    // 2. Transient letterboxed 1280x800 frame (aspect 1.6) inside 440x800 pane (aspect 0.55):
    //    ObjectFit::Contain draws 440x275 centered vertically at y_off = 262.5 (window y = 312.5..587.5).
    let (top_x, top_y) = map_point_cef_surface_with_frame(
        point(px(320.0), px(312.5)),
        pane,
        None,
        Some((1280, 800)),
        Some((1280.0, 800.0)),
    );
    assert!((top_x - 640.0).abs() < 1.0, "expected x=640, got {top_x}");
    assert!(top_y.abs() < 1.0, "top edge of letterboxed frame must map to y=0, got {top_y}");

    let (mid_x, mid_y) = map_point_cef_surface_with_frame(
        point(px(320.0), px(450.0)),
        pane,
        None,
        Some((1280, 800)),
        Some((1280.0, 800.0)),
    );
    assert!((mid_x - 640.0).abs() < 1.0, "expected x=640, got {mid_x}");
    assert!((mid_y - 400.0).abs() < 1.0, "center of letterboxed frame must map to y=400, got {mid_y}");

    let (bot_x, bot_y) = map_point_cef_surface_with_frame(
        point(px(540.0), px(587.5)),
        pane,
        None,
        Some((1280, 800)),
        Some((1280.0, 800.0)),
    );
    assert!((bot_x - 1280.0).abs() < 1.0, "expected x=1280, got {bot_x}");
    assert!((bot_y - 800.0).abs() < 1.0, "bottom edge of letterboxed frame must map to y=800, got {bot_y}");
}

#[test]
fn test_v2121_cef_respawn_rebind_and_tab_interactivity_isolation_e2e() {
    run_headless_subprocess("test_v2121_cef_respawn_rebind_and_tab_interactivity_isolation_e2e");
}

fn body_v2121_cef_respawn_rebind_and_tab_interactivity_isolation_e2e(cx: &mut App) {
    use bot_browser::engine::CefEngineBackend;
    use bot_browser::BrowserControlMode;

    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = Arc::new(TelegramClient::new(cfg));
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client.clone(), cx);
        s.is_authenticated = true;
        s
    });

    // Open side-panel Browser pane so CefEngineSurface is visible & active.
    shell.update(cx, |s, scx| {
        s.open_unified_side_panel_pane(SidePanelPaneKind::Browser, scx);
    });

    let bot_sid = "bot_browser_chat_42_v2121".to_string();
    let (shared_host, bot_tid, session) = shell.update(cx, |s, _| {
        let host = s.ensure_cef_host();
        let tid = host.open_tab("https://mp.weixin.qq.com/cgi-bin/home", false, true);
        let backend: Arc<dyn BrowserSessionBackend> =
            Arc::new(CefEngineBackend::new(Arc::clone(&host), tid));
        let sess = s
            .bot_browser
            .browser_registry
            .register_active_backend(bot_sid.clone(), backend);
        (host, tid, sess)
    });

    // 1. Attach live bot session in AiControlling -> cef_surface must lock input & mark UI-attached.
    session.control_gate().start_ai("Reading draft");
    let bw_ent = shell.read(cx).browser_workspace().cloned().unwrap();
    let backend_for_attach: Arc<dyn BrowserSessionBackend> =
        Arc::new(CefEngineBackend::new(Arc::clone(&shared_host), bot_tid));
    bw_ent.update(cx, |bw, wcx| {
        bw.attach_live_bot_session(
            bot_sid.clone(),
            backend_for_attach,
            session.clone(),
            Some("https://mp.weixin.qq.com/cgi-bin/home".to_string()),
            Some("微信公众平台".to_string()),
            None,
            Some(BrowserControlMode::AiControlling {
                active_step: 1,
                status_text: "Reading draft".to_string(),
            }),
            wcx,
        );
    });
    assert!(
        shared_host.is_tab_ui_attached(bot_tid),
        "attached bot CEF tab must be marked UI-attached to prevent 180s idle reap"
    );
    {
        let surf = bw_ent.read(cx).cef_surface().unwrap().read(cx);
        assert!(
            !surf.is_interactive_enabled(),
            "AiControlling mode must lock pointer/key input on CefEngineSurface"
        );
    }

    // 2. TakeoverRequested via AppShell must immediately unlock CefEngineSurface interactivity.
    session.control_gate().request_takeover("请扫码登录");
    shell.update(cx, |s, scx| {
        s.apply_browser_automation_event(
            BrowserAutomationEvent::TakeoverRequested {
                session_id: bot_sid.clone(),
                reason: "请扫码登录".to_string(),
                paused_at_step: 2,
                takeover_reason: None,
            },
            scx,
        );
    });
    {
        let surf = bw_ent.read(cx).cef_surface().unwrap().read(cx);
        assert!(
            surf.is_interactive_enabled(),
            "TakeoverRequested must unlock CefEngineSurface so user can interact immediately"
        );
    }

    // 3. Re-entering AiControlling locks bot tab, then opening a regular user tab MUST clear
    //    stale bot control_mode and unlock CefEngineSurface on the user tab (cross-tab isolation).
    session.control_gate().start_ai("Publishing");
    shell.update(cx, |s, scx| {
        s.apply_browser_automation_event(
            BrowserAutomationEvent::ControlModeChanged {
                session_id: bot_sid.clone(),
                mode: BrowserControlMode::AiControlling {
                    active_step: 3,
                    status_text: "Publishing".to_string(),
                },
            },
            scx,
        );
    });
    assert!(
        !bw_ent.read(cx).cef_surface().unwrap().read(cx).is_interactive_enabled(),
        "bot tab should be locked again during AiControlling"
    );

    let user_tab_id = bw_ent.update(cx, |bw, wcx| {
        bw.open_new_tab(Some("https://example.com/user-tab"), None, false, None, wcx)
            .expect("open user tab")
    });
    {
        let bw = bw_ent.read(cx);
        assert_eq!(
            bw.control_mode(),
            BrowserControlMode::Idle,
            "opening a regular user tab must detach stale bot control_mode"
        );
        assert!(
            bw.cef_surface().unwrap().read(cx).is_interactive_enabled(),
            "regular user tab must remain fully interactive even while background bot session is active"
        );
    }

    // 4. `CefEngineSurface::sync_latest_frame` MUST detect a replaced `TabSurfaceFrame` after
    //    `respawn_tab` on the exact same `tab_id` even when generation restarts at 1!
    let surf_ent = bw_ent.read(cx).cef_surface().cloned().unwrap();
    let user_cef_tid = surf_ent.read(cx).tab_id();
    shared_host
        .tab_surface(user_cef_tid)
        .expect("initial user surface")
        .push_bgra(1, 8, 8, vec![0x11; 8 * 8 * 4]);
    let updated_initial = surf_ent.update(cx, |s, scx| s.sync_latest_frame(scx));
    assert!(updated_initial, "initial BGRA frame must render");
    assert_eq!(surf_ent.read(cx).frame_generation(), 1);

    assert!(shared_host.respawn_tab(user_cef_tid, None));
    shared_host
        .tab_surface(user_cef_tid)
        .expect("respawned user surface")
        .push_bgra(1, 12, 12, vec![0x99; 12 * 12 * 4]);
    let updated_after_respawn = surf_ent.update(cx, |s, scx| s.sync_latest_frame(scx));
    assert!(
        updated_after_respawn,
        "sync_latest_frame must detect Arc::ptr_eq change after respawn_tab even when generation==1"
    );
    assert_eq!(surf_ent.read(cx).frame_pixel_size(), Some((12, 12)));

    // 5. Switching back to bot tab whose CEF tab was closed resurrects it cleanly via reload/activate.
    shared_host.close_tab(bot_tid);
    assert!(!shared_host.is_tab_alive(bot_tid));
    let activated = bw_ent.update(cx, |bw, wcx| bw.activate_tab(&bot_sid, wcx));
    assert!(activated);
    assert!(
        shared_host.is_tab_alive(bot_tid),
        "activating a tab whose underlying CEF tab was closed must auto-resurrect it"
    );
    let _ = user_tab_id;
}

// ============================================================================
// 7. v2.1.27 Fullscreen Bot Browser Non-Switching & Fullscreen Bot Avatar Activity
// ============================================================================

#[test]
fn test_v2127_should_activate_bot_browser_tab_in_ui_matrix() {
    // Same tab already active -> always update in place.
    assert!(AppShell::should_activate_bot_browser_tab_in_ui(
        true,
        true,
        false,
        Some("bot_sess_1"),
        "bot_sess_1",
        false,
    ));
    // Fullscreen mode viewing another tab (even untouched tab_1) -> NEVER steal focus.
    assert!(!AppShell::should_activate_bot_browser_tab_in_ui(
        true,
        true,
        false,
        Some("tab_1"),
        "bot_sess_1",
        true,
    ));
    assert!(!AppShell::should_activate_bot_browser_tab_in_ui(
        true,
        true,
        false,
        Some("user_tab_2"),
        "bot_sess_1",
        false,
    ));
    // Full built-in browser panel viewing another tab -> NEVER steal focus.
    assert!(!AppShell::should_activate_bot_browser_tab_in_ui(
        false,
        false,
        true,
        Some("tab_1"),
        "bot_sess_1",
        true,
    ));
    // Split-screen open on a user tab -> do not steal focus.
    assert!(!AppShell::should_activate_bot_browser_tab_in_ui(
        true,
        false,
        false,
        Some("user_tab_2"),
        "bot_sess_1",
        false,
    ));
    // Split-screen open with only untouched placeholder tab_1 -> ok to replace placeholder.
    assert!(AppShell::should_activate_bot_browser_tab_in_ui(
        true,
        false,
        false,
        Some("tab_1"),
        "bot_sess_1",
        true,
    ));
    // Side panel completely closed -> ok to keep background workspace pointed at latest bot tab.
    assert!(AppShell::should_activate_bot_browser_tab_in_ui(
        false,
        false,
        false,
        Some("tab_1"),
        "bot_sess_1",
        false,
    ));
}

#[test]
fn test_v2127_fullscreen_bot_browser_does_not_switch_displayed_page_e2e() {
    run_headless_subprocess("test_v2127_fullscreen_bot_browser_does_not_switch_displayed_page_e2e");
}

fn body_v2127_fullscreen_bot_browser_does_not_switch_displayed_page_e2e(cx: &mut App) {
    use bot_browser::engine::CefEngineBackend;
    use bot_browser::BrowserControlMode;
    use openbot_contracts::avatar::{AgentStepActivity, AvatarMood};

    let mut cfg = ClientConfig::default();
    cfg.server_url = "http://127.0.0.1:9".to_string();
    let client = Arc::new(TelegramClient::new(cfg));
    let _rt = client.runtime().enter();

    let shell: Entity<AppShell> = cx.new(|cx| {
        let mut s = AppShell::new_with_client(client.clone(), cx);
        s.is_authenticated = true;
        s.preferences.browser.auto_open_agent_pages = true;
        s
    });

    // 1. Enter fullscreen mode with Browser open on the user's initial Google tab (`tab_1`).
    shell.update(cx, |s, scx| {
        s.stage.update(scx, |st, _| {
            st.active_chat_id = Some(99);
            st.chat_title = "公司报税".to_string();
            st.is_bot_chat = true;
            st.bot_activity_state = "browsing".to_string();
            st.bot_activity_detail = Some("正在查看页面结果...".to_string());
        });
        s.open_unified_side_panel_pane(SidePanelPaneKind::Browser, scx);
        s.bot_fusion.side_panel.state.maximized = true;
        s.bot_fusion.side_panel.browser_page_tabs_shown = true;
    });

    // Verify fullscreen floating bot dock avatar snapshot matches the chat header's live activity.
    {
        let snap = shell
            .read(cx)
            .capture_full_view_bot_dock_avatar_snapshot(cx);
        assert_eq!(snap.chat_id, 99);
        assert_eq!(snap.bot_name, "公司报税");
        assert!(snap.is_bot && snap.is_working);
        assert_eq!(snap.mood, AvatarMood::Working);
        assert_eq!(snap.activity, Some(AgentStepActivity::Browsing));
        assert_eq!(
            snap.activity_label.as_deref(),
            Some("正在查看页面结果...")
        );
    }

    let bw_ent = shell.read(cx).browser_workspace().cloned().unwrap();
    let initial_user_tab_id = bw_ent
        .read(cx)
        .session
        .active_tab_id
        .clone()
        .expect("initial active user tab");
    let initial_user_cef_tid = bw_ent
        .read(cx)
        .cef_surface()
        .expect("cef surface")
        .read(cx)
        .tab_id();
    let initial_user_url = bw_ent.read(cx).current_url.clone();

    // 2. Register a bot CEF session on a second tab (`etax.chinatax.gov.cn`) and fire ALL
    //    automation events (`StepStarted`, `StepCompleted`, `FrameUpdated`, `ControlModeChanged`,
    //    `TakeoverRequested`) while the user is viewing `tab_1` in fullscreen mode.
    let bot_sid = "local_chat_99_bot_tax".to_string();
    let (shared_host, bot_cef_tid, bot_sess) = shell.update(cx, |s, _| {
        let host = s.ensure_cef_host();
        let tid = host.open_tab("https://etax.chinatax.gov.cn/", false, true);
        let backend: Arc<dyn BrowserSessionBackend> =
            Arc::new(CefEngineBackend::new(Arc::clone(&host), tid));
        let sess = s
            .bot_browser
            .browser_registry
            .register_active_backend(bot_sid.clone(), backend);
        (host, tid, sess)
    });
    assert_ne!(
        bot_cef_tid, initial_user_cef_tid,
        "bot session must run on its own CEF tab"
    );

    bot_sess.control_gate().start_ai("Reading tax page");
    let png = make_test_png(32, 24, [0x11, 0x77, 0xCC, 0xFF]);
    shell.update(cx, |s, scx| {
        s.apply_browser_automation_event(
            BrowserAutomationEvent::StepStarted {
                session_id: bot_sid.clone(),
                step_index: 0,
                operation: "browser_navigate".to_string(),
                locator: None,
                url: Some("https://etax.chinatax.gov.cn/".to_string()),
            },
            scx,
        );
        s.apply_browser_automation_event(
            BrowserAutomationEvent::FrameUpdated {
                session_id: bot_sid.clone(),
                url: "https://etax.chinatax.gov.cn/".to_string(),
                title: "自然人电子税务局".to_string(),
                png_bytes: png.clone(),
                status_label: "运行中 · 读取页面".to_string(),
                needs_takeover: false,
                takeover_reason: None,
            },
            scx,
        );
        s.apply_browser_automation_event(
            BrowserAutomationEvent::ControlModeChanged {
                session_id: bot_sid.clone(),
                mode: BrowserControlMode::AiControlling {
                    active_step: 1,
                    status_text: "Reading tax page".to_string(),
                },
            },
            scx,
        );
        let _ = shared_host.navigate(bot_cef_tid, "https://etax.chinatax.gov.cn/web/home", false);
        s.apply_browser_automation_event(
            BrowserAutomationEvent::StepCompleted {
                session_id: bot_sid.clone(),
                step_index: 0,
                operation: "browser_snapshot".to_string(),
                duration_ms: 120,
                locator: None,
                url: Some("https://etax.chinatax.gov.cn/web/home".to_string()),
            },
            scx,
        );
        s.apply_browser_automation_event(
            BrowserAutomationEvent::TakeoverRequested {
                session_id: bot_sid.clone(),
                reason: "请扫码登录".to_string(),
                paused_at_step: 1,
                takeover_reason: None,
            },
            scx,
        );
    });

    // Assert the user's currently displayed tab, CEF surface, URL, and interactivity were NOT touched!
    {
        let bw = bw_ent.read(cx);
        assert_eq!(
            bw.session.active_tab_id.as_deref(),
            Some(initial_user_tab_id.as_str()),
            "bot browser operations in fullscreen mode must NOT switch active_tab_id away from user's page"
        );
        assert_eq!(
            bw.cef_surface().unwrap().read(cx).tab_id(),
            initial_user_cef_tid,
            "bot browser operations in fullscreen mode must NOT switch CefEngineSurface tab_id"
        );
        assert_eq!(
            bw.current_url, initial_user_url,
            "user's displayed URL must not be overwritten by background bot session"
        );
        assert_eq!(
            bw.control_mode(),
            BrowserControlMode::Idle,
            "user's active tab must stay Idle (interactive) while bot runs on a background tab"
        );
        assert!(
            bw.cef_surface().unwrap().read(cx).is_interactive_enabled(),
            "user's active tab surface must remain interactive while bot runs in background"
        );
        let bot_tab = bw
            .session
            .tab_by_id(&bot_sid)
            .expect("bot tab must still be registered in background tab strip");
        assert_eq!(bot_tab.url, "https://etax.chinatax.gov.cn/web/home");
        assert_eq!(bot_tab.title, "自然人电子税务局");
        assert!(
            shared_host.is_tab_ui_attached(bot_cef_tid),
            "background bot CEF tab must stay UI-attached so it is not idle-reaped"
        );
    }

    // 3. While in fullscreen viewing Bot chat (`full_view_showing_bot = true`) or another pane
    //    (`Files`), bot `FrameUpdated` with `auto_open_agent_pages = true` MUST NOT hijack the
    //    currently displayed fullscreen page back to `Browser`.
    shell.update(cx, |s, scx| {
        s.bot_fusion.side_panel.full_view_showing_bot = true;
        s.apply_browser_automation_event(
            BrowserAutomationEvent::FrameUpdated {
                session_id: bot_sid.clone(),
                url: "https://etax.chinatax.gov.cn/web/declare".to_string(),
                title: "自然人电子税务局 · 综合所得申报".to_string(),
                png_bytes: png.clone(),
                status_label: "运行中".to_string(),
                needs_takeover: false,
                takeover_reason: None,
            },
            scx,
        );
    });
    assert!(
        shell.read(cx).bot_fusion.side_panel.full_view_showing_bot,
        "bot FrameUpdated must not yank fullscreen user out of Bot chat view"
    );

    shell.update(cx, |s, scx| {
        s.open_unified_side_panel_pane(SidePanelPaneKind::Files, scx);
        s.bot_fusion.side_panel.state.maximized = true;
        s.apply_browser_automation_event(
            BrowserAutomationEvent::FrameUpdated {
                session_id: bot_sid.clone(),
                url: "https://etax.chinatax.gov.cn/web/declare2".to_string(),
                title: "自然人电子税务局 · 零申报".to_string(),
                png_bytes: png,
                status_label: "运行中".to_string(),
                needs_takeover: false,
                takeover_reason: None,
            },
            scx,
        );
    });
    assert_eq!(
        shell.read(cx).bot_fusion.side_panel.active_top_tab,
        Some(SidePanelPaneKind::Files),
        "bot FrameUpdated must not yank fullscreen user out of Files pane"
    );

    // 4. When the user EXPLICITLY clicks the bot's tab, it activates cleanly onto `bot_cef_tid`.
    let activated = bw_ent.update(cx, |bw, wcx| bw.activate_tab(&bot_sid, wcx));
    assert!(activated);
    {
        let bw = bw_ent.read(cx);
        assert_eq!(bw.session.active_tab_id.as_deref(), Some(bot_sid.as_str()));
        assert_eq!(bw.cef_surface().unwrap().read(cx).tab_id(), bot_cef_tid);
    }
}



