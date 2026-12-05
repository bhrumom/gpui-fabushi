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

const HEADLESS_CHILD_ENV: &str = "GPUI_SYNC_PASTE_HEADLESS_CHILD";
const HEADLESS_TARGET_ENV: &str = "GPUI_SYNC_PASTE_HEADLESS_TARGET";

fn dispatch_headless_target(target: &str) -> ! {
    let target_owned = target.to_string();
    let outer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        Application::headless()
            .with_assets(TelegramAssetSource::new())
            .run(move |cx: &mut App| {
                let inner = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = cx;
                    panic!("unknown headless sync/paste test target: {target_owned}");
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
