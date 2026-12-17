//! Split-pane `BrowserWorkspace` GPUI view refactored to OpenCode's browser architecture:
//! - Top bar: Multi-tab strip + OpenCode 44px Toolbar (Back/Forward/Reload, left-elided punycode
//!   address bar with Site Info & inline Zoom `%` badge, Element Picker / Inspect, `...` Options).
//! - Stacked OpenCode Bars: Refusal notice (500ms guard), Failure notice, Blocked Pop-up bar,
//!   Site Permission bar, Find in Page bar, Device Emulation toolbar.
//! - Primary Engine: Out-of-process OpenCode CEF 156 sidecar (`CefEngineSurface`, native BGRA8
//!   zero-PNG rendering), with fallback to `CdpViewportSurface` (`RustCdp`) and `EmbeddedWkWebView`.
//! - Right Collapsible Inspector: Tabs for Copilot, Recorder, Session, App Store, and Design Mode.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use bot_browser::browser_sync::{
    BrowserTabsSyncPayload, SyncedBrowserTab, SyncedClosedBrowserTab,
    browser_cookies_to_wire_cookies,
};
use bot_browser::e2ee_sync::UnlockedUserVaultKey;
use bot_browser::engine::{CefEngineHost, CefEngineHostPool, CefHostUiEvent, EngineStatus};
use bot_browser::orchestrator::BotBrowserOrchestrator;
use bot_browser::{
    import_cookies_from_chrome_sqlite, import_cookies_from_text, probe_local_chrome_cookies,
    ActionOutcome, AutomationScriptApp, BotBrowserError, BrowserBackendKind, BrowserControlMode,
    BrowserCookie, BrowserPerformanceMetrics, BrowserProfileStore, BrowserSessionBackend,
    BrowserSnapshot, ChromeImportOptions, ChromeImportProbe, CredentialMeta, CredentialVault,
    CredentialVaultSecretResolver, FingerprintProfileManager, KeyInputEvent, LocalStorageMap,
    NavigationResult, NormalizedOrigin, OffscreenFrameBuffer, PointerInputEvent,
    ProxyBridgeManager, ScriptAppMetadata,
    ScriptReplayReport, SemanticLocator, SnapshotCaptureOptions, SystemChromeKeyProvider,
    VaultSecretResolver,
};
use chrono::Utc;
use futures::channel::{mpsc, oneshot};
use futures::StreamExt;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_agent::fabushi_bot::FabushiBotHost;
use gpui_telegram_agent::hermes::browser_session::{
    BrowserAutomationEvent, BrowserAutomationSession, BrowserSessionRegistry,
    OriginApprovalDecision,
};
use gpui_telegram_agent::hermes::toolsets::ToolsetId;
use gpui_telegram_agent::hermes::HermesTurnRequest;
use gpui_telegram_client::{HttpClientError, TelegramClient};
use gpui_telegram_proto::automation_apps::{
    InstalledAutomationApp, RecordAutomationRunRequest,
};
use parking_lot::RwLock as SyncRwLock;

#[cfg(target_os = "macos")]
use crate::components::bots::wkwebview_automation::{
    should_allow_wkwebview_user_focus, should_blur_wkwebview_dom_on_focus_yield,
};
#[cfg(target_os = "macos")]
use crate::components::bots::{
    EmbeddedWkWebView, RecordedDomEvent, WkWebViewConfig, WkWebViewEvent,
};
use crate::components::ui::sanitize_paste_text;
use crate::theme::TdesktopThemePalette;
use crate::views::browser::agent_overlay::AgentOverlayState;
use crate::views::browser::design_mode::{
    render_design_mode_overlay, render_design_mode_tab, BrowserDataMutationKind,
    BrowserWorkspaceEvent, DesignHandoffTarget, DesignModePanelState,
};
use crate::views::browser::fingerprint_panel::render_fingerprint_or_session_tab;
use crate::views::browser::fingerprint_state::FingerprintStudioState;
use crate::views::browser::login_import::LoginImportPopoverState;
use crate::views::browser::openbot_session::{
    browser_address_url, browser_completion, browser_display_url, browser_suggestions,
    format_teach_message_for_chat, BrowserDockUiState, BrowserHistoryEntry, BrowserSuggestion,
    BrowserTabEntry, BrowserTabOwner, BrowserTeachUiState, BrowserViewCommand,
    OpenBotBrowserSession, TabPlacement, BROWSER_HISTORY_LIMIT, BROWSER_NEW_TAB_URL,
};
use crate::views::browser::opencode_chrome::OpenCodeBrowserUiState;
use crate::views::browser::recorder_panel::{
    format_locator_summary, render_copilot_tab, render_recorder_tab, BrowserLogLevel,
    ChromeProbeUiState, RecorderPanelState,
};
use crate::views::browser::store_panel::{render_store_tab, StorePanelState};
use crate::views::browser::task_spaces::{TaskSpaceStatus, TaskSpacesState};
use crate::views::browser::{
    decode_png_to_render_image, map_point_contain, BrowserEngineKind, CdpViewportSurface,
    CefEngineSurface, CefEngineSurfaceEvent,
};
use crate::views::tdesktop_theme::tr_str;

const DEFAULT_BROWSER_SESSION_ID: &str = "browser_tab_1";
const MAX_VAULT_COOKIE_BUNDLE_BYTES: usize = 512 * 1024;

static FALLBACK_WORKSPACE_TOKIO_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

pub(crate) fn resolve_browser_tokio_handle(
    preferred: Option<&tokio::runtime::Handle>,
) -> tokio::runtime::Handle {
    if let Some(h) = preferred {
        return h.clone();
    }
    if let Ok(h) = tokio::runtime::Handle::try_current() {
        return h;
    }
    FALLBACK_WORKSPACE_TOKIO_RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("gpui-browser-workspace")
                .enable_all()
                .build()
                .expect("build fallback Tokio runtime for BrowserWorkspace")
        })
        .handle()
        .clone()
}

pub(crate) async fn run_on_tokio<F, T>(handle: &tokio::runtime::Handle, fut: F) -> Result<T, String>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    handle.spawn(async move {
        let out = fut.await;
        let _ = tx.send(out);
    });
    rx.await
        .map_err(|_| "browser Tokio task dropped before completion".to_string())
}

type NavBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Fair `tokio::sync::Mutex<()>` serializer for `navigate`/`go_back`/`go_forward`/`reload`
/// across `CdpViewportSurface` and `BrowserSessionRegistry`. UI single-flight coalescing is
/// handled directly by `BrowserWorkspace` (`pending_cdp_nav`) so AI/script calls through
/// `BrowserSessionRegistry` never get skipped on URL collisions.
pub(crate) struct SingleFlightNavBackend {
    inner: Arc<dyn BrowserSessionBackend>,
    nav_mutex: tokio::sync::Mutex<()>,
}

impl SingleFlightNavBackend {
    pub(crate) fn new(inner: Arc<dyn BrowserSessionBackend>) -> Self {
        Self {
            inner,
            nav_mutex: tokio::sync::Mutex::new(()),
        }
    }

    async fn lock_nav_bounded(
        &self,
        op: &str,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>, BotBrowserError> {
        tokio::time::timeout(std::time::Duration::from_secs(20), self.nav_mutex.lock())
            .await
            .map_err(|_| {
                BotBrowserError::Cdp(format!(
                    "previous browser navigation did not release lock within 20s before {op}"
                ))
            })
    }
}

impl BrowserSessionBackend for SingleFlightNavBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        self.inner.backend_kind()
    }

    fn navigate<'life0, 'life1, 'async_trait>(
        &'life0 self,
        url: &'life1 str,
    ) -> NavBoxFuture<'async_trait, Result<NavigationResult, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let _guard = self.lock_nav_bounded("navigate").await?;
            self.inner.navigate(url).await
        })
    }

    fn go_back<'life0, 'async_trait>(
        &'life0 self,
    ) -> NavBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let _guard = self.lock_nav_bounded("go_back").await?;
            self.inner.go_back().await
        })
    }

    fn go_forward<'life0, 'async_trait>(
        &'life0 self,
    ) -> NavBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let _guard = self.lock_nav_bounded("go_forward").await?;
            self.inner.go_forward().await
        })
    }

    fn reload<'life0, 'async_trait>(
        &'life0 self,
    ) -> NavBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let _guard = self.lock_nav_bounded("reload").await?;
            self.inner.reload().await
        })
    }

    fn current_url<'life0, 'async_trait>(
        &'life0 self,
    ) -> NavBoxFuture<'async_trait, Result<String, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.current_url()
    }

    fn page_title<'life0, 'async_trait>(
        &'life0 self,
    ) -> NavBoxFuture<'async_trait, Result<String, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.page_title()
    }

    fn snapshot_dom<'life0, 'async_trait>(
        &'life0 self,
    ) -> NavBoxFuture<'async_trait, Result<BrowserSnapshot, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.snapshot_dom()
    }

    fn eval_js<'life0, 'life1, 'async_trait>(
        &'life0 self,
        script: &'life1 str,
    ) -> NavBoxFuture<'async_trait, Result<serde_json::Value, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.eval_js(script)
    }

    fn eval_observer_js<'life0, 'life1, 'async_trait>(
        &'life0 self,
        script: &'life1 str,
    ) -> NavBoxFuture<'async_trait, Result<serde_json::Value, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.eval_observer_js(script)
    }

    fn host_observer_events_since(
        &self,
        since_seq: u64,
        limit: usize,
    ) -> Vec<bot_browser::BrowserTransientEvent> {
        self.inner.host_observer_events_since(since_seq, limit)
    }

    fn click_locator<'life0, 'life1, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.click_locator(locator)
    }

    fn hover_locator<'life0, 'life1, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.hover_locator(locator)
    }

    fn fill_locator<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        value: &'life2 str,
        is_secret: bool,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.fill_locator(locator, value, is_secret)
    }

    fn press_key<'life0, 'life1, 'async_trait>(
        &'life0 self,
        key: &'life1 str,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.press_key(key)
    }

    fn press_key_with_options<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        key: &'life1 str,
        locator: Option<&'life2 SemanticLocator>,
        modifiers: u8,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.press_key_with_options(key, locator, modifiers)
    }

    fn scroll<'life0, 'async_trait>(
        &'life0 self,
        delta_x: f64,
        delta_y: f64,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.scroll(delta_x, delta_y)
    }

    fn wait_for_locator<'life0, 'life1, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        timeout_ms: u64,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.wait_for_locator(locator, timeout_ms)
    }

    fn extract_text_locator<'life0, 'life1, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
    ) -> NavBoxFuture<'async_trait, Result<String, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.extract_text_locator(locator)
    }

    fn upload_sandboxed_files<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        verified_paths: &'life2 [PathBuf],
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.upload_sandboxed_files(locator, verified_paths)
    }

    fn select_option_locator<'life0, 'life1, 'life2, 'life3, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        option_label: Option<&'life2 str>,
        option_value: Option<&'life3 str>,
        option_index: Option<usize>,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        Self: 'async_trait,
    {
        self.inner
            .select_option_locator(locator, option_label, option_value, option_index)
    }

    fn capture_screenshot<'life0, 'async_trait>(
        &'life0 self,
    ) -> NavBoxFuture<'async_trait, Result<Vec<u8>, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.capture_screenshot()
    }

    fn capture_frame_rgba<'life0, 'async_trait>(
        &'life0 self,
    ) -> NavBoxFuture<'async_trait, Result<OffscreenFrameBuffer, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.capture_frame_rgba()
    }

    fn export_cookies<'life0, 'life1, 'async_trait>(
        &'life0 self,
        domain_filter: Option<&'life1 str>,
    ) -> NavBoxFuture<'async_trait, Result<Vec<BrowserCookie>, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.export_cookies(domain_filter)
    }

    fn import_cookies<'life0, 'life1, 'async_trait>(
        &'life0 self,
        cookies: &'life1 [BrowserCookie],
    ) -> NavBoxFuture<'async_trait, Result<usize, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.import_cookies(cookies)
    }

    fn import_local_storage<'life0, 'life1, 'async_trait>(
        &'life0 self,
        storage: &'life1 LocalStorageMap,
    ) -> NavBoxFuture<'async_trait, Result<usize, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.import_local_storage(storage)
    }

    fn export_local_storage<'life0, 'async_trait>(
        &'life0 self,
    ) -> NavBoxFuture<'async_trait, Result<LocalStorageMap, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.export_local_storage()
    }

    fn dispatch_pointer_event<'life0, 'async_trait>(
        &'life0 self,
        event: PointerInputEvent,
    ) -> NavBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.dispatch_pointer_event(event)
    }

    fn dispatch_key_event<'life0, 'async_trait>(
        &'life0 self,
        event: KeyInputEvent,
    ) -> NavBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.dispatch_key_event(event)
    }

    fn performance_metrics(&self) -> BrowserPerformanceMetrics {
        self.inner.performance_metrics()
    }

    fn cdp_bridge(&self) -> Option<&Arc<bot_browser::cdp::CdpBridge>> {
        self.inner.cdp_bridge()
    }

    fn set_viewport<'life0, 'async_trait>(
        &'life0 self,
        width: u32,
        height: u32,
        device_scale_factor: f64,
    ) -> NavBoxFuture<'async_trait, Result<bool, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.set_viewport(width, height, device_scale_factor)
    }

    fn cef_surface_target(&self) -> Option<(Arc<bot_browser::engine::CefEngineHost>, u64)> {
        self.inner.cef_surface_target()
    }

    fn health_report<'life0, 'async_trait>(
        &'life0 self,
    ) -> NavBoxFuture<'async_trait, bot_browser::BrowserHealthReport>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.health_report()
    }

    fn recover<'life0, 'life1, 'async_trait>(
        &'life0 self,
        action: &'life1 str,
    ) -> NavBoxFuture<'async_trait, Result<String, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let _guard = self.lock_nav_bounded("recover").await?;
            self.inner.recover(action).await
        })
    }

    fn snapshot_dom_with_options<'life0, 'life1, 'async_trait>(
        &'life0 self,
        options: &'life1 SnapshotCaptureOptions,
    ) -> NavBoxFuture<'async_trait, Result<BrowserSnapshot, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.snapshot_dom_with_options(options)
    }

    fn inflight_network_count(&self) -> usize {
        self.inner.inflight_network_count()
    }

    fn last_network_activity_ms(&self) -> i64 {
        self.inner.last_network_activity_ms()
    }

    fn handle_js_dialog<'life0, 'life1, 'async_trait>(
        &'life0 self,
        accept: bool,
        prompt_text: Option<&'life1 str>,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.handle_js_dialog(accept, prompt_text)
    }

    fn drag_locator<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        source: &'life1 SemanticLocator,
        target: &'life2 SemanticLocator,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.drag_locator(source, target)
    }

    fn drag_coords<'life0, 'async_trait>(
        &'life0 self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.drag_coords(from_x, from_y, to_x, to_y)
    }

    fn scroll_target_into_view_or_container<'life0, 'life1, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.scroll_target_into_view_or_container(locator)
    }

    fn paste_rich_text<'life0, 'life1, 'life2, 'life3, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        text: &'life2 str,
        html: Option<&'life3 str>,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.paste_rich_text(locator, text, html)
    }

    fn sync_origin_policy(&self, policy: Option<browser_policy::OriginPolicyConfig>) {
        self.inner.sync_origin_policy(policy);
    }

    fn grant_session_allowed_origin(&self, origin: &str) {
        self.inner.grant_session_allowed_origin(origin);
    }

    fn stop_loading_and_probe<'life0, 'async_trait>(
        &'life0 self,
    ) -> NavBoxFuture<'async_trait, Result<bot_browser::NavigationRecoveryReport, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.stop_loading_and_probe()
    }

    fn intercept_unexpected_file_chooser<'life0, 'async_trait>(
        &'life0 self,
        enabled: bool,
    ) -> NavBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.intercept_unexpected_file_chooser(enabled)
    }

    fn page_fetch<'life0, 'life1, 'life2, 'life3, 'life4, 'async_trait>(
        &'life0 self,
        url: &'life1 str,
        method: &'life2 str,
        headers: &'life3 std::collections::HashMap<String, String>,
        body: Option<&'life4 str>,
    ) -> NavBoxFuture<'async_trait, Result<bot_browser::PageFetchResponse, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        'life4: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.page_fetch(url, method, headers, body)
    }

    fn evaluate_readonly_isolated<'life0, 'life1, 'async_trait>(
        &'life0 self,
        expression: &'life1 str,
    ) -> NavBoxFuture<'async_trait, Result<bot_browser::ReadOnlyEvalResult, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.evaluate_readonly_isolated(expression)
    }

    fn click_locator_with_options<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        options: &'life2 bot_browser::ClickOptions,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.click_locator_with_options(locator, options)
    }

    fn click_coords_with_options<'life0, 'life1, 'async_trait>(
        &'life0 self,
        x: f64,
        y: f64,
        options: &'life1 bot_browser::ClickOptions,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.click_coords_with_options(x, y, options)
    }

    fn mouse_move_steps<'life0, 'async_trait>(
        &'life0 self,
        x: f64,
        y: f64,
        steps: u32,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.mouse_move_steps(x, y, steps)
    }

    fn mouse_down<'life0, 'async_trait>(
        &'life0 self,
        x: f64,
        y: f64,
        button: bot_browser::PointerButton,
        click_count: u8,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.mouse_down(x, y, button, click_count)
    }

    fn mouse_up<'life0, 'async_trait>(
        &'life0 self,
        x: f64,
        y: f64,
        button: bot_browser::PointerButton,
        click_count: u8,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.mouse_up(x, y, button, click_count)
    }

    fn mouse_wheel_at<'life0, 'async_trait>(
        &'life0 self,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.mouse_wheel_at(x, y, delta_x, delta_y)
    }

    fn fill_locator_with_options<'life0, 'life1, 'life2, 'life3, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        value: &'life2 str,
        options: &'life3 bot_browser::FillOptions,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.fill_locator_with_options(locator, value, options)
    }

    fn keyboard_down<'life0, 'life1, 'async_trait>(
        &'life0 self,
        key: &'life1 str,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.keyboard_down(key)
    }

    fn keyboard_up<'life0, 'life1, 'async_trait>(
        &'life0 self,
        key: &'life1 str,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.keyboard_up(key)
    }

    fn keyboard_type<'life0, 'life1, 'async_trait>(
        &'life0 self,
        text: &'life1 str,
        delay_ms: u64,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.keyboard_type(text, delay_ms)
    }

    fn select_options_multi<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        selections: &'life2 [bot_browser::SelectChoice],
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.select_options_multi(locator, selections)
    }

    fn wait_for_locator_state<'life0, 'life1, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        state: bot_browser::WaitElementState,
        timeout_ms: u64,
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.wait_for_locator_state(locator, state, timeout_ms)
    }

    fn wait_for_function<'life0, 'life1, 'async_trait>(
        &'life0 self,
        expression: &'life1 str,
        timeout_ms: u64,
        polling_ms: u64,
    ) -> NavBoxFuture<'async_trait, Result<bot_browser::ReadOnlyEvalResult, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.wait_for_function(expression, timeout_ms, polling_ms)
    }

    fn wait_for_url_match<'life0, 'life1, 'async_trait>(
        &'life0 self,
        pattern: &'life1 str,
        timeout_ms: u64,
    ) -> NavBoxFuture<'async_trait, Result<String, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.wait_for_url_match(pattern, timeout_ms)
    }

    fn wait_for_file_chooser<'life0, 'async_trait>(
        &'life0 self,
        timeout_ms: u64,
    ) -> NavBoxFuture<'async_trait, Result<bot_browser::FileChooserEvent, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.wait_for_file_chooser(timeout_ms)
    }

    fn set_file_chooser_files<'life0, 'life1, 'async_trait>(
        &'life0 self,
        backend_node_id: i64,
        verified_paths: &'life1 [PathBuf],
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.inner
            .set_file_chooser_files(backend_node_id, verified_paths)
    }

    fn wait_for_download<'life0, 'async_trait>(
        &'life0 self,
        timeout_ms: u64,
    ) -> NavBoxFuture<'async_trait, Result<bot_browser::SandboxDownloadRecord, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.wait_for_download(timeout_ms)
    }

    fn trigger_browser_download<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        url: &'life1 str,
        suggested_filename: Option<&'life2 str>,
    ) -> NavBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.trigger_browser_download(url, suggested_filename)
    }

    fn wait_for_popup<'life0, 'async_trait>(
        &'life0 self,
        timeout_ms: u64,
    ) -> NavBoxFuture<'async_trait, Result<bot_browser::PopupEvent, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.wait_for_popup(timeout_ms)
    }

    fn active_js_dialog(&self) -> Option<bot_browser::JsDialogState> {
        self.inner.active_js_dialog()
    }

    fn take_recent_popups(&self) -> Vec<bot_browser::PopupEvent> {
        self.inner.take_recent_popups()
    }

    fn drop_sandboxed_files<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        verified_paths: &'life2 [PathBuf],
    ) -> NavBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.drop_sandboxed_files(locator, verified_paths)
    }

    fn bind_sandbox(&self, sandbox: Arc<bot_browser::SessionSandbox>) {
        self.inner.bind_sandbox(sandbox);
    }

    fn bound_sandbox(&self) -> Option<Arc<bot_browser::SessionSandbox>> {
        self.inner.bound_sandbox()
    }

    fn close<'life0, 'async_trait>(
        &'life0 self,
    ) -> NavBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.close()
    }
}

/// Compares two `SemanticLocator`s by stable DOM identity (`test_id`, `aria_label`, `role`,
/// `css_selector`, `name_attr`), ignoring mutable `text_anchor` so consecutive keystrokes
/// inside `contenteditable` editors coalesce cleanly into a single `Fill` step.
pub(crate) fn same_editable_element_locator(a: &SemanticLocator, b: &SemanticLocator) -> bool {
    let has_stable_anchor = |loc: &SemanticLocator| {
        loc.test_id.is_some()
            || loc.aria_label.is_some()
            || loc.css_selector.is_some()
            || loc.name_attr.is_some()
    };
    if has_stable_anchor(a) || has_stable_anchor(b) {
        a.test_id == b.test_id
            && a.aria_label == b.aria_label
            && a.role == b.role
            && a.css_selector == b.css_selector
            && a.name_attr == b.name_attr
    } else {
        a == b
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingCdpNav {
    Navigate(String),
    GoBack,
    GoForward,
    Reload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserInspectorTab {
    Copilot,
    Recorder,
    Session,
    Store,
    Design,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveBrowserInput {
    None,
    AddressBar,
    FindInPage,
    DeviceWidth,
    DeviceHeight,
    DialogPrompt,
    AuthUsername,
    AuthPassword,
    SaveLoginUsername,
    SaveLoginPassword,
    BrowserDockInput,
    ProfileName,
    CookieImport,
    FpProfileName,
    FpProxyHost,
    FpProxyPort,
    FpProxyUser,
    FpProxyPass,
    FpTimezone,
    FpLocale,
    FpNotes,
    CopilotPrompt,
    DistillName,
    DistillVersion,
    DistillCategory,
    DistillDescription,
    ScriptParam(String),
    StoreSearch,
    StoreChangelog,
    DesignNote,
    DesignSelectorQuery,
}

impl ActiveBrowserInput {
    pub fn owner_inspector_tab(&self) -> Option<BrowserInspectorTab> {
        match self {
            Self::None
            | Self::AddressBar
            | Self::FindInPage
            | Self::DeviceWidth
            | Self::DeviceHeight
            | Self::DialogPrompt
            | Self::AuthUsername
            | Self::AuthPassword
            | Self::SaveLoginUsername
            | Self::SaveLoginPassword
            | Self::BrowserDockInput => None,
            Self::CopilotPrompt => Some(BrowserInspectorTab::Copilot),
            Self::DistillName
            | Self::DistillVersion
            | Self::DistillCategory
            | Self::DistillDescription
            | Self::ScriptParam(_) => Some(BrowserInspectorTab::Recorder),
            Self::ProfileName
            | Self::CookieImport
            | Self::FpProfileName
            | Self::FpProxyHost
            | Self::FpProxyPort
            | Self::FpProxyUser
            | Self::FpProxyPass
            | Self::FpTimezone
            | Self::FpLocale
            | Self::FpNotes => Some(BrowserInspectorTab::Session),
            Self::StoreSearch | Self::StoreChangelog => Some(BrowserInspectorTab::Store),
            Self::DesignNote | Self::DesignSelectorQuery => Some(BrowserInspectorTab::Design),
        }
    }
}

pub struct BrowserWorkspaceConfig {
    pub data_dir: PathBuf,
    pub account_scope_slug: Option<String>,
    pub client: Option<Arc<TelegramClient>>,
    pub session_registry: Arc<BrowserSessionRegistry>,
    pub orchestrator: Option<Arc<BotBrowserOrchestrator>>,
    pub cef_host: Option<Arc<CefEngineHost>>,
    pub local_fabushi: Option<Arc<FabushiBotHost>>,
    pub unlocked_vault_key: Option<Arc<UnlockedUserVaultKey>>,
    pub tokio_handle: Option<tokio::runtime::Handle>,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub preferred_engine: String,
}

pub struct BrowserWorkspace {
    pub active_engine: BrowserEngineKind,
    pub preferred_engine: String,
    pub active_session_id: String,
    pub active_profile_id: String,
    pub account_scope_slug: Option<String>,
    pub data_dir: PathBuf,
    pub client: Option<Arc<TelegramClient>>,
    pub session_registry: Arc<BrowserSessionRegistry>,
    pub orchestrator: Option<Arc<BotBrowserOrchestrator>>,
    pub cef_host: Arc<CefEngineHost>,
    pub fingerprint_manager: Option<Arc<FingerprintProfileManager>>,
    pub proxy_bridges: Arc<ProxyBridgeManager>,
    pub cef_host_pool: Option<Arc<CefEngineHostPool>>,
    pub(crate) cef_surface: Option<Entity<CefEngineSurface>>,
    pub(crate) tab_cef_ids: BTreeMap<String, u64>,
    pub(crate) tab_cef_hosts: BTreeMap<String, Arc<CefEngineHost>>,
    pub(crate) tab_wkwebview_override: std::collections::HashSet<String>,
    pub(crate) tab_auto_wkwebview_attempted: std::collections::HashSet<String>,
    _cef_surface_subscription: Option<gpui::Subscription>,
    _cef_focus_subscription: Option<(EntityId, WindowId, gpui::Subscription)>,
    pub opencode_ui: OpenCodeBrowserUiState,
    pub local_fabushi: Option<Arc<FabushiBotHost>>,
    shared_local_fabushi: Option<Arc<SyncRwLock<Option<Arc<FabushiBotHost>>>>>,
    pub unlocked_vault_key: Option<Arc<UnlockedUserVaultKey>>,
    pub tokio_handle: Option<tokio::runtime::Handle>,
    #[cfg(target_os = "macos")]
    wkwebviews: BTreeMap<String, EmbeddedWkWebView>,
    #[cfg(target_os = "macos")]
    wkwebview_listeners: std::collections::HashMap<String, Arc<SyncRwLock<String>>>,
    #[cfg(target_os = "macos")]
    pub(crate) wkwebview_pending_urls: BTreeMap<String, String>,
    #[cfg(target_os = "macos")]
    wkwebview_last_warm_snap_attempt: BTreeMap<String, std::time::Instant>,
    #[cfg(target_os = "macos")]
    wkwebview_host_ns_view: Option<usize>,
    #[cfg(target_os = "macos")]
    cef_cookie_migration_started: bool,
    pub(crate) wkwebview_zooms: BTreeMap<String, f64>,
    pub(crate) wkwebview_passkey_refused: BTreeMap<String, bot_browser::engine::PasskeyRefusedInfo>,
    pub(crate) wkwebview_latest_download: BTreeMap<String, bot_browser::engine::DownloadFile>,
    pub(crate) dismissed_wk_download_banner: Option<(String, bot_browser::engine::DownloadState)>,
    #[cfg(target_os = "macos")]
    pending_profile_cookie_restore: bool,
    #[cfg(target_os = "macos")]
    wkwebview_profile_cookies_preloaded: bool,
    #[cfg(target_os = "macos")]
    wkwebview_poisoned_cookies_healed: bool,
    #[cfg(target_os = "macos")]
    pending_wkwebview_cookies: Option<(Vec<bot_browser::BrowserCookie>, Option<String>)>,
    #[cfg(target_os = "macos")]
    pending_dom_fill: Option<RecordedDomEvent>,
    #[cfg(target_os = "macos")]
    last_recorded_nav_url: Option<String>,
    cdp_backend: Option<Arc<dyn BrowserSessionBackend>>,
    attached_raw_backend: Option<Arc<dyn BrowserSessionBackend>>,
    cdp_nav_in_flight: bool,
    pending_cdp_nav: Option<PendingCdpNav>,
    pending_cdp_refresh: bool,
    cdp_surface: Option<Entity<CdpViewportSurface>>,
    _cdp_surface_subscription: Option<gpui::Subscription>,
    _cdp_focus_subscription: Option<(EntityId, WindowId, gpui::Subscription)>,
    active_backend: Option<Arc<dyn BrowserSessionBackend>>,
    automation_session: Option<Arc<BrowserAutomationSession>>,
    event_listener_generation: u64,
    pub url_input: String,
    pub current_url: String,
    pub page_title: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub is_loading: bool,
    pub control_mode: BrowserControlMode,
    pub pending_domain_approval: Option<crate::views::stage::cards::BrowserDomainApprovalCard>,
    pub pending_domain_approval_guard: Option<crate::views::stage::cards::DomainApprovalPromptState>,
    pub pending_domain_approval_queue:
        std::collections::VecDeque<crate::views::stage::cards::BrowserDomainApprovalCard>,
    pub resolved_domain_approvals_queue: Vec<(
        crate::views::stage::cards::BrowserDomainApprovalCard,
        OriginApprovalDecision,
    )>,
    pub active_takeover_reason: Option<bot_browser::TakeoverReason>,
    pub takeover_reasons_by_tab: std::collections::HashMap<String, bot_browser::TakeoverReason>,
    pub subagent_step_summary: Option<String>,
    pub last_error: Option<String>,
    pub status_banner: Option<String>,
    pub inspector_open: bool,
    pub inspector_tab: BrowserInspectorTab,
    pub recorder: RecorderPanelState,
    pub store: StorePanelState,
    pub design_mode: DesignModePanelState,
    pub task_spaces: TaskSpacesState,
    pub agent_overlay: AgentOverlayState,
    pub login_import: LoginImportPopoverState,
    pub fingerprint: FingerprintStudioState,
    pub session: OpenBotBrowserSession,
    pub dock: BrowserDockUiState,
    pub dock_scroll_handle: ScrollHandle,
    pub teach: BrowserTeachUiState,
    pub address_suggestions_open: bool,
    pub address_suggestion_active_idx: Option<usize>,
    pub page_menu_open: bool,
    pub tab_context_menu_tab_id: Option<String>,
    pub hovered_tab_id: Option<String>,
    pub closing_locked_tab_width_px: Option<f32>,
    pub pending_preview_capture: bool,
    pub show_openbot_full_chrome: bool,
    on_design_handoff: Option<
        Arc<dyn Fn(DesignHandoffTarget, bot_browser::DesignModeChatHandoff) + Send + Sync>,
    >,
    external_occluded: bool,
    workspace_visible: bool,
    side_panel_preview_active: bool,
    side_panel_occluded: bool,
    pub close_requested: bool,
    pub focus_handle: FocusHandle,
    pub active_input: ActiveBrowserInput,
    active_input_generation: u64,
    last_set_active_input_had_window: bool,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    nav_request_generation: u64,
    last_synced_cef_state_gen: u64,
    last_synced_cef_host_ptr: usize,
    last_preview_sync_at: std::time::Instant,
    auto_opened_download_ids: std::collections::HashSet<String>,
    pub floating_visible_tab_ids: std::collections::HashSet<String>,
    pub tab_text_snapshots: std::collections::HashMap<String, String>,
    pub drag_passthrough: bool,
    pub popover_passthrough: bool,
    /// Pending synced `localStorage` entries by normalized origin, auto-injected on first visit.
    synced_local_storage_cache: LocalStorageMap,
    /// Normalized origins whose synced `localStorage` was already injected during this session.
    hydrated_local_storage_origins: std::collections::HashSet<String>,
    /// Per-fingerprint-profile synced `localStorage` entries (strictly isolated by `profile_id`).
    pub(crate) synced_local_storage_by_profile:
        std::collections::HashMap<String, LocalStorageMap>,
    /// Per-fingerprint-profile origins already hydrated in this session.
    pub(crate) hydrated_local_storage_origins_by_profile:
        std::collections::HashMap<String, std::collections::HashSet<String>>,
    /// Deduplicates consecutive SQLite history writes for unchanged `(url, title)`.
    last_persisted_history_entry: Option<(String, String)>,
    /// Cached saved logins (`CredentialMeta`) for `saved_logins_cache_origin` (never holds secrets).
    pub saved_logins_cache_origin: Option<String>,
    pub saved_logins_cache: Vec<CredentialMeta>,
    pub saved_login_status: Option<String>,
    pub saved_login_error: Option<String>,
}

impl BrowserWorkspace {
    pub fn is_headless_or_offline_env() -> bool {
        #[cfg(target_os = "macos")]
        {
            EmbeddedWkWebView::is_headless_or_offline_test_env()
        }
        #[cfg(not(target_os = "macos"))]
        {
            std::env::var("GPUI_OFFLINE_TEST").as_deref() == Ok("1")
                || std::env::var("GPUI_MINIAPP_HEADLESS_CHILD").is_ok()
        }
    }

    pub fn new(config: BrowserWorkspaceConfig, cx: &mut Context<Self>) -> Self {
        let mut store = StorePanelState::default();
        if let Some(ref client) = config.client {
            store.installed_apps = client.list_installed_automation_apps_cached();
        }

        let tokio_handle = config
            .tokio_handle
            .or_else(|| config.client.as_ref().map(|c| c.runtime().handle().clone()))
            .or_else(|| tokio::runtime::Handle::try_current().ok());

        let cef_host = config
            .cef_host
            .unwrap_or_else(|| CefEngineHost::new(config.data_dir.join("cef_engine")));
        cef_host.set_color_scheme(config.palette.openbot_palette().scheme.is_dark());
        #[cfg(target_os = "macos")]
        cef_host.set_host_passkeys(
            crate::platform::mac::webauthn_mac::has_macos_web_browser_passkey_entitlement(),
        );
        cef_host.set_host_file_dialogs(!Self::is_headless_or_offline_env());

        let cef_available = cef_host.is_installed() || cfg!(not(target_os = "macos"));
        let initial_engine = BrowserEngineKind::from_preference_with_cef_available(
            &config.preferred_engine,
            Self::is_headless_or_offline_env(),
            cef_available,
        );

        cx.on_release(|this: &mut Self, cx: &mut gpui::App| {
            this.proxy_bridges.stop_all();
            if let Some(ref pool) = this.cef_host_pool {
                pool.shutdown_all();
            }
            let mut to_drop = Vec::new();
            if let Some(prev) = this.design_mode.preview_image.take() {
                to_drop.push(prev);
            }
            for tab in &mut this.session.tabs {
                if let Some(img) = tab.preview.image.take() {
                    to_drop.push(img);
                }
            }
            crate::ui::drop_exclusive_images_app(cx, to_drop);
            #[cfg(target_os = "macos")]
            {
                for (tab_key, mut wv) in std::mem::take(&mut this.wkwebviews) {
                    wv.destroy();
                    this.session_registry.unregister_backend(&tab_key);
                }
                this.wkwebview_listeners.clear();
                this.wkwebview_pending_urls.clear();
                this.wkwebview_last_warm_snap_attempt.clear();
            }
            this.wkwebview_passkey_refused.clear();
            this.wkwebview_latest_download.clear();
            this.tab_wkwebview_override.clear();
            this.tab_auto_wkwebview_attempted.clear();
            this.dismissed_wk_download_banner = None;
            this.session_registry.unregister_backend(&this.active_session_id);
        })
        .detach();

        let fingerprint_manager = config
            .orchestrator
            .as_ref()
            .and_then(|o| o.fingerprint_profile_manager())
            .or_else(|| {
                FingerprintProfileManager::open_default(&config.data_dir)
                    .ok()
                    .map(Arc::new)
            });
        let proxy_bridges = config
            .orchestrator
            .as_ref()
            .and_then(|o| o.proxy_bridge_manager())
            .unwrap_or_else(|| Arc::new(ProxyBridgeManager::new()));
        let cef_host_pool = config
            .orchestrator
            .as_ref()
            .and_then(|o| o.cef_host_pool())
            .or_else(|| {
                Some(Arc::new(CefEngineHostPool::new(
                    &config.data_dir,
                    cef_host.engine_root(),
                )))
            });
        if let Some(ref pool) = cef_host_pool {
            #[cfg(target_os = "macos")]
            pool.set_host_passkeys(
                crate::platform::mac::webauthn_mac::has_macos_web_browser_passkey_entitlement(),
            );
            pool.set_host_file_dialogs(!Self::is_headless_or_offline_env());
        }
        let mut fingerprint_state = FingerprintStudioState::new();
        if let Some(ref mgr) = fingerprint_manager {
            config
                .session_registry
                .set_fingerprint_profile_manager(Arc::clone(mgr));
            let major = cef_host.engine_diagnostics().chromium_major;
            if (90..=300).contains(&major) {
                mgr.set_runtime_chromium_major(major);
            }
            let _ = fingerprint_state.sync_from_manager(mgr, "default");
            if let (Some(orch), Some(pool)) = (&config.orchestrator, &cef_host_pool) {
                orch.attach_fingerprint_runtime(
                    Arc::clone(mgr),
                    Arc::clone(&proxy_bridges),
                    Arc::clone(pool),
                );
            }
        }

        let mut session = OpenBotBrowserSession::new_with_default_tab();
        let persisted_visits = cef_host.recent_history(BROWSER_HISTORY_LIMIT);
        if !persisted_visits.is_empty() {
            session.history = persisted_visits
                .into_iter()
                .map(|v| BrowserHistoryEntry {
                    url: v.url,
                    title: v.title,
                    visits: v.visit_count.min(u32::MAX as u64).max(1) as u32,
                })
                .collect();
        }
        let synced_local_storage_cache = BrowserProfileStore::new(&config.data_dir)
            .load_local_storage("default", None)
            .unwrap_or_default();
        let initial_url = session
            .active_tab()
            .map(|t| t.url.clone())
            .unwrap_or_else(|| BROWSER_NEW_TAB_URL.to_string());
        let initial_title = session
            .active_tab()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| "Google".to_string());
        let initial_tab_key = session
            .active_tab_id
            .clone()
            .unwrap_or_else(|| DEFAULT_BROWSER_SESSION_ID.to_string());

        let mut tab_cef_ids = BTreeMap::new();
        let initial_cef_tab_id = if initial_engine == BrowserEngineKind::CefEngine {
            let tid = cef_host.open_tab(&initial_url, false, false);
            cef_host.focus_tab(tid);
            tab_cef_ids.insert(initial_tab_key.clone(), tid);
            tid
        } else {
            0
        };

        let host_for_surface = Arc::clone(&cef_host);
        let handle_for_surface = tokio_handle.clone();
        let pal_for_surface = config.palette;
        let lang_for_surface = config.language_id.clone();
        let start_cef_visible = initial_engine == BrowserEngineKind::CefEngine;
        let cef_surface = cx.new(move |scx| {
            let mut s = CefEngineSurface::new(
                host_for_surface,
                initial_cef_tab_id,
                handle_for_surface,
                pal_for_surface,
                lang_for_surface,
                scx,
            );
            if !start_cef_visible {
                s.set_visible(false, scx);
            }
            s
        });
        let cef_sub = cx.observe(&cef_surface, |this, surf, cx| {
            this.sync_from_cef_surface(&surf, cx);
        });
        cx.subscribe(&cef_surface, |this, _, ev, cx| match ev {
            CefEngineSurfaceEvent::OpenBrowserSettings => {
                cx.emit(BrowserWorkspaceEvent::OpenBrowserSettings);
            }
            CefEngineSurfaceEvent::SwitchToNativeWkWebView { url } => {
                this.switch_to_native_wkwebview_with_cookies(Some(url.clone()), cx);
                cx.emit(BrowserWorkspaceEvent::SwitchToNativeWkWebView { url: url.clone() });
            }
            CefEngineSurfaceEvent::ReloadRequested { hard } => {
                if *hard {
                    this.hard_reload(cx);
                } else {
                    this.reload(cx);
                }
            }
            CefEngineSurfaceEvent::ImportBrowserSignIn => {
                this.import_external_browser_sign_in_cookies(cx);
            }
            CefEngineSurfaceEvent::OpenBlockedPopup { tab_id } => {
                if let Some(url) = this.active_cef_host().take_blocked_popup_url(*tab_id) {
                    let _ = this.open_new_tab(Some(&url), None, false, None, cx);
                }
            }
            CefEngineSurfaceEvent::OpenUrlInNewTab { url, background } => {
                let after_id = this.session.active_tab_id.clone();
                if *background {
                    let _ = this.open_new_background_tab(url, after_id, cx);
                } else {
                    let _ = this.open_new_tab(Some(url), after_id, false, None, cx);
                }
            }
            CefEngineSurfaceEvent::StatusToast { zh, en } => {
                cx.emit(BrowserWorkspaceEvent::StatusToast { zh: *zh, en: *en });
            }
        })
        .detach();

        // Auto-connect CEF only when CEF is the active engine and installed locally (never blocks tests).
        if initial_engine == BrowserEngineKind::CefEngine
            && !Self::is_headless_or_offline_env()
            && cef_host.is_installed()
        {
            cef_host.connect_async();
        } else if initial_engine != BrowserEngineKind::CefEngine {
            cef_host.set_ui_visible(false);
        }

        #[cfg(target_os = "macos")]
        let mut wkwebview_pending_urls = BTreeMap::new();
        #[cfg(target_os = "macos")]
        if !initial_url.trim().is_empty() {
            wkwebview_pending_urls.insert(initial_tab_key.clone(), initial_url.clone());
        }

        let initial_cef_host_ptr = Arc::as_ptr(&cef_host) as usize;
        Self {
            active_engine: initial_engine,
            preferred_engine: config.preferred_engine,
            active_session_id: DEFAULT_BROWSER_SESSION_ID.to_string(),
            active_profile_id: "default".to_string(),
            account_scope_slug: config.account_scope_slug,
            data_dir: config.data_dir,
            client: config.client,
            session_registry: config.session_registry,
            orchestrator: config.orchestrator,
            cef_host,
            fingerprint_manager,
            proxy_bridges,
            cef_host_pool,
            cef_surface: Some(cef_surface),
            tab_cef_ids,
            tab_cef_hosts: BTreeMap::new(),
            tab_wkwebview_override: std::collections::HashSet::new(),
            tab_auto_wkwebview_attempted: std::collections::HashSet::new(),
            _cef_surface_subscription: Some(cef_sub),
            _cef_focus_subscription: None,
            opencode_ui: OpenCodeBrowserUiState::default(),
            local_fabushi: config.local_fabushi,
            shared_local_fabushi: None,
            unlocked_vault_key: config.unlocked_vault_key,
            tokio_handle,
            #[cfg(target_os = "macos")]
            wkwebviews: BTreeMap::new(),
            #[cfg(target_os = "macos")]
            wkwebview_listeners: std::collections::HashMap::new(),
            #[cfg(target_os = "macos")]
            wkwebview_pending_urls,
            #[cfg(target_os = "macos")]
            wkwebview_last_warm_snap_attempt: BTreeMap::new(),
            #[cfg(target_os = "macos")]
            wkwebview_host_ns_view: None,
            #[cfg(target_os = "macos")]
            cef_cookie_migration_started: false,
            wkwebview_zooms: BTreeMap::new(),
            wkwebview_passkey_refused: BTreeMap::new(),
            wkwebview_latest_download: BTreeMap::new(),
            dismissed_wk_download_banner: None,
            #[cfg(target_os = "macos")]
            pending_profile_cookie_restore: false,
            #[cfg(target_os = "macos")]
            wkwebview_profile_cookies_preloaded: false,
            #[cfg(target_os = "macos")]
            wkwebview_poisoned_cookies_healed: false,
            #[cfg(target_os = "macos")]
            pending_wkwebview_cookies: None,
            #[cfg(target_os = "macos")]
            pending_dom_fill: None,
            #[cfg(target_os = "macos")]
            last_recorded_nav_url: None,
            cdp_backend: None,
            attached_raw_backend: None,
            cdp_nav_in_flight: false,
            pending_cdp_nav: None,
            pending_cdp_refresh: false,
            cdp_surface: None,
            _cdp_surface_subscription: None,
            _cdp_focus_subscription: None,
            active_backend: None,
            automation_session: None,
            event_listener_generation: 0,
            url_input: initial_url,
            current_url: String::new(),
            page_title: initial_title,
            can_go_back: false,
            can_go_forward: false,
            is_loading: false,
            control_mode: BrowserControlMode::Idle,
            pending_domain_approval: None,
            pending_domain_approval_guard: None,
            pending_domain_approval_queue: std::collections::VecDeque::new(),
            resolved_domain_approvals_queue: Vec::new(),
            active_takeover_reason: None,
            takeover_reasons_by_tab: std::collections::HashMap::new(),
            subagent_step_summary: None,
            last_error: None,
            status_banner: None,
            inspector_open: false,
            inspector_tab: BrowserInspectorTab::Copilot,
            recorder: RecorderPanelState::default(),
            store,
            design_mode: DesignModePanelState::default(),
            task_spaces: TaskSpacesState::new(Some(initial_tab_key)),
            agent_overlay: AgentOverlayState::new(),
            login_import: LoginImportPopoverState::default(),
            fingerprint: fingerprint_state,
            session,
            dock: BrowserDockUiState::new(),
            dock_scroll_handle: ScrollHandle::new(),
            teach: BrowserTeachUiState::Inactive,
            address_suggestions_open: false,
            address_suggestion_active_idx: None,
            page_menu_open: false,
            tab_context_menu_tab_id: None,
            hovered_tab_id: None,
            closing_locked_tab_width_px: None,
            pending_preview_capture: false,
            show_openbot_full_chrome: true,
            on_design_handoff: None,
            external_occluded: false,
            workspace_visible: true,
            side_panel_preview_active: false,
            side_panel_occluded: false,
            close_requested: false,
            focus_handle: cx.focus_handle(),
            active_input: ActiveBrowserInput::None,
            active_input_generation: 0,
            last_set_active_input_had_window: false,
            palette: config.palette,
            language_id: config.language_id,
            nav_request_generation: 0,
            last_synced_cef_state_gen: 0,
            last_synced_cef_host_ptr: initial_cef_host_ptr,
            last_preview_sync_at: std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(10))
                .unwrap_or_else(std::time::Instant::now),
            auto_opened_download_ids: std::collections::HashSet::new(),
            floating_visible_tab_ids: std::collections::HashSet::new(),
            tab_text_snapshots: std::collections::HashMap::new(),
            drag_passthrough: false,
            popover_passthrough: false,
            synced_local_storage_cache,
            hydrated_local_storage_origins: std::collections::HashSet::new(),
            synced_local_storage_by_profile: std::collections::HashMap::new(),
            hydrated_local_storage_origins_by_profile: std::collections::HashMap::new(),
            last_persisted_history_entry: None,
            saved_logins_cache_origin: None,
            saved_logins_cache: Vec::new(),
            saved_login_status: None,
            saved_login_error: None,
        }
    }

    fn schedule_domain_approval_guard_unlock_timer(&self, aid: String, cx: &mut Context<Self>) {
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let (tx, rx) = oneshot::channel::<()>();
            handle.spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(
                    bot_browser::engine::prompts::ACTIVATION_DELAY_MS + 25,
                ))
                .await;
                let _ = tx.send(());
            });
            let _ = rx.await;
            let _ = weak.update(app, |this, cx| {
                if let Some(ref mut guard) = this.pending_domain_approval_guard {
                    if guard.approval_id == aid && guard.tick(std::time::Instant::now()) {
                        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn drain_resolved_domain_approvals(
        &mut self,
    ) -> Vec<(
        crate::views::stage::cards::BrowserDomainApprovalCard,
        OriginApprovalDecision,
    )> {
        std::mem::take(&mut self.resolved_domain_approvals_queue)
    }

    pub fn is_agent_tab_session_id(session_id: &str) -> bool {
        let s = session_id.trim();
        s.starts_with("btab_")
            || s.starts_with("atab_")
            || s.starts_with("local_chat_")
            || s.starts_with("local_group_")
    }

    pub fn has_pending_domain_approval_for_session(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }
        let in_ui = self
            .pending_domain_approval
            .as_ref()
            .is_some_and(|c| c.browser_session_id == sid)
            || self
                .pending_domain_approval_queue
                .iter()
                .any(|c| c.browser_session_id == sid);
        in_ui || self.session_registry.has_pending_origin_approval(sid)
    }

    fn promote_next_pending_domain_approval(&mut self, cx: &mut Context<Self>) {
        if self.pending_domain_approval.is_some() {
            return;
        }
        if let Some(next) = self.pending_domain_approval_queue.pop_front() {
            let aid = next.approval_id.clone();
            self.pending_domain_approval = Some(next);
            self.pending_domain_approval_guard = Some(
                crate::views::stage::cards::DomainApprovalPromptState::arm(
                    aid.clone(),
                    std::time::Instant::now(),
                ),
            );
            self.schedule_domain_approval_guard_unlock_timer(aid, cx);
        }
    }

    /// Prepares and activates a blank (`about:blank`) tab for an agent session without loading any
    /// unapproved URL or stealing a user tab. Used when opening the live side panel on initial
    /// subagent start or while waiting for domain allowlist approval.
    pub fn ensure_pending_bot_tab_blank(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let trimmed_sid = session_id.trim().to_string();
        if trimmed_sid.is_empty() {
            return;
        }
        if self.session.tab_by_id(&trimmed_sid).is_none() {
            if self.has_only_untouched_default_tab() {
                #[cfg(target_os = "macos")]
                {
                    let old_id = self.session.tabs[0].id.clone();
                    self.wkwebview_pending_urls.remove(&old_id);
                }
                let tab = &mut self.session.tabs[0];
                tab.id = trimmed_sid.clone();
                tab.url = "about:blank".to_string();
                tab.title.clear();
                tab.nav_history.clear();
                tab.nav_index = 0;
                tab.loading = false;
            } else {
                let mut entry = BrowserTabEntry::new(
                    trimmed_sid.clone(),
                    "about:blank".to_string(),
                    Some(self.dock.active_agent.agent_id.clone()),
                    None,
                    self.active_profile_id.clone(),
                );
                entry.title.clear();
                entry.nav_history.clear();
                entry.nav_index = 0;
                entry.loading = false;
                self.session.tabs.push(entry);
            }
        }
        #[cfg(target_os = "macos")]
        {
            self.wkwebview_pending_urls.remove(&trimmed_sid);
            for (k, wv) in self.wkwebviews.iter_mut() {
                if *k != trimmed_sid && !self.floating_visible_tab_ids.contains(k) {
                    wv.set_allow_first_responder(false);
                    wv.set_hidden(true);
                }
            }
        }
        self.session.active_tab_id = Some(trimmed_sid.clone());
        self.active_session_id = trimmed_sid.clone();
        self.task_spaces.select_tab(&trimmed_sid);
        let tab_is_blank = self.session.tab_by_id(&trimmed_sid).is_none_or(|t| {
            let u = t.url.trim();
            u.is_empty() || u.eq_ignore_ascii_case("about:blank")
        });
        if tab_is_blank {
            self.current_url.clear();
            if self.active_input != ActiveBrowserInput::AddressBar {
                self.url_input.clear();
            }
            self.page_title.clear();
            self.is_loading = false;
        }
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
    }

    pub fn set_pending_domain_approval(
        &mut self,
        card: crate::views::stage::cards::BrowserDomainApprovalCard,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing) = self.pending_domain_approval.as_ref() {
            if existing.approval_id == card.approval_id {
                let aid = card.approval_id.clone();
                self.pending_domain_approval = Some(card);
                if self.pending_domain_approval_guard.is_none() {
                    self.pending_domain_approval_guard = Some(
                        crate::views::stage::cards::DomainApprovalPromptState::arm(
                            aid.clone(),
                            std::time::Instant::now(),
                        ),
                    );
                    self.schedule_domain_approval_guard_unlock_timer(aid, cx);
                }
            } else if let Some(slot) = self
                .pending_domain_approval_queue
                .iter_mut()
                .find(|c| c.approval_id == card.approval_id)
            {
                *slot = card;
            } else {
                self.pending_domain_approval_queue.push_back(card);
            }
            cx.notify();
            return;
        }
        let aid = card.approval_id.clone();
        self.pending_domain_approval_queue
            .retain(|c| c.approval_id != aid);
        self.pending_domain_approval = Some(card);
        self.pending_domain_approval_guard = Some(
            crate::views::stage::cards::DomainApprovalPromptState::arm(
                aid.clone(),
                std::time::Instant::now(),
            ),
        );
        self.schedule_domain_approval_guard_unlock_timer(aid, cx);
        cx.notify();
    }

    pub fn clear_pending_domain_approval(
        &mut self,
        approval_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        match approval_id {
            Some(aid) => {
                let before_len = self.pending_domain_approval_queue.len();
                self.pending_domain_approval_queue
                    .retain(|c| c.approval_id != aid);
                let removed_queued = self.pending_domain_approval_queue.len() != before_len;
                let cleared_active = self
                    .pending_domain_approval
                    .as_ref()
                    .is_some_and(|cur| cur.approval_id == aid);
                if cleared_active {
                    self.pending_domain_approval = None;
                    self.pending_domain_approval_guard = None;
                    self.promote_next_pending_domain_approval(cx);
                }
                if cleared_active || removed_queued {
                    cx.notify();
                }
            }
            None => {
                let had_any = self.pending_domain_approval.is_some()
                    || !self.pending_domain_approval_queue.is_empty();
                self.pending_domain_approval = None;
                self.pending_domain_approval_guard = None;
                self.pending_domain_approval_queue.clear();
                if had_any {
                    cx.notify();
                }
            }
        }
    }

    pub fn set_active_takeover_reason(
        &mut self,
        reason: Option<bot_browser::TakeoverReason>,
        cx: &mut Context<Self>,
    ) {
        let sid = self
            .session
            .active_tab_id
            .clone()
            .unwrap_or_else(|| self.active_session_id.clone());
        self.set_tab_takeover_reason(&sid, reason, cx);
    }

    /// Sets or clears the structured `TakeoverReason` for a specific browser tab/session ID,
    /// mirroring into `self.active_takeover_reason` whenever that tab is currently active.
    pub fn set_tab_takeover_reason(
        &mut self,
        session_id: &str,
        reason: Option<bot_browser::TakeoverReason>,
        cx: &mut Context<Self>,
    ) {
        let sid = session_id.trim();
        if !sid.is_empty() {
            match &reason {
                Some(r) => {
                    self.takeover_reasons_by_tab
                        .insert(sid.to_string(), r.clone());
                }
                None => {
                    self.takeover_reasons_by_tab.remove(sid);
                }
            }
        }
        let is_active = sid.is_empty()
            || self.active_session_id == sid
            || self.session.active_tab_id.as_deref() == Some(sid);
        if is_active {
            self.active_takeover_reason = reason;
        }
        cx.notify();
    }

    /// Looks up the structured `TakeoverReason` currently active on `tab_id`, if any.
    pub fn takeover_reason_for_tab(&self, tab_id: &str) -> Option<bot_browser::TakeoverReason> {
        let tid = tab_id.trim();
        if tid.is_empty() {
            return None;
        }
        self.takeover_reasons_by_tab.get(tid).cloned().or_else(|| {
            (self.active_session_id == tid
                || self.session.active_tab_id.as_deref() == Some(tid))
            .then(|| self.active_takeover_reason.clone())
            .flatten()
        })
    }

    pub fn set_subagent_step_summary(&mut self, summary: Option<String>, cx: &mut Context<Self>) {
        self.subagent_step_summary = summary;
        cx.notify();
    }

    pub fn resolve_pending_domain_approval_from_bar(
        &mut self,
        decision: OriginApprovalDecision,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(card) = self.pending_domain_approval.clone() else {
            return Ok(());
        };
        let now = std::time::Instant::now();
        // Fail-closed: if the 500ms InputGuard is missing, arm a fresh guard now and reject click.
        let resolved_decision = if let Some(ref mut guard) = self.pending_domain_approval_guard {
            guard.try_resolve(decision, now)?
        } else {
            let mut fresh = crate::views::stage::cards::DomainApprovalPromptState::arm(
                &card.approval_id,
                now,
            );
            let err = fresh.try_resolve(decision, now);
            self.pending_domain_approval_guard = Some(fresh);
            self.schedule_domain_approval_guard_unlock_timer(card.approval_id.clone(), cx);
            cx.notify();
            return err.map(|_| ());
        };
        let Some(host) = self.effective_local_fabushi() else {
            return Err("本地 Fabushi 代理未就绪".to_string());
        };
        match host.resolve_browser_origin_approval(&card.approval_id, resolved_decision.clone()) {
            Ok(_) => {}
            Err(err) => {
                let lower = err.to_ascii_lowercase();
                if lower.contains("not found")
                    || lower.contains("already resolved")
                    || lower.contains("was cancelled")
                {
                    if matches!(resolved_decision, OriginApprovalDecision::AllowOnce) {
                        if let Some(sess) =
                            self.session_registry.get_session(&card.browser_session_id)
                        {
                            sess.allow_session_origin(&card.origin);
                        }
                    } else if matches!(resolved_decision, OriginApprovalDecision::AllowAlways) {
                        let canonical_rule = gpui_telegram_agent::hermes::browser_session::canonical_allow_always_rule_for(
                            &card.origin,
                            &card.host,
                            card.is_loopback,
                        );
                        self.session_registry
                            .allow_origin_permanently(&canonical_rule);
                    }
                } else {
                    return Err(err);
                }
            }
        }
        self.pending_domain_approval = None;
        self.pending_domain_approval_guard = None;
        self.resolved_domain_approvals_queue
            .push((card, resolved_decision));
        self.promote_next_pending_domain_approval(cx);
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
        Ok(())
    }

    pub(crate) fn active_backend_arc(&self) -> Option<Arc<dyn BrowserSessionBackend>> {
        self.active_backend.clone()
    }

    /// Updates live agent cursor coordinates `(x, y)` and concise 3–6 word action pill from
    /// `BrowserAutomationEvent::ActionStatusUpdated`. Automatically hides the cursor on user
    /// takeover or when browsing `我的空间`.
    pub fn apply_action_status_update(
        &mut self,
        session_id: String,
        label: String,
        x: Option<f64>,
        y: Option<f64>,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.language_id.starts_with("zh");
        let now_ms = Self::now_epoch_ms();
        let is_agent_controlled = self
            .session_registry
            .get_session(&session_id)
            .map(|s| matches!(s.control_mode(), BrowserControlMode::AiControlling { .. }))
            .unwrap_or_else(|| {
                self.active_session_id == session_id
                    && matches!(self.control_mode(), BrowserControlMode::AiControlling { .. })
            });
        self.task_spaces
            .update_action_pill_for_session(&session_id, &label, is_zh, now_ms);
        self.agent_overlay.update_action_status(
            &session_id,
            &label,
            x,
            y,
            is_agent_controlled,
            is_zh,
            now_ms,
        );
        if self.active_session_id == session_id {
            self.subagent_step_summary = Some(label);
        }
        cx.notify();
    }

    /// Synchronizes parallel Agent TaskSpace metadata from `BrowserAutomationEvent::TaskSpaceUpdated`
    /// without stealing focus away from `我的空间`.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_task_space_update(
        &mut self,
        space_id: String,
        name: String,
        status: String,
        active_session_id: Option<String>,
        tab_session_ids: Vec<String>,
        action_label: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.language_id.starts_with("zh");
        let now_ms = Self::now_epoch_ms();
        let parsed_status = TaskSpaceStatus::from_wire_status(&status);
        self.task_spaces.upsert_agent_space_event(
            &space_id,
            &name,
            parsed_status,
            active_session_id.as_deref(),
            &tab_session_ids,
            action_label.as_deref(),
            is_zh,
            now_ms,
        );
        if !matches!(parsed_status, TaskSpaceStatus::Running) {
            if let Some(ref sid) = active_session_id {
                self.agent_overlay.hide_cursor(sid);
            }
            for sid in &tab_session_ids {
                self.agent_overlay.hide_cursor(sid);
            }
        }
        let mut affected_tabs = tab_session_ids;
        if let Some(ref sid) = active_session_id {
            if !affected_tabs.iter().any(|x| x == sid) {
                affected_tabs.push(sid.clone());
            }
        }
        if !affected_tabs.is_empty() {
            let agent_driven = matches!(parsed_status, TaskSpaceStatus::Running);
            self.sync_cef_agent_driven_for_tabs(&affected_tabs, agent_driven);
        }
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
    }

    pub fn cef_host(&self) -> &Arc<CefEngineHost> {
        &self.cef_host
    }

    pub fn cef_surface(&self) -> Option<&Entity<CefEngineSurface>> {
        self.cef_surface.as_ref()
    }

    pub fn cef_tab_count(&self) -> usize {
        self.tab_cef_ids.len()
    }

    pub fn has_cef_tab(&self, tab_key: &str) -> bool {
        self.tab_cef_ids.contains_key(tab_key)
    }

    pub fn is_fingerprint_profile_id(profile_id: &str) -> bool {
        let trimmed = profile_id.trim();
        !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("default")
    }

    pub fn tab_profile_id(&self, tab_key: &str) -> String {
        if let Some(pid) = self
            .session_registry
            .effective_tab_profile_id(tab_key, self.orchestrator.as_ref())
            .filter(|p| Self::is_fingerprint_profile_id(p))
        {
            return pid;
        }
        if let Some(tab) = self.session.tab_by_id(tab_key) {
            let trimmed = tab.profile_id.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        "default".to_string()
    }

    pub fn is_tab_isolated_fingerprint(&self, tab_key: &str) -> bool {
        Self::is_fingerprint_profile_id(&self.tab_profile_id(tab_key))
            || self
                .tab_cef_hosts
                .get(tab_key)
                .is_some_and(|h| !Arc::ptr_eq(h, &self.cef_host))
    }

    pub fn cef_host_for_tab(&self, tab_key: &str) -> Arc<CefEngineHost> {
        self.tab_cef_hosts
            .get(tab_key)
            .cloned()
            .unwrap_or_else(|| Arc::clone(&self.cef_host))
    }

    pub fn active_cef_host(&self) -> Arc<CefEngineHost> {
        let tab_key = self
            .session
            .active_tab_id
            .as_deref()
            .unwrap_or(&self.active_session_id);
        self.cef_host_for_tab(tab_key)
    }

    pub fn active_cef_tab_target(&self) -> Option<(Arc<CefEngineHost>, u64)> {
        let tab_key = self
            .session
            .active_tab_id
            .as_deref()
            .unwrap_or(&self.active_session_id);
        if let Some(&tid) = self.tab_cef_ids.get(tab_key) {
            return Some((self.cef_host_for_tab(tab_key), tid));
        }
        self.tab_cef_ids
            .iter()
            .next()
            .map(|(k, &tid)| (self.cef_host_for_tab(k), tid))
    }

    pub(crate) fn sync_tab_profile_metadata(&mut self, tab_key: &str, profile_id: &str) {
        let normalized = if Self::is_fingerprint_profile_id(profile_id) {
            profile_id.trim().to_string()
        } else {
            "default".to_string()
        };
        let (hue, proxy_tag) = if Self::is_fingerprint_profile_id(&normalized) {
            self.fingerprint_manager
                .as_ref()
                .and_then(|mgr| mgr.get_profile(&normalized).ok())
                .map(|rec| {
                    let proxy = if rec.spec.proxy.is_proxied() {
                        rec.last_exit_geo
                            .as_ref()
                            .and_then(|g| g.country_code.clone())
                            .or_else(|| Some(rec.spec.proxy.display_redacted()))
                    } else {
                        None
                    };
                    (Some(rec.color_hue % 360), proxy)
                })
                .unwrap_or((None, None))
        } else {
            (None, None)
        };
        if let Some(tab) = self.session.tab_by_id_mut(tab_key) {
            tab.profile_id = normalized;
            tab.profile_hue = hue;
            tab.proxy_name = proxy_tag;
        }
    }

    pub fn set_fingerprint_runtime(
        &mut self,
        mgr: Arc<FingerprintProfileManager>,
        bridges: Arc<ProxyBridgeManager>,
        pool: Arc<CefEngineHostPool>,
    ) {
        let major = self.cef_host.engine_diagnostics().chromium_major;
        if (90..=300).contains(&major) {
            mgr.set_runtime_chromium_major(major);
        }
        let _ = self
            .fingerprint
            .sync_from_manager(&mgr, &self.active_profile_id);
        self.session_registry
            .set_fingerprint_profile_manager(Arc::clone(&mgr));
        if let Some(ref orch) = self.orchestrator {
            orch.attach_fingerprint_runtime(
                Arc::clone(&mgr),
                Arc::clone(&bridges),
                Arc::clone(&pool),
            );
        }
        self.fingerprint_manager = Some(mgr);
        self.proxy_bridges = bridges;
        self.cef_host_pool = Some(pool);
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
        let is_dark = palette.openbot_palette().scheme.is_dark();
        self.cef_host.set_color_scheme(is_dark);
        for host in self.tab_cef_hosts.values() {
            if !Arc::ptr_eq(host, &self.cef_host) {
                host.set_color_scheme(is_dark);
            }
        }
        #[cfg(target_os = "macos")]
        for wv in self.wkwebviews.values() {
            wv.set_color_scheme(is_dark);
        }
    }

    pub fn set_language(&mut self, lang_id: impl Into<String>) {
        self.language_id = lang_id.into();
    }

    pub fn sync_theme_and_locale(
        &mut self,
        palette: TdesktopThemePalette,
        lang_id: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let lang = lang_id.into();
        let is_dark = palette.openbot_palette().scheme.is_dark();
        self.palette = palette;
        self.language_id = lang.clone();
        self.cef_host.set_color_scheme(is_dark);
        for host in self.tab_cef_hosts.values() {
            if !Arc::ptr_eq(host, &self.cef_host) {
                host.set_color_scheme(is_dark);
            }
        }
        #[cfg(target_os = "macos")]
        for wv in self.wkwebviews.values() {
            wv.set_color_scheme(is_dark);
        }
        if let Some(ref surface) = self.cef_surface {
            let lang_clone = lang.clone();
            surface.update(cx, |s, scx| s.set_palette(palette, lang_clone, scx));
        }
        if let Some(ref surface) = self.cdp_surface {
            surface.update(cx, |s, scx| s.set_palette(palette, lang, scx));
        }
        cx.notify();
    }

    pub fn set_orchestrator(&mut self, orchestrator: Arc<BotBrowserOrchestrator>) {
        if let (Some(mgr), Some(bridges), Some(pool)) = (
            orchestrator.fingerprint_profile_manager(),
            orchestrator.proxy_bridge_manager(),
            orchestrator.cef_host_pool(),
        ) {
            self.fingerprint_manager = Some(Arc::clone(&mgr));
            self.proxy_bridges = bridges;
            self.cef_host_pool = Some(pool);
            self.session_registry
                .set_fingerprint_profile_manager(Arc::clone(&mgr));
            let _ = self
                .fingerprint
                .sync_from_manager(&mgr, &self.active_profile_id);
        } else if let (Some(mgr), Some(pool)) = (&self.fingerprint_manager, &self.cef_host_pool) {
            orchestrator.attach_fingerprint_runtime(
                Arc::clone(mgr),
                Arc::clone(&self.proxy_bridges),
                Arc::clone(pool),
            );
            self.session_registry
                .set_fingerprint_profile_manager(Arc::clone(mgr));
        }
        self.session_registry
            .set_orchestrator(Arc::clone(&orchestrator));
        self.orchestrator = Some(orchestrator);
    }

    pub fn set_local_fabushi(&mut self, host: Arc<FabushiBotHost>) {
        self.local_fabushi = Some(Arc::clone(&host));
        if let Some(ref shared) = self.shared_local_fabushi {
            *shared.write() = Some(host);
        }
    }

    pub(crate) fn set_shared_local_fabushi(
        &mut self,
        shared: Arc<SyncRwLock<Option<Arc<FabushiBotHost>>>>,
    ) {
        if let Some(host) = shared.read().clone() {
            self.local_fabushi = Some(host);
        } else if let Some(ref host) = self.local_fabushi {
            *shared.write() = Some(Arc::clone(host));
        }
        self.shared_local_fabushi = Some(shared);
    }

    pub fn effective_local_fabushi(&self) -> Option<Arc<FabushiBotHost>> {
        if let Some(ref shared) = self.shared_local_fabushi {
            if let Some(host) = shared.read().clone() {
                return Some(host);
            }
        }
        self.local_fabushi.clone()
    }

    pub fn set_unlocked_vault_key(&mut self, key: Option<Arc<UnlockedUserVaultKey>>) {
        self.unlocked_vault_key = key;
    }

    pub fn wkwebview_profile_id(&self) -> String {
        match self
            .account_scope_slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(slug) => format!("acct:{slug}:{}", self.active_profile_id),
            None => self.active_profile_id.clone(),
        }
    }

    pub fn wkwebview_profile_id_for_tab(&self, tab_key: &str) -> String {
        let tab_profile = self.tab_profile_id(tab_key);
        match self
            .account_scope_slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(slug) => format!("acct:{slug}:{tab_profile}"),
            None => tab_profile,
        }
    }

    pub fn active_wkwebview_tab_key(&self) -> String {
        self.session
            .active_tab_id
            .clone()
            .unwrap_or_else(|| self.active_session_id.clone())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn active_wkwebview(&self) -> Option<&EmbeddedWkWebView> {
        let key = self.active_wkwebview_tab_key();
        self.wkwebviews.get(&key)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn active_wkwebview_mut(&mut self) -> Option<&mut EmbeddedWkWebView> {
        let key = self.active_wkwebview_tab_key();
        self.wkwebviews.get_mut(&key)
    }

    pub fn set_host_ns_view_addr(&mut self, addr: Option<usize>) {
        #[cfg(target_os = "macos")]
        {
            if let Some(a) = addr.filter(|&v| v != 0) {
                self.wkwebview_host_ns_view = Some(a);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = addr;
    }

    pub fn active_zoom_level(&self) -> f64 {
        match self.active_engine {
            BrowserEngineKind::CefEngine => self
                .active_cef_tab_state()
                .map(|t| t.zoom)
                .unwrap_or(1.0),
            BrowserEngineKind::WkWebView => {
                let key = self.active_wkwebview_tab_key();
                self.wkwebview_zooms.get(&key).copied().unwrap_or(1.0)
            }
            BrowserEngineKind::RustCdp => 1.0,
        }
    }

    pub fn blur_active_wkwebview(&self) {
        #[cfg(target_os = "macos")]
        if let Some(wv) = self.active_wkwebview() {
            let ai_ctrl = matches!(self.control_mode(), BrowserControlMode::AiControlling { .. });
            wv.set_ai_controlling(ai_ctrl);
            wv.clear_became_first_responder();
            if should_blur_wkwebview_dom_on_focus_yield(ai_ctrl) {
                wv.blur_active_dom_element();
            }
            wv.restore_parent_first_responder();
        }
    }

    pub fn update_client(&mut self, client: Arc<TelegramClient>, cx: &mut Context<Self>) {
        self.tokio_handle = Some(client.runtime().handle().clone());
        self.store.installed_apps = client.list_installed_automation_apps_cached();
        self.client = Some(client);
        cx.notify();
    }

    pub fn cdp_surface(&self) -> Option<&Entity<CdpViewportSurface>> {
        self.cdp_surface.as_ref()
    }

    pub fn active_backend(&self) -> Option<&Arc<dyn BrowserSessionBackend>> {
        self.active_backend.as_ref()
    }

    pub fn automation_session(&self) -> Option<&Arc<BrowserAutomationSession>> {
        self.automation_session.as_ref()
    }

    pub fn control_mode(&self) -> BrowserControlMode {
        match self.automation_session.as_ref().map(|s| s.control_mode()) {
            Some(BrowserControlMode::Idle) => {
                if matches!(self.control_mode, BrowserControlMode::AiControlling { .. }) {
                    BrowserControlMode::Idle
                } else {
                    self.control_mode.clone()
                }
            }
            None => self.control_mode.clone(),
            Some(active) => active,
        }
    }

    pub fn is_externally_occluded(&self) -> bool {
        self.external_occluded
    }

    pub fn is_workspace_visible(&self) -> bool {
        self.workspace_visible
    }

    pub fn is_workspace_occluded(&self) -> bool {
        self.external_occluded || !self.workspace_visible
    }

    pub fn is_occluded(&self) -> bool {
        self.external_occluded
            || !self.workspace_visible
            || self.active_engine != BrowserEngineKind::WkWebView
    }

    /// True when native macOS `WKWebView` may be displayed in either Fullscreen `BrowserWorkspace`
    /// OR the Chats Right Side Panel Browser.
    pub fn is_wkwebview_surface_visible(&self) -> bool {
        self.active_engine == BrowserEngineKind::WkWebView
            && (!self.is_workspace_occluded()
                || (self.side_panel_preview_active && !self.side_panel_occluded))
    }

    pub fn is_native_webview_visible(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.wkwebviews.values().any(|wv| !wv.is_hidden())
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    pub fn has_pending_webview_focus_claim(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            let main_claim = self.is_wkwebview_surface_visible()
                && self
                    .active_wkwebview()
                    .is_some_and(|wv| !wv.is_hidden() && wv.has_pending_became_first_responder());
            let floating_claim = self.floating_visible_tab_ids.iter().any(|tid| {
                self.wkwebviews
                    .get(tid)
                    .is_some_and(|wv| !wv.is_hidden() && wv.has_pending_became_first_responder())
            });
            main_claim || floating_claim
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    pub fn consume_webview_focus_claim(&mut self, cx: &mut Context<Self>) -> bool {
        #[cfg(target_os = "macos")]
        {
            let mut claimed = false;
            if self.is_wkwebview_surface_visible()
                && self
                    .active_wkwebview()
                    .is_some_and(|wv| !wv.is_hidden() && wv.take_became_first_responder())
            {
                claimed = true;
            }
            for tid in &self.floating_visible_tab_ids {
                if self
                    .wkwebviews
                    .get(tid)
                    .is_some_and(|wv| !wv.is_hidden() && wv.take_became_first_responder())
                {
                    claimed = true;
                }
            }
            if claimed {
                if self.active_input != ActiveBrowserInput::None {
                    self.assign_active_input(ActiveBrowserInput::None);
                    cx.notify();
                }
                return true;
            }
            false
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = cx;
            false
        }
    }

    /// Returns `true` when a visible floating browser tab's native `WKWebView` holds keyboard focus.
    pub fn has_focused_floating_wkwebview(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.active_engine == BrowserEngineKind::WkWebView
                && !self.drag_passthrough
                && self.floating_visible_tab_ids.iter().any(|tid| {
                    self.wkwebviews
                        .get(tid)
                        .is_some_and(|wv| !wv.is_hidden() && wv.has_keyboard_focus())
                })
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Returns `true` when any visible `BrowserWorkspace` native `WKWebView` (standalone workspace,
    /// side-panel preview, or visible floating browser tab) currently owns keyboard focus.
    pub fn has_any_focused_wkwebview(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            let main_focused = self.is_wkwebview_surface_visible()
                && !self.drag_passthrough
                && self
                    .active_wkwebview()
                    .is_some_and(|wv| !wv.is_hidden() && wv.has_keyboard_focus());
            main_focused || self.has_focused_floating_wkwebview()
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    pub fn set_native_webview_hidden(&mut self, hidden: bool) {
        #[cfg(target_os = "macos")]
        {
            if hidden {
                for (k, wv) in self.wkwebviews.iter_mut() {
                    if self.floating_visible_tab_ids.contains(k) {
                        continue;
                    }
                    wv.set_allow_first_responder(false);
                    wv.set_hidden(true);
                }
            } else {
                let active_key = self.active_wkwebview_tab_key();
                for (k, wv) in self.wkwebviews.iter_mut() {
                    if *k == active_key || self.floating_visible_tab_ids.contains(k) {
                        wv.set_hidden(false);
                    } else {
                        wv.set_allow_first_responder(false);
                        wv.set_hidden(true);
                    }
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = hidden;
    }

    pub(crate) fn destroy_wkwebview_for_tab(&mut self, tab_key: &str) {
        #[cfg(target_os = "macos")]
        {
            if let Some(mut wv) = self.wkwebviews.remove(tab_key) {
                wv.destroy();
            }
            self.wkwebview_listeners.remove(tab_key);
            self.wkwebview_pending_urls.remove(tab_key);
            self.wkwebview_last_warm_snap_attempt.remove(tab_key);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = tab_key;
    }

    /// Reconciles the set of Browser tab IDs currently mounted inside visible chat-bound floating
    /// windows and immediately hides any native `WKWebView` belonging to another chat or modal-occluded state.
    pub fn sync_floating_visible_tabs(
        &mut self,
        visible_ids: std::collections::HashSet<String>,
        modal_occluded: bool,
    ) {
        let next = if modal_occluded {
            std::collections::HashSet::new()
        } else {
            visible_ids
        };
        #[cfg(target_os = "macos")]
        {
            let active_key = self.active_wkwebview_tab_key();
            let main_visible = self.is_wkwebview_surface_visible() && !modal_occluded;
            for (k, wv) in self.wkwebviews.iter_mut() {
                let keep_visible =
                    next.contains(k) || (main_visible && *k == active_key);
                if !keep_visible {
                    wv.set_allow_first_responder(false);
                    wv.set_hidden(true);
                }
            }
        }
        self.floating_visible_tab_ids = next;
    }

    /// Toggles hit-test pass-through on all attached native `WKWebView`s during GPUI drag/resize.
    pub fn set_drag_passthrough(&mut self, passthrough: bool) {
        self.drag_passthrough = passthrough;
        #[cfg(target_os = "macos")]
        for wv in self.wkwebviews.values() {
            wv.set_drag_passthrough(passthrough);
        }
    }

    /// Toggles click-to-dismiss hit-test pass-through on attached native `WKWebView`s while a
    /// disjoint transparent popover is open, keeping visible surfaces live and immediately warming
    /// their BGRA8 freeze-frame snapshots.
    pub fn set_popover_passthrough(&mut self, passthrough: bool) {
        #[cfg(target_os = "macos")]
        let entering = !self.popover_passthrough && passthrough;
        self.popover_passthrough = passthrough;
        #[cfg(target_os = "macos")]
        for wv in self.wkwebviews.values_mut() {
            wv.set_popover_passthrough(passthrough);
            if passthrough {
                wv.set_allow_first_responder(false);
            }
            if entering && !wv.is_hidden() {
                wv.request_bgra_snapshot();
            }
        }
    }

    /// Raises the native `WKWebView` for `tab_id` to the front of its parent `NSView` z-order.
    pub fn bring_tab_wkwebview_to_front(&self, tab_id: &str) {
        #[cfg(target_os = "macos")]
        if let Some(wv) = self.wkwebviews.get(tab_id) {
            wv.bring_to_front();
        }
        #[cfg(not(target_os = "macos"))]
        let _ = tab_id;
    }

    /// Returns a live `BrowserSessionBackend` for `tab_id` when available (used for live bot
    /// page-text extraction on chat-bound floating browser tabs).
    pub fn backend_for_tab(
        &self,
        tab_id: &str,
    ) -> Option<Arc<dyn BrowserSessionBackend>> {
        #[cfg(target_os = "macos")]
        if let Some(wv) = self.wkwebviews.get(tab_id) {
            let backend: Arc<dyn BrowserSessionBackend> = wv.backend();
            return Some(backend);
        }
        if self.session.active_tab_id.as_deref() == Some(tab_id) {
            return self.active_backend.clone();
        }
        self.session_registry
            .get_session(tab_id)
            .map(|s| s.backend())
    }

    pub fn is_cdp_surface_visible(&self) -> bool {
        !self.is_workspace_occluded()
            || (self.side_panel_preview_active && !self.side_panel_occluded)
    }

    pub fn is_side_panel_preview_active(&self) -> bool {
        self.side_panel_preview_active
    }

    pub fn is_side_panel_occluded(&self) -> bool {
        self.side_panel_occluded
    }

    pub fn set_side_panel_occluded(&mut self, occluded: bool, cx: &mut Context<Self>) {
        if self.side_panel_occluded == occluded {
            return;
        }
        let was_visible = self.is_cdp_surface_visible();
        self.side_panel_occluded = occluded;
        if !self.is_wkwebview_surface_visible() {
            self.set_native_webview_hidden(true);
        }
        self.sync_cef_visibility(cx);
        if was_visible != self.is_cdp_surface_visible() {
            self.sync_cdp_surface_interactivity(cx);
            if !self.is_cdp_surface_visible() {
                if let Some(ref surface) = self.cdp_surface {
                    surface.update(cx, |s, _| s.stop_auto_refresh());
                }
            }
        }
        cx.notify();
    }

    pub fn set_side_panel_preview_active(&mut self, active: bool, cx: &mut Context<Self>) {
        let changed = self.side_panel_preview_active != active;
        self.side_panel_preview_active = active;
        if !self.is_wkwebview_surface_visible() {
            self.set_native_webview_hidden(true);
        }
        // CRITICAL: Sync CEF visibility BEFORE focusing the active tab so `CefEngineHost` sets
        // `ui_visible = true` and `CefEngineSurface` sets `visible = true` before `focus_tab`
        // computes `SetVisibleTabs` and frames begin arriving over Mach IOSurface!
        self.sync_cef_visibility(cx);
        if active && self.active_engine == BrowserEngineKind::CefEngine {
            let active_host = self.active_cef_host();
            if !Self::is_headless_or_offline_env()
                && active_host.is_installed()
                && !active_host.is_connected()
            {
                active_host.connect_async();
            }
            if let Some((host, tid)) = self.active_cef_tab_target() {
                if let Some(ref surface) = self.cef_surface {
                    let host_clone = Arc::clone(&host);
                    surface.update(cx, |s, scx| {
                        s.set_host_and_tab(host_clone, tid, scx);
                        s.sync_latest_frame(scx);
                    });
                }
                host.focus_tab(tid);
            }
        }
        if !changed {
            if active {
                if let Some(ref surface) = self.cdp_surface {
                    surface.update(cx, |s, scx| {
                        s.ensure_auto_refresh(std::time::Duration::from_millis(900), scx);
                    });
                }
            }
            return;
        }
        self.sync_cdp_surface_interactivity(cx);
        if let Some(ref surface) = self.cdp_surface {
            if self.is_cdp_surface_visible() {
                surface.update(cx, |s, scx| {
                    if !s.has_rendered_frame() && !s.is_refreshing() {
                        s.refresh_frame(scx);
                    }
                    s.ensure_auto_refresh(std::time::Duration::from_millis(900), scx);
                });
            } else {
                surface.update(cx, |s, _| s.stop_auto_refresh());
            }
        }
        cx.notify();
    }

    /// Signals to the active live browser surface (`CefEngineSurface` / `CdpViewportSurface`)
    /// that its hosting layout container transitioned (e.g. Full View <-> Split View, SidePanel
    /// split/maximize/swap, or Browser Workspace <-> Chat+SidePanel) so the next paint pass
    /// forces a fresh viewport resize and verifies frame convergence.
    pub fn notify_surface_view_transition(&mut self, cx: &mut Context<Self>) {
        if let Some(ref surface) = self.cef_surface {
            surface.update(cx, |s, scx| s.notify_view_transition(scx));
        }
        if let Some(ref surface) = self.cdp_surface {
            surface.update(cx, |s, scx| s.request_repaint_resize(scx));
        }
    }

    /// Atomically updates all four workspace/side-panel visibility flags before synchronizing CEF
    /// visibility once, preventing a transient `SetVisibleTabs([])` (`was_hidden(1)`) sleep ->
    /// wake cycle when moving between `BrowserWorkspace` full view and Chat+SidePanel Browser.
    pub fn sync_visibility_state(
        &mut self,
        workspace_visible: bool,
        external_occluded: bool,
        side_panel_occluded: bool,
        side_panel_preview_active: bool,
        cx: &mut Context<Self>,
    ) {
        let prev_workspace_visible = self.workspace_visible;
        let prev_external_occluded = self.external_occluded;
        let prev_side_panel_occluded = self.side_panel_occluded;
        let prev_side_panel_preview = self.side_panel_preview_active;
        let was_workspace_occluded = self.is_workspace_occluded();
        let was_cdp_visible = self.is_cdp_surface_visible();
        let prev_in_workspace = !was_workspace_occluded;
        let prev_in_side_panel = prev_side_panel_preview && !prev_side_panel_occluded;

        let any_flag_changed = prev_workspace_visible != workspace_visible
            || prev_external_occluded != external_occluded
            || prev_side_panel_occluded != side_panel_occluded
            || prev_side_panel_preview != side_panel_preview_active;

        self.workspace_visible = workspace_visible;
        self.external_occluded = external_occluded;
        self.side_panel_occluded = side_panel_occluded;
        self.side_panel_preview_active = side_panel_preview_active;

        if !self.is_wkwebview_surface_visible() {
            self.set_native_webview_hidden(true);
        }

        let now_cdp_visible = self.is_cdp_surface_visible();
        let now_in_workspace = !self.is_workspace_occluded();
        let now_in_side_panel = side_panel_preview_active && !side_panel_occluded;
        let host_container_changed =
            prev_in_workspace != now_in_workspace || prev_in_side_panel != now_in_side_panel;

        self.sync_cef_visibility(cx);

        if now_cdp_visible && (host_container_changed || !was_cdp_visible) {
            self.notify_surface_view_transition(cx);
        }

        if now_cdp_visible
            && (host_container_changed || !was_cdp_visible)
            && self.active_engine == BrowserEngineKind::CefEngine
        {
            let active_host = self.active_cef_host();
            if !Self::is_headless_or_offline_env()
                && active_host.is_installed()
                && !active_host.is_connected()
            {
                active_host.connect_async();
            }
            if let Some((host, tid)) = self.active_cef_tab_target() {
                if let Some(ref surface) = self.cef_surface {
                    let host_clone = Arc::clone(&host);
                    surface.update(cx, |s, scx| {
                        s.set_host_and_tab(host_clone, tid, scx);
                        s.sync_latest_frame(scx);
                    });
                }
                host.focus_tab(tid);
            }
        }

        if !any_flag_changed {
            if side_panel_preview_active && now_cdp_visible {
                if let Some(ref surface) = self.cdp_surface {
                    surface.update(cx, |s, scx| {
                        s.ensure_auto_refresh(std::time::Duration::from_millis(900), scx);
                    });
                }
            }
            return;
        }

        self.sync_cdp_surface_interactivity(cx);
        if let Some(ref surface) = self.cdp_surface {
            if now_cdp_visible {
                surface.update(cx, |s, scx| {
                    if !s.has_rendered_frame() && !s.is_refreshing() {
                        s.refresh_frame(scx);
                    }
                    s.ensure_auto_refresh(std::time::Duration::from_millis(900), scx);
                });
            } else {
                surface.update(cx, |s, _| s.stop_auto_refresh());
            }
        }
        cx.notify();
    }

    fn sync_wkwebview_ai_control_state(&self) {
        #[cfg(target_os = "macos")]
        {
            let ai_ctrl = matches!(self.control_mode(), BrowserControlMode::AiControlling { .. });
            let active_key = self.active_wkwebview_tab_key();
            if let Some(wv) = self.wkwebviews.get(&active_key) {
                wv.set_ai_controlling(ai_ctrl);
            }
        }
    }

    fn sync_cdp_surface_interactivity(&self, cx: &mut Context<Self>) {
        self.sync_wkwebview_ai_control_state();
        let interactive = self.is_cdp_surface_visible()
            && !matches!(self.control_mode(), BrowserControlMode::AiControlling { .. })
            && !(self.design_mode.enabled && self.design_mode.picker_active);
        if let Some(ref surface) = self.cef_surface {
            surface.update(cx, |s, _| s.set_interactive_enabled(interactive));
        }
        if let Some(ref surface) = self.cdp_surface {
            surface.update(cx, |s, _| s.set_interactive_enabled(interactive));
        }
    }

    pub(crate) fn sync_cef_visibility(&self, cx: &mut Context<Self>) {
        let is_shown =
            self.active_engine == BrowserEngineKind::CefEngine && self.is_cdp_surface_visible();
        let active_host = self.active_cef_host();
        self.cef_host
            .set_ui_visible(is_shown && Arc::ptr_eq(&active_host, &self.cef_host));
        for host in self.tab_cef_hosts.values() {
            if !Arc::ptr_eq(host, &self.cef_host) {
                host.set_ui_visible(is_shown && Arc::ptr_eq(host, &active_host));
            }
        }
        if let Some(ref surface) = self.cef_surface {
            surface.update(cx, |s, scx| s.set_visible(is_shown, scx));
        }
    }

    pub fn set_occluded(&mut self, occluded: bool, cx: &mut Context<Self>) {
        let was_workspace_occluded = self.is_workspace_occluded();
        self.external_occluded = occluded;
        if !self.is_wkwebview_surface_visible() {
            self.set_native_webview_hidden(true);
        }
        if was_workspace_occluded != self.is_workspace_occluded() {
            self.sync_cef_visibility(cx);
            self.sync_cdp_surface_interactivity(cx);
            if !self.is_cdp_surface_visible() {
                if let Some(ref surface) = self.cdp_surface {
                    surface.update(cx, |s, _| s.stop_auto_refresh());
                }
            }
        }
        cx.notify();
    }

    pub fn set_workspace_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        let was_workspace_occluded = self.is_workspace_occluded();
        self.workspace_visible = visible;
        self.sync_cef_visibility(cx);
        if visible && self.active_engine == BrowserEngineKind::CefEngine {
            let active_host = self.active_cef_host();
            if !Self::is_headless_or_offline_env()
                && active_host.is_installed()
                && !active_host.is_connected()
            {
                active_host.connect_async();
            }
            if let Some((host, tid)) = self.active_cef_tab_target() {
                if let Some(ref surface) = self.cef_surface {
                    let host_clone = Arc::clone(&host);
                    surface.update(cx, |s, scx| {
                        s.set_host_and_tab(host_clone, tid, scx);
                        s.sync_latest_frame(scx);
                    });
                }
                host.focus_tab(tid);
            }
        }
        if !self.is_wkwebview_surface_visible() {
            self.set_native_webview_hidden(true);
        }
        if was_workspace_occluded != self.is_workspace_occluded() {
            self.sync_cdp_surface_interactivity(cx);
            if !self.is_cdp_surface_visible() {
                if let Some(ref surface) = self.cdp_surface {
                    surface.update(cx, |s, _| s.stop_auto_refresh());
                }
            }
        }
        cx.notify();
    }

    pub fn has_focused_text_input(&self) -> bool {
        self.active_input != ActiveBrowserInput::None
    }

    pub fn is_cdp_viewport_focused(&self, window: &Window, cx: &App) -> bool {
        if self.is_workspace_occluded() || self.active_input != ActiveBrowserInput::None {
            return false;
        }
        match self.active_engine {
            BrowserEngineKind::CefEngine => self
                .cef_surface
                .as_ref()
                .is_some_and(|s| s.read(cx).focus_handle(cx).is_focused(window)),
            BrowserEngineKind::RustCdp => self
                .cdp_surface
                .as_ref()
                .is_some_and(|s| s.read(cx).focus_handle(cx).is_focused(window)),
            BrowserEngineKind::WkWebView => {
                #[cfg(target_os = "macos")]
                {
                    self.active_wkwebview()
                        .is_some_and(|wv| wv.has_keyboard_focus())
                }
                #[cfg(not(target_os = "macos"))]
                {
                    false
                }
            }
        }
    }

    /// Returns `true` when the embedded Side Panel browser surface (`CefEngineSurface`,
    /// `CdpViewportSurface`, or native macOS `WKWebView`) holds keyboard focus so typing into web
    /// inputs never leaks into the chat composer or loses focus on the next frame.
    pub fn is_side_panel_surface_focused(&self, window: &Window, cx: &App) -> bool {
        if !self.side_panel_preview_active {
            return false;
        }
        match self.active_engine {
            BrowserEngineKind::CefEngine => self
                .cef_surface
                .as_ref()
                .is_some_and(|s| s.read(cx).focus_handle(cx).is_focused(window)),
            BrowserEngineKind::RustCdp => self
                .cdp_surface
                .as_ref()
                .is_some_and(|s| s.read(cx).focus_handle(cx).is_focused(window)),
            BrowserEngineKind::WkWebView => {
                #[cfg(target_os = "macos")]
                {
                    self.is_wkwebview_surface_visible()
                        && self
                            .active_wkwebview()
                            .is_some_and(|wv| wv.has_keyboard_focus())
                }
                #[cfg(not(target_os = "macos"))]
                {
                    false
                }
            }
        }
    }

    pub fn active_input_generation(&self) -> u64 {
        self.active_input_generation
    }

    pub fn last_set_active_input_had_window(&self) -> bool {
        self.last_set_active_input_had_window
    }

    pub(crate) fn clear_last_set_active_input_had_window(&mut self) {
        self.last_set_active_input_had_window = false;
    }

    pub(crate) fn assign_active_input(&mut self, target: ActiveBrowserInput) {
        if target == ActiveBrowserInput::None {
            self.last_set_active_input_had_window = false;
        }
        if self.active_input != target {
            self.active_input = target;
            self.active_input_generation = self.active_input_generation.wrapping_add(1);
        }
    }

    pub fn set_active_input(
        &mut self,
        target: ActiveBrowserInput,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let is_non_none = target != ActiveBrowserInput::None;
        let changed = self.active_input != target;
        self.assign_active_input(target);
        if changed {
            if is_non_none {
                crate::components::ui::unified_input_reset_on_focus_change(
                    cx,
                    crate::components::ui::ImeAnchorKey::BrowserInput,
                );
            } else {
                crate::components::ui::unified_input_force_reset(
                    cx,
                    crate::components::ui::ImeAnchorKey::BrowserInput,
                );
            }
        }
        if is_non_none {
            self.blur_active_wkwebview();
        }
        if is_non_none && window.is_some() {
            self.last_set_active_input_had_window = true;
        }
        if let Some(win) = window {
            self.focus_handle.focus(win);
        }
        cx.notify();
    }

    pub fn set_inspector_tab(&mut self, tab: BrowserInspectorTab, cx: &mut Context<Self>) {
        self.inspector_tab = tab;
        if self
            .active_input
            .owner_inspector_tab()
            .is_some_and(|owner| owner != tab)
        {
            self.assign_active_input(ActiveBrowserInput::None);
        }
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
    }

    pub fn is_active_input_masked(&self) -> bool {
        matches!(
            self.active_input,
            ActiveBrowserInput::AuthPassword
                | ActiveBrowserInput::SaveLoginPassword
                | ActiveBrowserInput::FpProxyPass
        )
    }

    pub fn is_active_input_multiline(&self) -> bool {
        matches!(
            self.active_input,
            ActiveBrowserInput::BrowserDockInput
                | ActiveBrowserInput::CookieImport
                | ActiveBrowserInput::CopilotPrompt
                | ActiveBrowserInput::DesignNote
        )
    }

    fn active_input_mut(&mut self) -> Option<(&mut String, bool)> {
        match &self.active_input {
            ActiveBrowserInput::None => None,
            ActiveBrowserInput::AddressBar => Some((&mut self.url_input, false)),
            ActiveBrowserInput::FindInPage => Some((&mut self.opencode_ui.find_query_draft, false)),
            ActiveBrowserInput::DeviceWidth => {
                Some((&mut self.opencode_ui.device_width_draft, false))
            }
            ActiveBrowserInput::DeviceHeight => {
                Some((&mut self.opencode_ui.device_height_draft, false))
            }
            ActiveBrowserInput::DialogPrompt => {
                Some((&mut self.opencode_ui.dialog_prompt_draft, false))
            }
            ActiveBrowserInput::AuthUsername => {
                Some((&mut self.opencode_ui.auth_username_draft, false))
            }
            ActiveBrowserInput::AuthPassword => {
                Some((&mut self.opencode_ui.auth_password_draft, false))
            }
            ActiveBrowserInput::SaveLoginUsername => {
                Some((&mut self.opencode_ui.save_login_username_draft, false))
            }
            ActiveBrowserInput::SaveLoginPassword => {
                Some((&mut self.opencode_ui.save_login_password_draft, false))
            }
            ActiveBrowserInput::BrowserDockInput => Some((&mut self.dock.draft, true)),
            ActiveBrowserInput::ProfileName => Some((&mut self.recorder.profile_draft, false)),
            ActiveBrowserInput::CookieImport => Some((&mut self.recorder.cookie_import_draft, true)),
            ActiveBrowserInput::FpProfileName => Some((&mut self.fingerprint.name_draft, false)),
            ActiveBrowserInput::FpProxyHost => {
                Some((&mut self.fingerprint.proxy_host_draft, false))
            }
            ActiveBrowserInput::FpProxyPort => {
                Some((&mut self.fingerprint.proxy_port_draft, false))
            }
            ActiveBrowserInput::FpProxyUser => {
                Some((&mut self.fingerprint.proxy_user_draft, false))
            }
            ActiveBrowserInput::FpProxyPass => {
                Some((&mut self.fingerprint.proxy_pass_draft, false))
            }
            ActiveBrowserInput::FpTimezone => Some((&mut self.fingerprint.timezone_draft, false)),
            ActiveBrowserInput::FpLocale => Some((&mut self.fingerprint.locale_draft, false)),
            ActiveBrowserInput::FpNotes => Some((&mut self.fingerprint.notes_draft, false)),
            ActiveBrowserInput::CopilotPrompt => {
                Some((&mut self.recorder.copilot_prompt_draft, true))
            }
            ActiveBrowserInput::DistillName => Some((&mut self.recorder.distill_name_draft, false)),
            ActiveBrowserInput::DistillVersion => {
                Some((&mut self.recorder.distill_version_draft, false))
            }
            ActiveBrowserInput::DistillCategory => {
                Some((&mut self.recorder.distill_category_draft, false))
            }
            ActiveBrowserInput::DistillDescription => {
                Some((&mut self.recorder.distill_description_draft, false))
            }
            ActiveBrowserInput::ScriptParam(name) => {
                let entry = self.recorder.param_inputs.entry(name.clone()).or_default();
                Some((entry, false))
            }
            ActiveBrowserInput::StoreSearch => Some((&mut self.store.search_query_draft, false)),
            ActiveBrowserInput::StoreChangelog => Some((&mut self.store.changelog_draft, false)),
            ActiveBrowserInput::DesignNote => Some((&mut self.design_mode.note_draft, true)),
            ActiveBrowserInput::DesignSelectorQuery => {
                Some((&mut self.design_mode.selector_query_draft, false))
            }
        }
    }

    fn apply_post_edit_side_effects(&mut self, target: &ActiveBrowserInput, cx: &mut Context<Self>) {
        match target {
            ActiveBrowserInput::AddressBar => {
                self.address_suggestions_open = !self.url_input.is_empty();
                self.address_suggestion_active_idx = None;
            }
            ActiveBrowserInput::FindInPage => {
                self.update_find_query(cx);
                return;
            }
            ActiveBrowserInput::DeviceWidth | ActiveBrowserInput::DeviceHeight => {
                self.apply_device_dimensions_from_drafts(cx);
                return;
            }
            _ => {}
        }
        cx.notify();
    }

    pub fn set_active_input_text(&mut self, next: String, cx: &mut Context<Self>) -> bool {
        let target = self.active_input.clone();
        let Some((buf, _)) = self.active_input_mut() else {
            return false;
        };
        *buf = next;
        self.apply_post_edit_side_effects(&target, cx);
        true
    }

    pub fn active_input_text(&self) -> String {
        match &self.active_input {
            ActiveBrowserInput::None => String::new(),
            ActiveBrowserInput::AddressBar => self.url_input.clone(),
            ActiveBrowserInput::FindInPage => self.opencode_ui.find_query_draft.clone(),
            ActiveBrowserInput::DeviceWidth => self.opencode_ui.device_width_draft.clone(),
            ActiveBrowserInput::DeviceHeight => self.opencode_ui.device_height_draft.clone(),
            ActiveBrowserInput::DialogPrompt => self.opencode_ui.dialog_prompt_draft.clone(),
            ActiveBrowserInput::AuthUsername => self.opencode_ui.auth_username_draft.clone(),
            ActiveBrowserInput::AuthPassword => self.opencode_ui.auth_password_draft.clone(),
            ActiveBrowserInput::SaveLoginUsername => {
                self.opencode_ui.save_login_username_draft.clone()
            }
            ActiveBrowserInput::SaveLoginPassword => {
                self.opencode_ui.save_login_password_draft.clone()
            }
            ActiveBrowserInput::BrowserDockInput => self.dock.draft.clone(),
            ActiveBrowserInput::ProfileName => self.recorder.profile_draft.clone(),
            ActiveBrowserInput::CookieImport => self.recorder.cookie_import_draft.clone(),
            ActiveBrowserInput::FpProfileName => self.fingerprint.name_draft.clone(),
            ActiveBrowserInput::FpProxyHost => self.fingerprint.proxy_host_draft.clone(),
            ActiveBrowserInput::FpProxyPort => self.fingerprint.proxy_port_draft.clone(),
            ActiveBrowserInput::FpProxyUser => self.fingerprint.proxy_user_draft.clone(),
            ActiveBrowserInput::FpProxyPass => self.fingerprint.proxy_pass_draft.clone(),
            ActiveBrowserInput::FpTimezone => self.fingerprint.timezone_draft.clone(),
            ActiveBrowserInput::FpLocale => self.fingerprint.locale_draft.clone(),
            ActiveBrowserInput::FpNotes => self.fingerprint.notes_draft.clone(),
            ActiveBrowserInput::CopilotPrompt => self.recorder.copilot_prompt_draft.clone(),
            ActiveBrowserInput::DistillName => self.recorder.distill_name_draft.clone(),
            ActiveBrowserInput::DistillVersion => self.recorder.distill_version_draft.clone(),
            ActiveBrowserInput::DistillCategory => self.recorder.distill_category_draft.clone(),
            ActiveBrowserInput::DistillDescription => {
                self.recorder.distill_description_draft.clone()
            }
            ActiveBrowserInput::ScriptParam(name) => self
                .recorder
                .param_inputs
                .get(name)
                .cloned()
                .unwrap_or_default(),
            ActiveBrowserInput::StoreSearch => self.store.search_query_draft.clone(),
            ActiveBrowserInput::StoreChangelog => self.store.changelog_draft.clone(),
            ActiveBrowserInput::DesignNote => self.design_mode.note_draft.clone(),
            ActiveBrowserInput::DesignSelectorQuery => {
                self.design_mode.selector_query_draft.clone()
            }
        }
    }

    pub fn clear_active_input(&mut self, cx: &mut Context<Self>) {
        let target = self.active_input.clone();
        if let Some((buf, _)) = self.active_input_mut() {
            buf.clear();
            crate::components::ui::unified_input_force_reset(
                cx,
                crate::components::ui::ImeAnchorKey::BrowserInput,
            );
            if target == ActiveBrowserInput::AddressBar {
                self.address_suggestion_active_idx = None;
            } else if target == ActiveBrowserInput::FindInPage {
                self.update_find_query(cx);
                return;
            }
            cx.notify();
        }
    }

    pub fn insert_text_to_active_input(
        &mut self,
        raw_text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let target = self.active_input.clone();
        let allow_newlines = self.is_active_input_multiline();
        let clean = sanitize_paste_text(raw_text, allow_newlines);
        if clean.is_empty() || self.active_input == ActiveBrowserInput::None {
            return false;
        }
        let mut buf = self.active_input_text();
        let mutated = crate::components::ui::unified_input_edit(
            cx,
            crate::components::ui::ImeAnchorKey::BrowserInput,
            &mut buf,
            |st, text| st.insert_text(text, &clean),
        );
        if mutated {
            if let Some((dst, _)) = self.active_input_mut() {
                *dst = buf;
            }
            crate::components::ui::notify_caret_activity();
            self.apply_post_edit_side_effects(&target, cx);
        }
        true
    }

    /// Handles unified Cmd/Ctrl editing shortcuts (`A`, `C`, `X`, `V`, `Z`, `Y`, arrows,
    /// `Backspace`, `Delete`) for the active browser input field.
    pub fn handle_active_input_shortcut(
        &mut self,
        key: &str,
        is_shift: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active_input == ActiveBrowserInput::None {
            return false;
        }
        let target = self.active_input.clone();
        let masked = self.is_active_input_masked();
        let allow_newlines = self.is_active_input_multiline();
        let clip_text = if key.eq_ignore_ascii_case("v") {
            cx.read_from_clipboard().and_then(|item| item.text())
        } else {
            None
        };
        let mut buf = self.active_input_text();
        let outcome = crate::components::ui::unified_input_edit(
            cx,
            crate::components::ui::ImeAnchorKey::BrowserInput,
            &mut buf,
            |st, text| {
                st.apply_shortcut(
                    text,
                    key,
                    is_shift,
                    masked,
                    allow_newlines,
                    clip_text.as_deref(),
                )
            },
        );
        if !outcome.handled {
            return false;
        }
        if let Some(clip) = outcome.write_clipboard {
            cx.write_to_clipboard(ClipboardItem::new_string(clip));
        }
        if outcome.mutated {
            if let Some((dst, _)) = self.active_input_mut() {
                *dst = buf;
            }
            self.apply_post_edit_side_effects(&target, cx);
        } else {
            cx.notify();
        }
        crate::components::ui::notify_caret_activity();
        true
    }

    pub fn handle_non_char_key_input(
        &mut self,
        key: &str,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.handle_non_char_key_input_with_shift(key, false, is_alt, cx)
    }

    pub fn handle_non_char_key_input_with_shift(
        &mut self,
        key: &str,
        is_shift: bool,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if key == "escape" {
            if self.page_menu_open
                || self.tab_context_menu_tab_id.is_some()
                || self.login_import.open
                || self.fingerprint.switcher_popover_open
                || self.opencode_ui.has_open_popover()
            {
                self.close_all_browser_popovers();
                cx.notify();
                return true;
            }
            if let Some(tab) = self.active_cef_tab_state() {
                if let Some(menu) = tab.context_menu {
                    self.active_cef_host()
                        .run_context_menu_action(tab.id, menu.id, None);
                    cx.notify();
                    return true;
                }
                if tab.inspecting {
                    self.active_cef_host().set_inspect(tab.id, false);
                    cx.notify();
                    return true;
                }
                if let Some(dlg) = tab.prompts.dialog.open() {
                    self.answer_active_js_dialog(tab.id, dlg.id, false, cx);
                    return true;
                }
                if let Some(auth) = tab.prompts.auth.active() {
                    self.answer_active_http_auth(tab.id, auth.challenge.id, false, cx);
                    return true;
                }
            }
            if self.active_input == ActiveBrowserInput::FindInPage {
                self.close_find_bar(cx);
                return true;
            }
            if self.active_input != ActiveBrowserInput::None {
                self.address_suggestions_open = false;
                self.address_suggestion_active_idx = None;
                self.assign_active_input(ActiveBrowserInput::None);
                crate::components::ui::unified_input_force_reset(
                    cx,
                    crate::components::ui::ImeAnchorKey::BrowserInput,
                );
                cx.notify();
                return true;
            }
            if self.opencode_ui.find_bar_open {
                self.close_find_bar(cx);
                return true;
            }
            if self.design_mode.enabled && self.design_mode.picker_active {
                self.set_design_picker_active(false, cx);
                return true;
            }
        }
        let target = self.active_input.clone();
        if target == ActiveBrowserInput::None {
            return false;
        }
        if target == ActiveBrowserInput::AddressBar && (key == "down" || key == "up") {
            let rows = self.current_address_suggestions();
            if !self.address_suggestions_open {
                self.address_suggestions_open = true;
                self.address_suggestion_active_idx = if rows.is_empty() { None } else { Some(0) };
                cx.notify();
                return true;
            }
            if !rows.is_empty() {
                let len = rows.len();
                let next = match (self.address_suggestion_active_idx, key == "down") {
                    (None, true) => 0,
                    (None, false) => len - 1,
                    (Some(i), true) => (i + 1) % len,
                    (Some(i), false) => (i + len - 1) % len,
                };
                self.address_suggestion_active_idx = Some(next);
                cx.notify();
            }
            return true;
        }
        if key == "backspace"
            && target == ActiveBrowserInput::BrowserDockInput
            && self.dock.draft.is_empty()
            && !self.dock.picked_elements.is_empty()
        {
            if let Some(removed) = self.dock.pop_picked_element() {
                self.cef_host.highlight_node(removed.element.tab_id, None);
            }
            cx.notify();
            return true;
        }
        let is_multiline = self.is_active_input_multiline();
        if matches!(
            key,
            "backspace" | "delete" | "left" | "right" | "home" | "end" | "up" | "down" | "space"
        ) {
            let allow_vertical = is_multiline;
            let mut buf = self.active_input_text();
            let out = crate::components::ui::unified_input_edit(
                cx,
                crate::components::ui::ImeAnchorKey::BrowserInput,
                &mut buf,
                |st, text| st.apply_non_char_key(text, key, is_shift, is_alt, allow_vertical),
            );
            if out.handled {
                if out.mutated {
                    if let Some((dst, _)) = self.active_input_mut() {
                        *dst = buf;
                    }
                    self.apply_post_edit_side_effects(&target, cx);
                } else {
                    cx.notify();
                }
                crate::components::ui::notify_caret_activity();
                return true;
            }
        }
        match key {
            "enter" | "return" => {
                if target == ActiveBrowserInput::BrowserDockInput {
                    if is_shift {
                        return self.insert_text_to_active_input("\n", cx);
                    }
                    self.submit_dock_message(cx);
                    return true;
                }
                if is_multiline {
                    match target {
                        ActiveBrowserInput::CopilotPrompt => {
                            if is_shift {
                                return self.insert_text_to_active_input("\n", cx);
                            }
                            self.trigger_copilot_prompt(cx);
                        }
                        _ => {
                            return self.insert_text_to_active_input("\n", cx);
                        }
                    }
                    return true;
                }
                match target {
                    ActiveBrowserInput::AddressBar => {
                        if self.address_suggestions_open {
                            if let Some(idx) = self.address_suggestion_active_idx {
                                let rows = self.current_address_suggestions();
                                if let Some(row) = rows.get(idx).cloned() {
                                    self.choose_address_suggestion(&row, cx);
                                    return true;
                                }
                            }
                        }
                        let url = self.url_input.clone();
                        self.address_suggestions_open = false;
                        self.address_suggestion_active_idx = None;
                        self.navigate(&url, cx);
                    }
                    ActiveBrowserInput::FindInPage => {
                        self.find_next(cx);
                    }
                    ActiveBrowserInput::DeviceWidth | ActiveBrowserInput::DeviceHeight => {
                        self.apply_device_dimensions_from_drafts(cx);
                        self.assign_active_input(ActiveBrowserInput::None);
                        cx.notify();
                    }
                    ActiveBrowserInput::DialogPrompt => {
                        if let Some(tab) = self.active_cef_tab_state() {
                            if let Some(dlg) = tab.prompts.dialog.open() {
                                self.answer_active_js_dialog(tab.id, dlg.id, true, cx);
                            }
                        }
                    }
                    ActiveBrowserInput::AuthUsername => {
                        self.set_active_input(ActiveBrowserInput::AuthPassword, None, cx);
                    }
                    ActiveBrowserInput::AuthPassword => {
                        if let Some(tab) = self.active_cef_tab_state() {
                            if let Some(auth) = tab.prompts.auth.active() {
                                self.answer_active_http_auth(tab.id, auth.challenge.id, true, cx);
                            }
                        }
                    }
                    ActiveBrowserInput::SaveLoginUsername => {
                        self.set_active_input(ActiveBrowserInput::SaveLoginPassword, None, cx);
                    }
                    ActiveBrowserInput::SaveLoginPassword => {
                        self.save_current_origin_login(cx);
                    }
                    ActiveBrowserInput::ProfileName => {
                        let name = self.recorder.profile_draft.trim().to_string();
                        if !name.is_empty() {
                            self.switch_profile(name, cx);
                        }
                    }
                    ActiveBrowserInput::FpProfileName => {
                        self.save_fingerprint_identity(cx);
                        self.assign_active_input(ActiveBrowserInput::None);
                    }
                    ActiveBrowserInput::FpProxyHost
                    | ActiveBrowserInput::FpProxyPort
                    | ActiveBrowserInput::FpProxyUser
                    | ActiveBrowserInput::FpProxyPass => {
                        self.save_fingerprint_proxy(cx);
                        self.assign_active_input(ActiveBrowserInput::None);
                    }
                    ActiveBrowserInput::FpTimezone
                    | ActiveBrowserInput::FpLocale
                    | ActiveBrowserInput::FpNotes => {
                        self.save_fingerprint_surface(cx);
                        self.assign_active_input(ActiveBrowserInput::None);
                    }
                    ActiveBrowserInput::StoreSearch => {
                        self.search_store_apps(cx);
                    }
                    ActiveBrowserInput::DesignSelectorQuery => {
                        let selector = self.design_mode.selector_query_draft.clone();
                        self.capture_design_element_by_selector(selector, cx);
                    }
                    _ => {
                        self.assign_active_input(ActiveBrowserInput::None);
                        cx.notify();
                    }
                }
                true
            }
            "tab" => {
                match target {
                    ActiveBrowserInput::DeviceWidth => {
                        self.set_active_input(ActiveBrowserInput::DeviceHeight, None, cx);
                    }
                    ActiveBrowserInput::DeviceHeight => {
                        self.set_active_input(ActiveBrowserInput::DeviceWidth, None, cx);
                    }
                    ActiveBrowserInput::AuthUsername => {
                        self.set_active_input(ActiveBrowserInput::AuthPassword, None, cx);
                    }
                    ActiveBrowserInput::AuthPassword => {
                        self.set_active_input(ActiveBrowserInput::AuthUsername, None, cx);
                    }
                    ActiveBrowserInput::SaveLoginUsername => {
                        self.assign_active_input(ActiveBrowserInput::SaveLoginPassword);
                    }
                    ActiveBrowserInput::SaveLoginPassword => {
                        self.assign_active_input(ActiveBrowserInput::SaveLoginUsername);
                    }
                    ActiveBrowserInput::FpProxyHost => {
                        self.set_active_input(ActiveBrowserInput::FpProxyPort, None, cx);
                    }
                    ActiveBrowserInput::FpProxyPort => {
                        self.set_active_input(ActiveBrowserInput::FpProxyUser, None, cx);
                    }
                    ActiveBrowserInput::FpProxyUser => {
                        self.set_active_input(ActiveBrowserInput::FpProxyPass, None, cx);
                    }
                    ActiveBrowserInput::FpProxyPass => {
                        self.set_active_input(ActiveBrowserInput::FpProxyHost, None, cx);
                    }
                    ActiveBrowserInput::FpTimezone => {
                        self.set_active_input(ActiveBrowserInput::FpLocale, None, cx);
                    }
                    ActiveBrowserInput::FpLocale => {
                        self.set_active_input(ActiveBrowserInput::FpNotes, None, cx);
                    }
                    ActiveBrowserInput::FpNotes => {
                        self.set_active_input(ActiveBrowserInput::FpTimezone, None, cx);
                    }
                    ActiveBrowserInput::DistillName => {
                        self.set_active_input(ActiveBrowserInput::DistillVersion, None, cx);
                    }
                    ActiveBrowserInput::DistillVersion => {
                        self.set_active_input(ActiveBrowserInput::DistillCategory, None, cx);
                    }
                    ActiveBrowserInput::DistillCategory => {
                        self.set_active_input(ActiveBrowserInput::DistillDescription, None, cx);
                    }
                    ActiveBrowserInput::DistillDescription => {
                        self.set_active_input(ActiveBrowserInput::DistillName, None, cx);
                    }
                    _ => {}
                }
                cx.notify();
                true
            }
            _ => false,
        }
    }

    pub(crate) fn register_current_backend_with_registry(
        &mut self,
        backend: Arc<dyn BrowserSessionBackend>,
        cx: &mut Context<Self>,
    ) {
        self.active_backend = Some(Arc::clone(&backend));
        let session = self
            .session_registry
            .register_active_backend(&self.active_session_id, backend);
        let should_attach_listener = self
            .automation_session
            .as_ref()
            .is_none_or(|existing| !Arc::ptr_eq(existing, &session));
        if should_attach_listener {
            self.control_mode = session.control_mode();
            self.automation_session = Some(Arc::clone(&session));
            self.start_automation_event_listener(session, cx);
        }
    }

    fn start_automation_event_listener(
        &mut self,
        session: Arc<BrowserAutomationSession>,
        cx: &mut Context<Self>,
    ) {
        self.event_listener_generation = self.event_listener_generation.wrapping_add(1);
        let generation = self.event_listener_generation;
        let mut rx = session.subscribe();
        let (mpsc_tx, mut mpsc_rx) = mpsc::unbounded::<BrowserAutomationEvent>();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        handle.spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if mpsc_tx.unbounded_send(ev).is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while let Some(ev) = mpsc_rx.next().await {
                let alive = weak
                    .update(app, |this, cx| {
                        if this.event_listener_generation != generation {
                            return false;
                        }
                        this.apply_automation_event(ev, cx);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply_automation_event(
        &mut self,
        ev: BrowserAutomationEvent,
        cx: &mut Context<Self>,
    ) {
        match ev {
            BrowserAutomationEvent::StepStarted {
                session_id,
                step_index,
                operation,
                locator,
                url,
            } => {
                let is_zh = self.language_id.starts_with("zh");
                let label = crate::views::browser::openbot_session::browser_action_label(
                    &operation, is_zh,
                );
                self.task_spaces.update_action_pill_for_session(
                    &session_id,
                    label,
                    is_zh,
                    Self::now_epoch_ms(),
                );
                let detail = locator
                    .as_ref()
                    .map(format_locator_summary)
                    .or(url)
                    .unwrap_or_default();
                self.recorder.push_log(
                    BrowserLogLevel::Info,
                    format!("Step #{} started: {operation}", step_index + 1),
                    detail,
                    None,
                );
            }
            BrowserAutomationEvent::StepCompleted {
                session_id,
                step_index,
                operation,
                duration_ms,
                locator,
                url,
                ..
            } => {
                let detail = locator
                    .as_ref()
                    .map(format_locator_summary)
                    .or(url.clone())
                    .unwrap_or_default();
                self.recorder.push_log(
                    BrowserLogLevel::Success,
                    format!("Step #{} done: {operation}", step_index + 1),
                    detail,
                    Some(duration_ms),
                );
                let is_active_tab = self.active_session_id == session_id
                    && self
                        .session
                        .active_tab_id
                        .as_deref()
                        .map_or(true, |aid| aid == session_id);
                if is_active_tab {
                    if let Some(u) = url {
                        if !self.cdp_nav_in_flight && self.pending_cdp_nav.is_none() {
                            self.current_url = u.clone();
                            if self.active_input != ActiveBrowserInput::AddressBar {
                                self.url_input = u;
                            }
                        }
                    }
                    if self.active_engine == BrowserEngineKind::RustCdp {
                        if let Some(ref surface) = self.cdp_surface {
                            if self.cdp_nav_in_flight {
                                self.pending_cdp_refresh = true;
                            }
                            surface.update(cx, |s, scx| s.refresh_frame(scx));
                        }
                    }
                    self.sync_active_tab_from_fields(cx);
                } else if let (Some(u), Some(tab)) =
                    (url, self.session.tab_by_id_mut(&session_id))
                {
                    if !u.trim().is_empty() {
                        tab.record_navigation(&u);
                    }
                }
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            }
            BrowserAutomationEvent::StepFailed {
                step_index,
                operation,
                duration_ms,
                error,
                ..
            } => {
                self.recorder.push_log(
                    BrowserLogLevel::Error,
                    format!("Step #{} failed: {operation}", step_index + 1),
                    error,
                    Some(duration_ms),
                );
            }
            BrowserAutomationEvent::TakeoverRequested {
                session_id,
                reason,
                paused_at_step,
                takeover_reason,
            } => {
                let is_zh = self.language_id.starts_with("zh");
                let waiting_mode = BrowserControlMode::WaitingForTakeover {
                    reason: reason.clone(),
                };
                self.agent_overlay.hide_cursor(&session_id);
                self.task_spaces.sync_agent_session_tab(
                    &session_id,
                    &self.dock.active_agent.name,
                    &waiting_mode,
                    Some(&reason),
                    is_zh,
                    Self::now_epoch_ms(),
                );
                let is_active_tab = self.active_session_id == session_id
                    && self
                        .session
                        .active_tab_id
                        .as_deref()
                        .map_or(true, |aid| aid == session_id);
                if let Some(tr) = takeover_reason {
                    self.takeover_reasons_by_tab
                        .insert(session_id.clone(), tr.clone());
                    if is_active_tab {
                        self.active_takeover_reason = Some(tr);
                    }
                }
                if is_active_tab {
                    self.control_mode = waiting_mode;
                    self.sync_cdp_surface_interactivity(cx);
                    if let Some(ref surface) = self.cdp_surface {
                        if self.active_engine == BrowserEngineKind::RustCdp
                            && self.cdp_nav_in_flight
                        {
                            self.pending_cdp_refresh = true;
                        }
                        surface.update(cx, |s, scx| {
                            s.refresh_frame(scx);
                        });
                    }
                }
                self.recorder.push_log(
                    BrowserLogLevel::Warning,
                    format!("Takeover requested at step #{}", paused_at_step + 1),
                    reason,
                    None,
                );
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            }
            BrowserAutomationEvent::ControlModeChanged {
                session_id, mode, ..
            } => {
                let is_zh = self.language_id.starts_with("zh");
                self.agent_overlay.on_control_mode_changed(&session_id, &mode);
                self.task_spaces.sync_agent_session_tab(
                    &session_id,
                    &self.dock.active_agent.name,
                    &mode,
                    None,
                    is_zh,
                    Self::now_epoch_ms(),
                );
                if matches!(
                    mode,
                    BrowserControlMode::AiControlling { .. } | BrowserControlMode::Idle
                ) {
                    self.takeover_reasons_by_tab.remove(&session_id);
                }
                let is_active_tab = self.active_session_id == session_id
                    && self
                        .session
                        .active_tab_id
                        .as_deref()
                        .map_or(true, |aid| aid == session_id);
                if is_active_tab {
                    if matches!(
                        mode,
                        BrowserControlMode::AiControlling { .. } | BrowserControlMode::Idle
                    ) {
                        self.active_takeover_reason = None;
                    }
                    self.control_mode = mode.clone();
                    self.sync_cdp_surface_interactivity(cx);
                    if let Some(ref surface) = self.cdp_surface {
                        if !matches!(mode, BrowserControlMode::AiControlling { .. })
                            && self.cdp_nav_in_flight
                        {
                            self.pending_cdp_refresh = true;
                        }
                        surface.update(cx, |s, scx| {
                            if !matches!(mode, BrowserControlMode::AiControlling { .. }) {
                                s.refresh_frame(scx);
                            }
                        });
                    }
                    if let Some(tab) = self.session.active_tab_mut() {
                        tab.user_control =
                            matches!(mode, BrowserControlMode::UserTakeover { .. });
                    }
                    self.sync_url_title_from_active_backend(cx);
                } else if let Some(tab) = self.session.tab_by_id_mut(&session_id) {
                    tab.user_control = matches!(mode, BrowserControlMode::UserTakeover { .. });
                }
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            }
            BrowserAutomationEvent::FrameUpdated {
                session_id,
                url,
                title,
                png_bytes,
                ..
            } => {
                let is_active_tab = self.active_session_id == session_id
                    && self
                        .session
                        .active_tab_id
                        .as_deref()
                        .map_or(true, |aid| aid == session_id);
                let url_valid = !url.trim().is_empty() && !url.trim().eq_ignore_ascii_case("about:blank");
                let title_valid =
                    !title.trim().is_empty() && !title.trim().eq_ignore_ascii_case("about:blank");
                if is_active_tab {
                    if url_valid && !self.cdp_nav_in_flight && self.pending_cdp_nav.is_none() {
                        self.current_url = url.clone();
                        if self.active_input != ActiveBrowserInput::AddressBar {
                            self.url_input = url.clone();
                        }
                    }
                    if title_valid {
                        self.page_title = title.clone();
                    }
                }
                let native_cef_active = self.active_engine == BrowserEngineKind::CefEngine
                    && self.cef_surface.is_some()
                    && (self.tab_cef_ids.contains_key(&session_id)
                        || self.active_session_id == session_id);
                if !png_bytes.is_empty() && !native_cef_active {
                    if let Ok((render_img, (w, h))) = decode_png_to_render_image(&png_bytes) {
                        if is_active_tab {
                            if let Some(ref surface) = self.cdp_surface {
                                let img_for_surf = Arc::clone(&render_img);
                                let u_opt = url_valid.then(|| url.clone());
                                let t_opt = title_valid.then(|| title.clone());
                                surface.update(cx, |s, scx| {
                                    s.apply_external_frame(
                                        img_for_surf,
                                        (w, h),
                                        u_opt,
                                        t_opt,
                                        scx,
                                    );
                                });
                            }
                        }
                        let now_ms = Utc::now().timestamp_millis().max(0) as u64;
                        let target_tab_id = if self.session.tab_by_id(&session_id).is_some() {
                            Some(session_id.clone())
                        } else if is_active_tab {
                            self.session.active_tab_id.clone()
                        } else {
                            None
                        };
                        if let Some(tab) = target_tab_id
                            .as_deref()
                            .and_then(|tid| self.session.tab_by_id_mut(tid))
                        {
                            if url_valid {
                                tab.record_navigation(&url);
                            }
                            if title_valid {
                                tab.title = title.clone();
                            }
                            tab.loading = false;
                            tab.preview.image = Some(render_img);
                            tab.preview.width = w;
                            tab.preview.height = h;
                            tab.preview.failed = false;
                            tab.preview.captured_at_ms = now_ms;
                        }
                    }
                } else if native_cef_active {
                    let target_tab_id = if self.session.tab_by_id(&session_id).is_some() {
                        Some(session_id.clone())
                    } else if is_active_tab {
                        self.session.active_tab_id.clone()
                    } else {
                        None
                    };
                    if let Some(tab) = target_tab_id
                        .as_deref()
                        .and_then(|tid| self.session.tab_by_id_mut(tid))
                    {
                        if url_valid {
                            tab.record_navigation(&url);
                        }
                        if title_valid {
                            tab.title = title.clone();
                        }
                        tab.loading = false;
                    }
                }
                if is_active_tab {
                    self.sync_active_tab_from_fields(cx);
                }
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            }
            BrowserAutomationEvent::TraceCompleted { trace, .. } => {
                self.recorder.push_log(
                    BrowserLogLevel::Info,
                    "Trace completed",
                    format!("{} actions recorded", trace.actions.len()),
                    None,
                );
            }
            BrowserAutomationEvent::ScriptDistilled { app, .. } => {
                self.recorder.push_log(
                    BrowserLogLevel::Success,
                    format!("Distilled: {} v{}", app.name, app.version),
                    format!("{} steps", app.steps.len()),
                    None,
                );
                self.store.selected_draft_app = Some(app.clone());
                self.recorder.upsert_script(app);
            }
            BrowserAutomationEvent::DomainApprovalRequested {
                approval_id,
                subagent_session_id,
                session_id,
                origin,
                host,
                is_loopback,
                display_warning,
            } => {
                let card = crate::views::stage::cards::BrowserDomainApprovalCard::new(
                    approval_id,
                    subagent_session_id,
                    session_id,
                    origin,
                    host,
                    is_loopback,
                    display_warning,
                );
                self.set_pending_domain_approval(card, cx);
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            }
            BrowserAutomationEvent::DomainApprovalResolved { approval_id, .. } => {
                self.clear_pending_domain_approval(Some(&approval_id), cx);
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            }
            BrowserAutomationEvent::ActionStatusUpdated {
                session_id,
                label,
                x,
                y,
            } => {
                self.apply_action_status_update(session_id, label, x, y, cx);
            }
            BrowserAutomationEvent::TaskSpaceUpdated {
                space_id,
                name,
                status,
                active_session_id,
                tab_session_ids,
                action_label,
            } => {
                self.apply_task_space_update(
                    space_id,
                    name,
                    status,
                    active_session_id,
                    tab_session_ids,
                    action_label,
                    cx,
                );
            }
            BrowserAutomationEvent::TabFocused {
                session_id,
                url,
                title,
            } => {
                if self.session.tab_by_id(&session_id).is_some() {
                    let _ = self.activate_tab(&session_id, cx);
                } else if let Some(live_sess) = self.session_registry.get_session(&session_id) {
                    self.sync_live_bot_session(
                        session_id,
                        live_sess.backend(),
                        live_sess,
                        url,
                        title,
                        None,
                        None,
                        true,
                        cx,
                    );
                }
            }
        }
    }

    fn register_popup_tab_in_registry(
        &mut self,
        ui_tab_id: &str,
        opener_ui_id: Option<&str>,
        backend: Arc<dyn BrowserSessionBackend>,
    ) {
        let opener_vis = opener_ui_id.and_then(|oid| self.session_registry.tab_visibility(oid));
        let opener_bot_visible = opener_vis
            .as_ref()
            .map(|v| v.bot_visible)
            .unwrap_or_else(|| {
                opener_ui_id.is_some_and(|oid| {
                    Self::is_agent_tab_session_id(oid)
                        || self.session_registry.tab_origin(oid) == bot_browser::PageOrigin::Agent
                })
            });
        let existing_vis = self.session_registry.tab_visibility(ui_tab_id);
        let effective_bot_visible = existing_vis
            .as_ref()
            .map(|v| v.bot_visible)
            .unwrap_or_else(|| {
                opener_bot_visible
                    || (opener_ui_id.is_none() && Self::is_agent_tab_session_id(ui_tab_id))
            })
            || opener_bot_visible;
        let owner_chat_id = existing_vis
            .as_ref()
            .and_then(|v| v.owner_chat_id)
            .or_else(|| opener_vis.as_ref().and_then(|v| v.owner_chat_id))
            .or_else(|| opener_ui_id.and_then(|oid| self.session_registry.tab_owner_chat_id(oid)));

        let opener_sess = opener_ui_id.and_then(|oid| self.session_registry.get_session(oid));

        if effective_bot_visible && backend.bound_sandbox().is_none() {
            let inherited_sandbox = opener_sess
                .as_ref()
                .and_then(|s| s.backend().bound_sandbox())
                .or_else(|| {
                    opener_ui_id.and_then(|oid| {
                        self.orchestrator
                            .as_ref()
                            .and_then(|o| o.session_sandbox(oid))
                    })
                })
                .or_else(|| {
                    self.orchestrator
                        .as_ref()
                        .and_then(|o| o.session_sandbox(ui_tab_id))
                });
            if let Some(sb) = inherited_sandbox {
                backend.bind_sandbox(sb);
            }
        }

        let child_sess = if let Some(existing) = self.session_registry.get_session(ui_tab_id) {
            if effective_bot_visible && existing.backend().bound_sandbox().is_none() {
                if let Some(sb) = backend.bound_sandbox() {
                    existing.backend().bind_sandbox(sb);
                }
            }
            existing
        } else {
            self.session_registry
                .register_backend(ui_tab_id.to_string(), backend)
        };

        if effective_bot_visible {
            if let Some(ref opener_s) = opener_sess {
                for allowed_orig in opener_s.session_allowed_origins() {
                    child_sess.allow_session_origin(&allowed_orig);
                }
            }
            self.session_registry
                .set_tab_visibility(ui_tab_id.to_string(), owner_chat_id, true);
            self.session_registry
                .mark_tab_origin(ui_tab_id.to_string(), bot_browser::PageOrigin::Agent);
            if let Some(oid) = opener_ui_id {
                if let Some(owner_thread) = self.session_registry.tab_owner_thread_id(oid) {
                    self.session_registry
                        .set_tab_owner_thread(ui_tab_id.to_string(), Some(&owner_thread));
                }
                self.session_registry
                    .record_tab_opener(ui_tab_id.to_string(), oid.to_string());
                if let Some((space_id, _, _)) = self.session_registry.find_tab_ledger_membership(oid)
                {
                    let _ = self.session_registry.add_tab_to_space(
                        &space_id,
                        ui_tab_id,
                        bot_browser::PageOrigin::Agent,
                    );
                }
            }
        } else {
            self.session_registry
                .set_tab_visibility(ui_tab_id.to_string(), owner_chat_id, false);
            self.session_registry
                .mark_tab_origin(ui_tab_id.to_string(), bot_browser::PageOrigin::Unknown);
        }
    }

    fn sync_from_cdp_surface(
        &mut self,
        surface: &Entity<CdpViewportSurface>,
        cx: &mut Context<Self>,
    ) {
        if self.active_engine != BrowserEngineKind::RustCdp {
            return;
        }
        let (
            surf_url,
            surf_title,
            surf_refreshing,
            surf_navigating,
            surf_err,
            surf_img,
            surf_img_size,
        ) = {
            let sr = surface.read(cx);
            (
                sr.current_url().to_string(),
                sr.page_title().to_string(),
                sr.is_refreshing(),
                sr.is_navigating(),
                sr.last_error().map(str::to_string),
                sr.rendered_image().cloned(),
                sr.frame_pixel_size(),
            )
        };

        if let Some(img) = surf_img {
            let (w, h) = surf_img_size.unwrap_or((1280, 800));
            self.update_active_tab_preview(img, w, h, cx);
        }

        if !surf_refreshing && !surf_navigating {
            if !surf_url.is_empty() {
                self.current_url = surf_url.clone();
                if self.active_input != ActiveBrowserInput::AddressBar
                    && self.pending_cdp_nav.is_none()
                {
                    self.url_input = surf_url;
                }
            }
            if !surf_title.is_empty() {
                self.page_title = surf_title;
            }
        }
        if !surf_refreshing && !surf_navigating {
            if let Some(next) = self.pending_cdp_nav.take() {
                self.cdp_nav_in_flight = true;
                self.pending_cdp_refresh = false;
                self.is_loading = true;
                self.last_error = None;
                match next {
                    PendingCdpNav::Navigate(url) => {
                        if self.active_input != ActiveBrowserInput::AddressBar {
                            self.url_input = url.clone();
                        }
                        surface.update(cx, |s, scx| s.navigate_and_refresh(url, scx));
                    }
                    PendingCdpNav::GoBack => {
                        surface.update(cx, |s, scx| s.go_back_and_refresh(scx));
                    }
                    PendingCdpNav::GoForward => {
                        surface.update(cx, |s, scx| s.go_forward_and_refresh(scx));
                    }
                    PendingCdpNav::Reload => {
                        surface.update(cx, |s, scx| s.reload_and_refresh(scx));
                    }
                }
                self.sync_active_tab_from_fields(cx);
                cx.notify();
                return;
            }
            if self.pending_cdp_refresh {
                self.pending_cdp_refresh = false;
                self.cdp_nav_in_flight = false;
                self.is_loading = true;
                self.last_error = surf_err;
                surface.update(cx, |s, scx| s.refresh_frame(scx));
                self.sync_active_tab_from_fields(cx);
                cx.notify();
                return;
            }
            self.cdp_nav_in_flight = false;
            self.is_loading = false;
            if surf_err.is_some() && self.last_error != surf_err {
                if let Some(tab) = self.session.active_tab_mut() {
                    tab.diagnostic_error_count = tab.diagnostic_error_count.saturating_add(1);
                }
            }
            self.last_error = surf_err;
        } else {
            self.is_loading = true;
            self.last_error = surf_err;
        }
        self.sync_active_tab_from_fields(cx);
        cx.notify();
    }

    /// Injects a custom CDP/Mock `BrowserSessionBackend` (used for CDP mode and headless GPUI tests)
    /// and registers it as the sole active backend for `active_session_id`.
    pub fn set_cdp_backend(
        &mut self,
        backend: Arc<dyn BrowserSessionBackend>,
        cx: &mut Context<Self>,
    ) {
        self.set_native_webview_hidden(true);
        self.active_engine = BrowserEngineKind::RustCdp;
        self.cdp_nav_in_flight = false;
        self.pending_cdp_nav = None;
        self.pending_cdp_refresh = false;
        self.attached_raw_backend = Some(Arc::clone(&backend));
        let sf = Arc::new(SingleFlightNavBackend::new(backend));
        let wrapped: Arc<dyn BrowserSessionBackend> = sf as Arc<dyn BrowserSessionBackend>;
        self.cdp_backend = Some(Arc::clone(&wrapped));
        let handle = self.tokio_handle.clone();
        let profile = Some(self.active_profile_id.clone());
        let pal = self.palette;
        let lang = self.language_id.clone();
        let surface_backend = Arc::clone(&wrapped);
        let initial_interactive = self.is_cdp_surface_visible()
            && !matches!(self.control_mode(), BrowserControlMode::AiControlling { .. });
        let surface = cx.new(|cx| {
            let mut s = CdpViewportSurface::with_options(
                surface_backend,
                profile,
                (1280, 800),
                handle,
                cx,
            );
            s.set_interactive_enabled(initial_interactive);
            s.set_palette(pal, lang, cx);
            s.refresh_frame(cx);
            s
        });
        let sub = cx.observe(&surface, |this, surf, cx| {
            this.sync_from_cdp_surface(&surf, cx);
        });
        self._cdp_surface_subscription = Some(sub);
        self._cdp_focus_subscription = None;
        self.cdp_surface = Some(surface);
        self.register_current_backend_with_registry(wrapped, cx);
        cx.notify();
    }

    /// Returns `true` when the workspace still only contains the single untouched initial
    /// default tab (`browser-tab-1` / `tab_1` at `BROWSER_NEW_TAB_URL` with no rendered preview).
    pub fn has_only_untouched_default_tab(&self) -> bool {
        self.session.tabs.len() == 1
            && (self.session.tabs[0].id == "browser-tab-1" || self.session.tabs[0].id == "tab_1")
            && self.session.tabs[0].url == BROWSER_NEW_TAB_URL
            && self.session.tabs[0].preview.image.is_none()
    }

    /// Synchronizes this `BrowserWorkspace` directly onto a live bot automation session from
    /// `BrowserSessionRegistry`, sharing the exact underlying CDP backend, tabs, live frames,
    /// and takeover controls across Chat, Side Panel, Bot Profile, and Built-in Browser.
    ///
    /// Always switches the active UI tab to `session_id` (used for explicit user clicks such as
    /// activating a tab, opening a takeover card, or jumping from a background watch task).
    #[allow(clippy::too_many_arguments)]
    pub fn attach_live_bot_session(
        &mut self,
        session_id: String,
        backend: Arc<dyn BrowserSessionBackend>,
        session: Arc<BrowserAutomationSession>,
        url: Option<String>,
        title: Option<String>,
        frame_png: Option<Vec<u8>>,
        control_mode: Option<BrowserControlMode>,
        cx: &mut Context<Self>,
    ) {
        self.sync_live_bot_session(
            session_id,
            backend,
            session,
            url,
            title,
            frame_png,
            control_mode,
            true,
            cx,
        );
    }

    /// Synchronizes a live bot automation session into `BrowserWorkspace`.
    ///
    /// When `activate_ui` is `false` and the user is currently viewing a different tab (e.g.
    /// browsing another page in fullscreen mode), this method registers/updates the bot's tab
    /// metadata, CEF tab mapping, and preview strictly in the background WITHOUT changing
    /// `active_tab_id`, `active_session_id`, `control_mode`, `cef_host` focus, `cef_surface`,
    /// `cdp_surface`, or the foreground URL/title.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_live_bot_session(
        &mut self,
        session_id: String,
        backend: Arc<dyn BrowserSessionBackend>,
        session: Arc<BrowserAutomationSession>,
        url: Option<String>,
        title: Option<String>,
        frame_png: Option<Vec<u8>>,
        control_mode: Option<BrowserControlMode>,
        activate_ui: bool,
        cx: &mut Context<Self>,
    ) {
        let trimmed_sid = session_id.trim().to_string();
        if trimmed_sid.is_empty() {
            return;
        }
        let approval_pending = self.has_pending_domain_approval_for_session(&trimmed_sid);
        let target_url = if approval_pending {
            None
        } else {
            url.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("about:blank"))
                .map(ToString::to_string)
        };
        let target_title = title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("about:blank"))
            .map(ToString::to_string);

        let already_active_tab = self
            .session
            .active_tab_id
            .as_deref()
            .is_some_and(|aid| aid == trimmed_sid);
        let effective_activate =
            activate_ui || already_active_tab || self.session.active_tab_id.is_none();

        let cef_target = backend.cef_surface_target();
        let bound_profile_id = self
            .session_registry
            .effective_tab_profile_id(&trimmed_sid, self.orchestrator.as_ref())
            .or_else(|| {
                cef_target
                    .as_ref()
                    .and_then(|(h, tid)| h.tab(*tid))
                    .and_then(|t| t.profile_id)
                    .filter(|p| Self::is_fingerprint_profile_id(p))
            })
            .unwrap_or_else(|| "default".to_string());

        // Ensure the bot's session has a tab entry. Only replace the untouched default tab
        // when we are activating in the foreground; in background mode (e.g. fullscreen user
        // browsing `tab_1`), preserve the user's current tab untouched and append the bot's tab.
        if self.session.tab_by_id(&trimmed_sid).is_none() {
            if effective_activate && self.has_only_untouched_default_tab() {
                let old_id = self.session.tabs[0].id.clone();
                if let Some(old_cef_tid) = self.tab_cef_ids.remove(&old_id) {
                    let old_host = self
                        .tab_cef_hosts
                        .remove(&old_id)
                        .unwrap_or_else(|| Arc::clone(&self.cef_host));
                    let same_target = cef_target.as_ref().is_some_and(|(h, tid)| {
                        *tid == old_cef_tid && Arc::ptr_eq(h, &old_host)
                    });
                    if !same_target {
                        old_host.set_tab_ui_attached(old_cef_tid, false);
                        old_host.close_tab(old_cef_tid);
                    }
                }
                #[cfg(target_os = "macos")]
                {
                    self.wkwebview_pending_urls.remove(&old_id);
                }
                let tab = &mut self.session.tabs[0];
                tab.id = trimmed_sid.clone();
                tab.profile_id = bound_profile_id.clone();
                if let Some(ref u) = target_url {
                    tab.url = u.clone();
                    tab.nav_history = vec![u.clone()];
                    tab.nav_index = 0;
                } else {
                    tab.url = "about:blank".to_string();
                    tab.nav_history.clear();
                    tab.nav_index = 0;
                    tab.title.clear();
                }
                if let Some(ref t) = target_title {
                    tab.title = t.clone();
                }
                self.session.active_tab_id = Some(trimmed_sid.clone());
            } else {
                let mut entry = BrowserTabEntry::new(
                    trimmed_sid.clone(),
                    target_url
                        .clone()
                        .unwrap_or_else(|| "about:blank".to_string()),
                    Some(self.dock.active_agent.agent_id.clone()),
                    None,
                    bound_profile_id.clone(),
                );
                if target_url.is_none() {
                    entry.title.clear();
                    entry.nav_history.clear();
                    entry.nav_index = 0;
                }
                if let Some(ref t) = target_title {
                    entry.title = t.clone();
                }
                self.session.tabs.push(entry);
                if effective_activate {
                    self.session.active_tab_id = Some(trimmed_sid.clone());
                }
            }
        } else if effective_activate {
            self.session.active_tab_id = Some(trimmed_sid.clone());
        }
        self.sync_tab_profile_metadata(&trimmed_sid, &bound_profile_id);

        let session_control_mode = control_mode.unwrap_or_else(|| session.control_mode());
        let is_zh = self.language_id.starts_with("zh");
        let action_hint = match &session_control_mode {
            BrowserControlMode::AiControlling { status_text, .. }
                if !status_text.trim().is_empty() =>
            {
                Some(status_text.as_str())
            }
            BrowserControlMode::WaitingForTakeover { reason } if !reason.trim().is_empty() => {
                Some(reason.as_str())
            }
            _ => None,
        };
        let fallback_space_name = target_title
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(self.dock.active_agent.name.as_str());
        self.task_spaces.sync_agent_session_tab(
            &trimmed_sid,
            fallback_space_name,
            &session_control_mode,
            action_hint,
            is_zh,
            Self::now_epoch_ms(),
        );
        self.agent_overlay
            .on_control_mode_changed(&trimmed_sid, &session_control_mode);
        if effective_activate {
            self.task_spaces.select_tab(&trimmed_sid);
            self.active_profile_id = bound_profile_id.clone();
            self.fingerprint.active_profile_id = bound_profile_id.clone();
        }

        if !effective_activate {
            // Background-only sync: keep the bot's CEF tab mapped (on either default or pooled
            // per-profile host) and UI-attached so it stays alive in `AwakeBackground`, without
            // stealing focus or disrupting the user's currently displayed tab.
            if let Some((ref tab_host, cef_tid)) = cef_target {
                self.tab_cef_ids.insert(trimmed_sid.clone(), cef_tid);
                self.tab_cef_hosts
                    .insert(trimmed_sid.clone(), Arc::clone(tab_host));
                if !tab_host.is_tab_alive(cef_tid) {
                    let _ = tab_host.respawn_tab(cef_tid, target_url.as_deref());
                }
                tab_host.set_tab_ui_attached(cef_tid, true);
                if !Self::is_headless_or_offline_env()
                    && tab_host.is_installed()
                    && !tab_host.is_connected()
                {
                    tab_host.connect_async();
                }
            }

            let effective_tab_loading = if let Some((ref tab_host, cef_tid)) = cef_target {
                tab_host.tab(cef_tid).is_some_and(|t| t.loading)
            } else {
                matches!(
                    session_control_mode,
                    BrowserControlMode::AiControlling { .. }
                )
            };

            let decoded_frame = frame_png
                .as_deref()
                .filter(|b| !b.is_empty())
                .and_then(|bytes| decode_png_to_render_image(bytes).ok());

            if let Some(tab) = self.session.tab_by_id_mut(&trimmed_sid) {
                if let Some(ref u) = target_url {
                    tab.record_navigation(u);
                }
                if let Some(ref t) = target_title {
                    tab.title = t.clone();
                }
                tab.loading = effective_tab_loading;
                tab.user_control = matches!(
                    session_control_mode,
                    BrowserControlMode::UserTakeover { .. }
                );
                if let Some((render_img, (w, h))) = decoded_frame {
                    let now_ms = Utc::now().timestamp_millis().max(0) as u64;
                    tab.preview.image = Some(render_img);
                    tab.preview.width = w;
                    tab.preview.height = h;
                    tab.preview.failed = false;
                    tab.preview.captured_at_ms = now_ms;
                }
            }

            cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            cx.notify();
            return;
        }

        let is_wk_backend = backend.backend_kind() == BrowserBackendKind::WkWebView;
        if !is_wk_backend {
            self.set_native_webview_hidden(true);
        }
        self.active_session_id = trimmed_sid.clone();
        self.control_mode = session_control_mode;

        if let Some((ref tab_host, cef_tid)) = cef_target {
            self.active_engine = BrowserEngineKind::CefEngine;
            self.tab_cef_ids.insert(trimmed_sid.clone(), cef_tid);
            self.tab_cef_hosts
                .insert(trimmed_sid.clone(), Arc::clone(tab_host));
            if !tab_host.is_tab_alive(cef_tid) {
                let _ = tab_host.respawn_tab(cef_tid, target_url.as_deref());
            }
            tab_host.set_tab_ui_attached(cef_tid, true);
            self.sync_cef_visibility(cx);
            let surface_already_on_tab = self.cef_surface.as_ref().is_some_and(|s| {
                let sr = s.read(cx);
                sr.tab_id() == cef_tid && Arc::ptr_eq(sr.host(), tab_host)
            });
            if !already_active_tab || !surface_already_on_tab {
                if let Some(ref surface) = self.cef_surface {
                    let host_clone = Arc::clone(tab_host);
                    surface.update(cx, |s, scx| s.set_host_and_tab(host_clone, cef_tid, scx));
                }
                tab_host.focus_tab(cef_tid);
            }
            if !Self::is_headless_or_offline_env()
                && tab_host.is_installed()
                && !tab_host.is_connected()
            {
                tab_host.connect_async();
            }
            self.attached_raw_backend = Some(Arc::clone(&backend));
            self.active_backend = Some(Arc::clone(&backend));
        } else if is_wk_backend && cfg!(target_os = "macos") && !Self::is_headless_or_offline_env()
        {
            self.active_engine = BrowserEngineKind::WkWebView;
            self.sync_cef_visibility(cx);
            #[cfg(target_os = "macos")]
            {
                let show_active = self.is_wkwebview_surface_visible();
                let ai_ctrl =
                    matches!(self.control_mode(), BrowserControlMode::AiControlling { .. });
                for (k, wv) in self.wkwebviews.iter_mut() {
                    if *k != trimmed_sid {
                        let tab_ai = self.session_registry.get_session(k).is_some_and(|s| {
                            matches!(s.control_mode(), BrowserControlMode::AiControlling { .. })
                        });
                        wv.set_ai_controlling(tab_ai);
                        wv.set_allow_first_responder(false);
                        wv.set_hidden(true);
                    } else {
                        wv.set_ai_controlling(ai_ctrl);
                        if !show_active {
                            wv.set_allow_first_responder(false);
                            wv.set_hidden(true);
                        }
                    }
                }
            }
            self.attached_raw_backend = Some(Arc::clone(&backend));
            self.active_backend = Some(Arc::clone(&backend));
        } else {
            self.active_engine = BrowserEngineKind::RustCdp;

            let same_backend = self
                .attached_raw_backend
                .as_ref()
                .is_some_and(|prev| Arc::ptr_eq(prev, &backend))
                || self
                    .cdp_backend
                    .as_ref()
                    .is_some_and(|prev| Arc::ptr_eq(prev, &backend));
            let need_new_surface = self.cdp_surface.is_none() || !same_backend;

            if need_new_surface {
                self.attached_raw_backend = Some(Arc::clone(&backend));
                self.cdp_nav_in_flight = false;
                self.pending_cdp_nav = None;
                self.pending_cdp_refresh = false;
                let sf = Arc::new(SingleFlightNavBackend::new(Arc::clone(&backend)));
                let wrapped: Arc<dyn BrowserSessionBackend> = sf as Arc<dyn BrowserSessionBackend>;
                self.cdp_backend = Some(Arc::clone(&wrapped));
                self.active_backend = Some(Arc::clone(&wrapped));

                let handle = self.tokio_handle.clone();
                let profile = Some(self.active_profile_id.clone());
                let pal = self.palette;
                let lang = self.language_id.clone();
                let surface_backend = Arc::clone(&wrapped);
                let initial_interactive = self.is_cdp_surface_visible()
                    && !matches!(self.control_mode(), BrowserControlMode::AiControlling { .. });
                let surface = cx.new(|cx| {
                    let mut s = CdpViewportSurface::with_options(
                        surface_backend,
                        profile,
                        (1280, 800),
                        handle,
                        cx,
                    );
                    s.set_interactive_enabled(initial_interactive);
                    s.set_palette(pal, lang, cx);
                    s
                });
                let sub = cx.observe(&surface, |this, surf, cx| {
                    this.sync_from_cdp_surface(&surf, cx);
                });
                self._cdp_surface_subscription = Some(sub);
                self._cdp_focus_subscription = None;
                self.cdp_surface = Some(surface);
            }
        }

        let should_attach_listener = self
            .automation_session
            .as_ref()
            .is_none_or(|existing| !Arc::ptr_eq(existing, &session));
        if should_attach_listener {
            self.automation_session = Some(Arc::clone(&session));
            self.start_automation_event_listener(session, cx);
        }

        if let Some(ref u) = target_url {
            self.current_url = u.clone();
            if self.active_input != ActiveBrowserInput::AddressBar {
                self.url_input = u.clone();
            }
        }
        if let Some(ref t) = target_title {
            self.page_title = t.clone();
        }

        // For live native CEF/WKWebView tabs, reflect the real document loading state rather than
        // forcing `tab.loading = AiControlling` (which desynchronized the side-panel Stop/Reload
        // toolbar icon from the click handler).
        let effective_tab_loading = if let Some((ref tab_host, cef_tid)) = cef_target {
            let live_loading = tab_host.tab(cef_tid).is_some_and(|t| t.loading);
            self.is_loading = live_loading;
            live_loading
        } else if is_wk_backend {
            #[cfg(target_os = "macos")]
            let live_loading = self
                .wkwebviews
                .get(&trimmed_sid)
                .is_some_and(|wv| wv.is_loading());
            #[cfg(not(target_os = "macos"))]
            let live_loading = false;
            self.is_loading = live_loading;
            live_loading
        } else {
            matches!(self.control_mode, BrowserControlMode::AiControlling { .. })
        };

        let decoded_frame = frame_png
            .as_deref()
            .filter(|b| !b.is_empty())
            .and_then(|bytes| decode_png_to_render_image(bytes).ok());

        if let Some((render_img, (w, h))) = decoded_frame {
            if cef_target.is_none() {
                if let Some(ref surface) = self.cdp_surface {
                    let img_for_surf = Arc::clone(&render_img);
                    let u_opt = target_url.clone();
                    let t_opt = target_title.clone();
                    surface.update(cx, |s, scx| {
                        s.apply_external_frame(img_for_surf, (w, h), u_opt, t_opt, scx);
                    });
                }
            } else if let Some(ref surface) = self.cef_surface {
                let img_for_surf = Arc::clone(&render_img);
                surface.update(cx, |s, scx| {
                    if !s.has_rendered_frame() {
                        s.set_fallback_preview(Some(img_for_surf), scx);
                    }
                });
            }
            let now_ms = Utc::now().timestamp_millis().max(0) as u64;
            if let Some(tab) = self.session.tab_by_id_mut(&trimmed_sid) {
                if let Some(ref u) = target_url {
                    tab.record_navigation(u);
                }
                if let Some(ref t) = target_title {
                    tab.title = t.clone();
                }
                tab.loading = effective_tab_loading;
                tab.user_control = matches!(self.control_mode, BrowserControlMode::UserTakeover { .. });
                tab.preview.image = Some(render_img);
                tab.preview.width = w;
                tab.preview.height = h;
                tab.preview.failed = false;
                tab.preview.captured_at_ms = now_ms;
            }
        } else if let Some(tab) = self.session.tab_by_id_mut(&trimmed_sid) {
            if let Some(ref u) = target_url {
                tab.record_navigation(u);
            }
            if let Some(ref t) = target_title {
                tab.title = t.clone();
            }
            tab.loading = effective_tab_loading;
            tab.user_control = matches!(self.control_mode, BrowserControlMode::UserTakeover { .. });
            if cef_target.is_some() {
                let cached = tab.preview.image.clone();
                if let Some(ref surface) = self.cef_surface {
                    surface.update(cx, |s, scx| {
                        if !s.has_rendered_frame() {
                            s.set_fallback_preview(cached, scx);
                        }
                    });
                }
            }
        }

        self.sync_cdp_surface_interactivity(cx);
        if cef_target.is_none() && self.is_cdp_surface_visible() {
            if let Some(ref surface) = self.cdp_surface {
                surface.update(cx, |s, scx| {
                    if !s.has_rendered_frame() && !s.is_refreshing() {
                        s.refresh_frame(scx);
                    }
                    s.ensure_auto_refresh(std::time::Duration::from_millis(900), scx);
                });
            }
        }
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
    }

    /// Ensures a live CEF tab exists for `tab_key`, updates `cef_surface` to point to it, and
    /// registers its `CefEngineBackend` in `BrowserSessionRegistry` when CEF is active.
    pub(crate) fn ensure_cef_tab_for_key(
        &mut self,
        tab_key: &str,
        initial_url: &str,
        cx: &mut Context<Self>,
    ) -> u64 {
        let (host, tid) = if let Some(&existing) = self.tab_cef_ids.get(tab_key) {
            let host = self.cef_host_for_tab(tab_key);
            if !host.is_tab_alive(existing) {
                let url_opt = (!initial_url.trim().is_empty()
                    && !initial_url.eq_ignore_ascii_case("about:blank"))
                .then_some(initial_url);
                let _ = host.respawn_tab(existing, url_opt);
            }
            (host, existing)
        } else {
            let bound_pid = self.tab_profile_id(tab_key);
            let mut opened_on_pool: Option<(Arc<CefEngineHost>, u64)> = None;
            if Self::is_fingerprint_profile_id(&bound_pid) {
                if let (Some(mgr), Some(pool)) =
                    (self.fingerprint_manager.as_ref(), self.cef_host_pool.as_ref())
                {
                    if let Ok(record) = mgr.get_profile(&bound_pid) {
                        if let Ok(pooled_host) =
                            pool.get_or_create_host(&bound_pid, &record.spec.locale_geo.locale)
                        {
                            let is_dark = self.palette.openbot_palette().scheme.is_dark();
                            pooled_host.set_color_scheme(is_dark);
                            let remote_proxy = if record.spec.proxy.is_proxied() {
                                self.proxy_bridges.get_remote_proxy_config(&bound_pid)
                            } else {
                                None
                            };
                            if let Some(ref cfg) = remote_proxy {
                                pooled_host.set_profile_proxy(&bound_pid, Some(cfg.clone()));
                            } else if record.spec.proxy.is_proxied() {
                                // Fail-closed: proxy bridge is not running yet; keep the context
                                // suspended on about:blank so zero unproxied traffic leaks.
                                pooled_host.set_profile_proxy(&bound_pid, None);
                            }
                            let accept_language =
                                (!record.spec.locale_geo.accept_language.trim().is_empty())
                                    .then(|| record.spec.locale_geo.accept_language.clone());
                            let open_url =
                                if record.spec.proxy.is_proxied() && remote_proxy.is_none() {
                                    "about:blank"
                                } else {
                                    initial_url
                                };
                            let ctx = bot_browser::engine::ContextKind::FingerprintProfile {
                                profile_id: bound_pid.clone(),
                                proxy: remote_proxy,
                                accept_language,
                            };
                            let opts = bot_browser::engine::OpenTabOptions::default()
                                .with_context(ctx)
                                .with_profile_id(&bound_pid)
                                .with_fingerprint(record.spec.clone());
                            let created = pooled_host.open_tab_with_options(open_url, opts);
                            self.tab_cef_ids.insert(tab_key.to_string(), created);
                            self.tab_cef_hosts
                                .insert(tab_key.to_string(), Arc::clone(&pooled_host));
                            self.session_registry.set_tab_profile(tab_key, &bound_pid);
                            if let Some(ref orch) = self.orchestrator {
                                let _ = orch.bind_session_profile(tab_key, &bound_pid);
                            }
                            if !Self::is_headless_or_offline_env()
                                && pooled_host.is_installed()
                                && !pooled_host.is_connected()
                            {
                                pooled_host.connect_async();
                            }
                            opened_on_pool = Some((pooled_host, created));
                        }
                    }
                }
            }
            if let Some(pair) = opened_on_pool {
                pair
            } else {
                let created = self.cef_host.open_tab(initial_url, false, false);
                self.tab_cef_ids.insert(tab_key.to_string(), created);
                self.tab_cef_hosts.remove(tab_key);
                (Arc::clone(&self.cef_host), created)
            }
        };
        host.set_tab_ui_attached(tid, true);
        let cached_preview = self
            .session
            .tab_by_id(tab_key)
            .and_then(|t| t.preview.image.clone());
        if let Some(ref surface) = self.cef_surface {
            let host_clone = Arc::clone(&host);
            surface.update(cx, |s, scx| {
                s.set_host_and_tab(host_clone, tid, scx);
                if !s.has_rendered_frame() {
                    s.set_fallback_preview(cached_preview, scx);
                }
            });
        }
        host.focus_tab(tid);
        tid
    }

    /// Syncs URL, title, loading, history flags, native BGRA8 preview image, and CEF UI events
    /// (clipboard copy, popup open, element picker) from `CefEngineSurface`.
    ///
    /// Crucial performance invariant: `CefEngineSurface` notifies up to 60 FPS for video/animation
    /// frames. We MUST NOT call `sync_active_tab_from_fields` (which emits `TabsUpdated` to
    /// `AppShell`) or `cx.notify()` on frame-only ticks — only when CEF metadata (`state_generation`)
    /// or UI events actually change, and throttle tab-switcher preview snapshots to ~0.5 Hz.
    fn sync_from_cef_surface(
        &mut self,
        surface: &Entity<CefEngineSurface>,
        cx: &mut Context<Self>,
    ) {
        if self.active_engine != BrowserEngineKind::CefEngine {
            return;
        }
        let surface_host = Arc::clone(surface.read(cx).host());
        let state_gen = surface_host.state_generation();
        let host_ptr = Arc::as_ptr(&surface_host) as usize;
        let meta_changed =
            state_gen != self.last_synced_cef_state_gen || host_ptr != self.last_synced_cef_host_ptr;
        let ui_events = surface_host.drain_ui_events();
        let needs_initial_preview = self
            .session
            .active_tab()
            .is_some_and(|t| t.preview.image.is_none());
        let preview_due = needs_initial_preview
            || meta_changed
            || self.last_preview_sync_at.elapsed() >= std::time::Duration::from_secs(2);

        if !meta_changed && ui_events.is_empty() && !preview_due {
            return;
        }

        let (tid, surf_img, surf_img_size) = {
            let sr = surface.read(cx);
            (
                sr.tab_id(),
                if preview_due {
                    sr.rendered_image().cloned()
                } else {
                    None
                },
                sr.frame_pixel_size(),
            )
        };
        if let Some(img) = surf_img {
            let (w, h) = surf_img_size.unwrap_or((1280, 800));
            self.update_active_tab_preview(img, w, h, cx);
            self.last_preview_sync_at = std::time::Instant::now();
        }
        if !meta_changed && ui_events.is_empty() {
            return;
        }
        self.last_synced_cef_state_gen = state_gen;
        self.last_synced_cef_host_ptr = host_ptr;

        let mut fields_changed = !ui_events.is_empty();
        let mut cef_finished_loading_url: Option<String> = None;
        if let Some(tab) = surface_host.tab(tid) {
            if !tab.url.is_empty() && !tab.url.eq_ignore_ascii_case("about:blank") {
                if self.current_url != tab.url {
                    self.current_url = tab.url.clone();
                    fields_changed = true;
                }
                if self.active_input != ActiveBrowserInput::AddressBar && self.url_input != tab.url
                {
                    self.url_input = tab.url.clone();
                    fields_changed = true;
                }
            }
            if !tab.title.is_empty()
                && !tab.title.eq_ignore_ascii_case("about:blank")
                && self.page_title != tab.title
            {
                self.page_title = tab.title.clone();
                fields_changed = true;
            }
            if self.can_go_back != tab.can_go_back {
                self.can_go_back = tab.can_go_back;
                fields_changed = true;
            }
            if self.can_go_forward != tab.can_go_forward {
                self.can_go_forward = tab.can_go_forward;
                fields_changed = true;
            }
            if self.is_loading != tab.loading {
                let was_loading = self.is_loading;
                self.is_loading = tab.loading;
                fields_changed = true;
                if was_loading
                    && !tab.loading
                    && (tab.url.starts_with("http://") || tab.url.starts_with("https://"))
                {
                    cef_finished_loading_url = Some(tab.url.clone());
                }
            }
            if let Some(ref err) = tab.load_error {
                if self.last_error.as_deref() != Some(err.as_str()) {
                    self.last_error = Some(err.clone());
                    fields_changed = true;
                }
            } else if !tab.loading && self.last_error.is_some() {
                self.last_error = None;
                fields_changed = true;
            }
        }
        let active_key_for_sync = self
            .session
            .active_tab_id
            .clone()
            .unwrap_or_else(|| self.active_session_id.clone());
        let active_profile_for_sync = self.tab_profile_id(&active_key_for_sync);
        let active_is_isolated_fp = Self::is_fingerprint_profile_id(&active_profile_for_sync);
        if let Some(done_url) = cef_finished_loading_url {
            if active_is_isolated_fp {
                self.maybe_inject_synced_local_storage_for_fingerprint_url(
                    &active_profile_for_sync,
                    &done_url,
                    cx,
                );
            } else {
                self.maybe_inject_synced_local_storage_for_url(&done_url, cx);
            }
            cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                kind: BrowserDataMutationKind::SessionAndHistory,
            });
        }
        let mut bg_tabs_changed = false;
        #[cfg(target_os = "macos")]
        let mut auto_switch_wk_url: Option<String> = None;
        let bg_pairs: Vec<(String, Arc<CefEngineHost>, u64)> = self
            .tab_cef_ids
            .iter()
            .filter_map(|(k, &tab_cef_id)| {
                let host = self.cef_host_for_tab(k);
                let is_active_pair = tab_cef_id == tid && Arc::ptr_eq(&host, &surface_host);
                (!is_active_pair).then(|| (k.clone(), host, tab_cef_id))
            })
            .collect();
        for (tab_key, bg_host, bg_tid) in bg_pairs {
            if let Some(ct) = bg_host.tab(bg_tid) {
                if let Some(tab) = self.session.tab_by_id_mut(&tab_key) {
                    if !ct.url.is_empty()
                        && !ct.url.eq_ignore_ascii_case("about:blank")
                        && tab.url != ct.url
                    {
                        tab.record_navigation(&ct.url);
                        bg_tabs_changed = true;
                    }
                    if !ct.title.is_empty()
                        && !ct.title.eq_ignore_ascii_case("about:blank")
                        && tab.title != ct.title
                    {
                        tab.title = ct.title;
                        bg_tabs_changed = true;
                    }
                    if tab.loading != ct.loading {
                        tab.loading = ct.loading;
                        bg_tabs_changed = true;
                    }
                }
            }
        }
        let surface_is_pooled = !Arc::ptr_eq(&surface_host, &self.cef_host);
        for ev in ui_events {
            match ev {
                CefHostUiEvent::CopiedText { text, .. } => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                CefHostUiEvent::PopupOpened {
                    opener_tab_id,
                    url,
                    background,
                    adopted_tab_id,
                } => {
                    let from_background_tab = background
                        || self
                            .active_cef_tab_target()
                            .is_some_and(|(cur_host, cur)| {
                                !Arc::ptr_eq(&cur_host, &surface_host)
                                    || (cur != opener_tab_id
                                        && adopted_tab_id.is_none_or(|a| cur != a))
                            });
                    let opener_ui_id = self
                        .tab_cef_ids
                        .iter()
                        .find_map(|(k, &v)| {
                            (v == opener_tab_id
                                && Arc::ptr_eq(&self.cef_host_for_tab(k), &surface_host))
                            .then(|| k.clone())
                        })
                        .or_else(|| {
                            self.session_registry
                                .find_session_id_by_cef_tab(&surface_host, opener_tab_id)
                        });
                    let opener_profile = opener_ui_id
                        .as_deref()
                        .map(|k| self.tab_profile_id(k))
                        .unwrap_or_else(|| self.active_profile_id.clone());
                    if let Some(popup_tid) = adopted_tab_id {
                        // Adopted CEF OSR popup already owns a live browser with `window.opener`
                        // intact on `surface_host`: bind a UI tab directly to `(surface_host, popup_tid)`.
                        let existing_key = self.tab_cef_ids.iter().find_map(|(k, &v)| {
                            (v == popup_tid
                                && Arc::ptr_eq(&self.cef_host_for_tab(k), &surface_host))
                            .then(|| k.clone())
                        });
                        if let Some(ui_key) = existing_key {
                            let popup_backend = self
                                .session_registry
                                .get_session(&ui_key)
                                .map(|s| s.backend())
                                .unwrap_or_else(|| {
                                    Arc::new(bot_browser::CefEngineBackend::new(
                                        Arc::clone(&surface_host),
                                        popup_tid,
                                    ))
                                        as Arc<dyn BrowserSessionBackend>
                                });
                            self.register_popup_tab_in_registry(
                                &ui_key,
                                opener_ui_id.as_deref(),
                                popup_backend,
                            );
                            if !from_background_tab {
                                let _ = self.activate_tab(&ui_key, cx);
                            }
                        } else {
                            let prev_active = self.session.active_tab_id.clone();
                            let owner_id = Some(self.dock.active_agent.agent_id.clone());
                            let activate = !from_background_tab;
                            let pre_registered_sid = self
                                .session_registry
                                .find_session_id_by_cef_tab(&surface_host, popup_tid);
                            let ui_tab_id_opt = if let Some(sid) = pre_registered_sid {
                                if self.session.tab_by_id(&sid).is_none() {
                                    let entry = BrowserTabEntry::new(
                                        sid.clone(),
                                        url.clone(),
                                        owner_id,
                                        None,
                                        opener_profile.clone(),
                                    );
                                    let insert_idx = opener_ui_id
                                        .as_deref()
                                        .and_then(|oid| {
                                            self.session.tabs.iter().position(|t| t.id == oid)
                                        })
                                        .map(|idx| idx + 1)
                                        .unwrap_or(self.session.tabs.len());
                                    self.session.tabs.insert(insert_idx, entry);
                                }
                                if activate {
                                    self.session.active_tab_id = Some(sid.clone());
                                }
                                Some(sid)
                            } else {
                                self.session
                                    .open_tab(
                                        &url,
                                        owner_id,
                                        None,
                                        &opener_profile,
                                        TabPlacement {
                                            after_id: opener_ui_id.clone(),
                                            index: None,
                                        },
                                        activate,
                                    )
                                    .ok()
                            };
                            if let Some(ui_tab_id) = ui_tab_id_opt {
                                self.tab_cef_ids.insert(ui_tab_id.clone(), popup_tid);
                                if surface_is_pooled {
                                    self.tab_cef_hosts
                                        .insert(ui_tab_id.clone(), Arc::clone(&surface_host));
                                }
                                if Self::is_fingerprint_profile_id(&opener_profile) {
                                    self.session_registry
                                        .set_tab_profile(&ui_tab_id, &opener_profile);
                                    if let Some(ref orch) = self.orchestrator {
                                        let _ =
                                            orch.bind_session_profile(&ui_tab_id, &opener_profile);
                                    }
                                }
                                self.sync_tab_profile_metadata(&ui_tab_id, &opener_profile);
                                surface_host.set_tab_ui_attached(popup_tid, true);
                                let popup_backend = self
                                    .session_registry
                                    .get_session(&ui_tab_id)
                                    .map(|s| s.backend())
                                    .unwrap_or_else(|| {
                                        Arc::new(bot_browser::CefEngineBackend::new(
                                            Arc::clone(&surface_host),
                                            popup_tid,
                                        ))
                                            as Arc<dyn BrowserSessionBackend>
                                    });
                                self.register_popup_tab_in_registry(
                                    &ui_tab_id,
                                    opener_ui_id.as_deref(),
                                    popup_backend,
                                );
                                if activate {
                                    self.event_listener_generation =
                                        self.event_listener_generation.wrapping_add(1);
                                    self.automation_session = None;
                                    self.control_mode = BrowserControlMode::Idle;
                                    self.active_session_id = ui_tab_id.clone();
                                    self.active_profile_id = opener_profile.clone();
                                    self.fingerprint.active_profile_id = opener_profile;
                                    self.url_input = url.clone();
                                    self.current_url = url.clone();
                                    self.page_title = self
                                        .session
                                        .tab_by_id(&ui_tab_id)
                                        .map(|t| t.title.clone())
                                        .unwrap_or_default();
                                    self.can_go_back = false;
                                    self.can_go_forward = false;
                                    self.is_loading = !url.eq_ignore_ascii_case("about:blank");
                                    self.last_error = None;
                                    self.sync_cef_visibility(cx);
                                    self.sync_cdp_surface_interactivity(cx);
                                    surface_host.focus_tab(popup_tid);
                                    if let Some(ref surface) = self.cef_surface {
                                        let host_clone = Arc::clone(&surface_host);
                                        surface.update(cx, |s, scx| {
                                            s.set_host_and_tab(host_clone, popup_tid, scx);
                                            s.sync_latest_frame(scx);
                                        });
                                    }
                                    fields_changed = true;
                                } else {
                                    self.session.active_tab_id = prev_active;
                                    bg_tabs_changed = true;
                                }
                            }
                        }
                    } else if from_background_tab {
                        let prev_active = self.session.active_tab_id.clone();
                        let owner_id = Some(self.dock.active_agent.agent_id.clone());
                        if let Ok(bg_tab_id) = self.session.open_tab(
                            &url,
                            owner_id,
                            None,
                            &opener_profile,
                            TabPlacement::default(),
                            false,
                        ) {
                            self.session.active_tab_id = prev_active;
                            let resolved_url = self
                                .session
                                .tab_by_id(&bg_tab_id)
                                .map(|t| t.url.clone())
                                .unwrap_or_else(|| url.clone());
                            let opener_agent_driven = surface_host
                                .tab(opener_tab_id)
                                .is_some_and(|t| t.prompts.agent_driven);
                            let bg_cef_tid = if Self::is_fingerprint_profile_id(&opener_profile) {
                                if let Some(rec) = self
                                    .fingerprint_manager
                                    .as_ref()
                                    .and_then(|m| m.get_profile(&opener_profile).ok())
                                {
                                    let remote_proxy = if rec.spec.proxy.is_proxied() {
                                        self.proxy_bridges.get_remote_proxy_config(&opener_profile)
                                    } else {
                                        None
                                    };
                                    let accept_language =
                                        (!rec.spec.locale_geo.accept_language.trim().is_empty())
                                            .then(|| rec.spec.locale_geo.accept_language.clone());
                                    let ctx = bot_browser::engine::ContextKind::FingerprintProfile {
                                        profile_id: opener_profile.clone(),
                                        proxy: remote_proxy,
                                        accept_language,
                                    };
                                    let opts = bot_browser::engine::OpenTabOptions::default()
                                        .with_agent_driven(opener_agent_driven)
                                        .with_background(true)
                                        .with_context(ctx)
                                        .with_profile_id(&opener_profile)
                                        .with_fingerprint(rec.spec);
                                    surface_host.open_tab_with_options(&resolved_url, opts)
                                } else {
                                    surface_host.open_tab_with_options(
                                        &resolved_url,
                                        bot_browser::engine::OpenTabOptions::default()
                                            .with_agent_driven(opener_agent_driven)
                                            .with_background(true),
                                    )
                                }
                            } else {
                                surface_host.open_tab_with_options(
                                    &resolved_url,
                                    bot_browser::engine::OpenTabOptions::default()
                                        .with_agent_driven(opener_agent_driven)
                                        .with_background(true),
                                )
                            };
                            surface_host.set_tab_ui_attached(bg_cef_tid, true);
                            self.tab_cef_ids.insert(bg_tab_id.clone(), bg_cef_tid);
                            if surface_is_pooled {
                                self.tab_cef_hosts
                                    .insert(bg_tab_id.clone(), Arc::clone(&surface_host));
                            }
                            if Self::is_fingerprint_profile_id(&opener_profile) {
                                self.session_registry
                                    .set_tab_profile(&bg_tab_id, &opener_profile);
                                if let Some(ref orch) = self.orchestrator {
                                    let _ = orch.bind_session_profile(&bg_tab_id, &opener_profile);
                                }
                            }
                            self.sync_tab_profile_metadata(&bg_tab_id, &opener_profile);
                            let bg_backend: Arc<dyn BrowserSessionBackend> =
                                Arc::new(bot_browser::CefEngineBackend::new(
                                    Arc::clone(&surface_host),
                                    bg_cef_tid,
                                ));
                            self.register_popup_tab_in_registry(
                                &bg_tab_id,
                                opener_ui_id.as_deref(),
                                bg_backend,
                            );
                            bg_tabs_changed = true;
                        }
                    } else if let Ok(new_tab_id) =
                        self.open_new_tab(Some(&url), opener_ui_id.clone(), false, None, cx)
                    {
                        if let Some(&new_cef_tid) = self.tab_cef_ids.get(&new_tab_id) {
                            let new_backend: Arc<dyn BrowserSessionBackend> =
                                Arc::new(bot_browser::CefEngineBackend::new(
                                    self.cef_host_for_tab(&new_tab_id),
                                    new_cef_tid,
                                ));
                            self.register_popup_tab_in_registry(
                                &new_tab_id,
                                opener_ui_id.as_deref(),
                                new_backend,
                            );
                        }
                    }
                }
                CefHostUiEvent::TabClosedByPage {
                    tab_id: closed_cef_tid,
                    opener_tab_id,
                } => {
                    let closed_ui_key = self.tab_cef_ids.iter().find_map(|(k, &v)| {
                        (v == closed_cef_tid
                            && Arc::ptr_eq(&self.cef_host_for_tab(k), &surface_host))
                        .then(|| k.clone())
                    });
                    if let Some(ui_key) = closed_ui_key {
                        let was_active =
                            self.session.active_tab_id.as_deref() == Some(ui_key.as_str());
                        let closed_profile = self.tab_profile_id(&ui_key);
                        self.tab_cef_ids.remove(&ui_key);
                        self.tab_cef_hosts.remove(&ui_key);
                        self.session_registry.unregister_backend(&ui_key);
                        if Self::is_fingerprint_profile_id(&closed_profile) {
                            if let Some(ref pool) = self.cef_host_pool {
                                pool.schedule_idle_shutdown_if_empty(&closed_profile);
                            }
                        }
                        let mut closing_previews = Vec::new();
                        if let Some(tab) = self.session.tab_by_id_mut(&ui_key) {
                            if let Some(img) = tab.preview.image.take() {
                                closing_previews.push(img);
                            }
                        }
                        crate::ui::drop_exclusive_images_app(cx, closing_previews);
                        let _ = self.session.close_tabs(&[ui_key]);
                        if was_active {
                            let opener_ui_key = opener_tab_id.and_then(|oid| {
                                self.tab_cef_ids.iter().find_map(|(k, &v)| {
                                    (v == oid
                                        && Arc::ptr_eq(&self.cef_host_for_tab(k), &surface_host))
                                    .then(|| k.clone())
                                })
                            });
                            if let Some(target_key) =
                                opener_ui_key.or_else(|| self.session.active_tab_id.clone())
                            {
                                let _ = self.activate_tab(&target_key, cx);
                            }
                        }
                        cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                            kind: BrowserDataMutationKind::SessionAndHistory,
                        });
                        fields_changed = true;
                    }
                }
                CefHostUiEvent::PasskeyRefused { .. } => {
                    fields_changed = true;
                }
                CefHostUiEvent::PasskeyRequested {
                    tab_id: pk_tab_id,
                    request_id,
                    origin,
                    kind,
                    options_json,
                } => {
                    let host_reply = Arc::clone(&surface_host);
                    #[cfg(target_os = "macos")]
                    {
                        crate::platform::mac::webauthn_mac::perform_macos_webauthn_async(
                            &origin,
                            &kind,
                            &options_json,
                            move |reply| {
                                host_reply.answer_passkey(
                                    pk_tab_id,
                                    request_id,
                                    reply.ok,
                                    reply.credential_json,
                                    reply.error_name,
                                    reply.error_message,
                                );
                            },
                        );
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        let _ = (origin, kind, options_json);
                        host_reply.answer_passkey(
                            pk_tab_id,
                            request_id,
                            false,
                            None,
                            Some("NotSupportedError".to_string()),
                            Some("Host Passkey bridge is only available on macOS.".to_string()),
                        );
                    }
                }
                CefHostUiEvent::FileDialogRequested {
                    tab_id: fd_tab_id,
                    id: fd_id,
                    mode,
                    title,
                    default_file_path,
                    accept_filters,
                    accept_extensions,
                    accept_descriptions: _,
                } => {
                    let host_reply = Arc::clone(&surface_host);
                    if Self::is_headless_or_offline_env() {
                        host_reply.answer_file_dialog(fd_tab_id, fd_id, None);
                    } else {
                        #[cfg(target_os = "macos")]
                        {
                            let req =
                                crate::platform::mac::file_dialog_mac::build_cef_file_dialog_request(
                                    mode,
                                    &title,
                                    &default_file_path,
                                    &accept_filters,
                                    &accept_extensions,
                                );
                            crate::platform::mac::file_dialog_mac::present_macos_file_dialog_async(
                                req,
                                move |paths| {
                                    host_reply.answer_file_dialog(fd_tab_id, fd_id, paths);
                                },
                            );
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            let _ = (&accept_filters, &accept_extensions);
                            struct FileDialogReplyGuard {
                                host: Arc<CefEngineHost>,
                                tab_id: u64,
                                id: u64,
                                answered: bool,
                            }
                            impl FileDialogReplyGuard {
                                fn reply(mut self, paths: Option<Vec<String>>) {
                                    self.answered = true;
                                    self.host.answer_file_dialog(self.tab_id, self.id, paths);
                                }
                            }
                            impl Drop for FileDialogReplyGuard {
                                fn drop(&mut self) {
                                    if !self.answered {
                                        self.host.answer_file_dialog(self.tab_id, self.id, None);
                                    }
                                }
                            }
                            let guard = FileDialogReplyGuard {
                                host: host_reply,
                                tab_id: fd_tab_id,
                                id: fd_id,
                                answered: false,
                            };
                            if mode == bot_browser::engine::FileDialogKind::Save {
                                let (dir_str, suggested) =
                                    crate::platform::mac::file_dialog_mac::split_default_file_path(
                                        mode,
                                        &default_file_path,
                                    );
                                let dir_path = if !dir_str.is_empty() {
                                    std::path::PathBuf::from(&dir_str)
                                } else {
                                    std::env::var_os("HOME")
                                        .or_else(|| std::env::var_os("USERPROFILE"))
                                        .map(std::path::PathBuf::from)
                                        .map(|home| {
                                            let dl = home.join("Downloads");
                                            if dl.is_dir() { dl } else { home }
                                        })
                                        .unwrap_or_else(|| std::path::PathBuf::from("."))
                                };
                                let suggested_opt =
                                    (!suggested.is_empty()).then_some(suggested.as_str());
                                let rx = cx.prompt_for_new_path(&dir_path, suggested_opt);
                                cx.spawn(async move |_, _| {
                                    let chosen = match rx.await {
                                        Ok(Ok(Some(path))) => {
                                            Some(vec![path.to_string_lossy().into_owned()])
                                        }
                                        _ => None,
                                    };
                                    guard.reply(chosen);
                                })
                                .detach();
                            } else {
                                let prompt_label =
                                    (!title.trim().is_empty()).then(|| gpui::SharedString::from(title));
                                let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                                    files: mode != bot_browser::engine::FileDialogKind::OpenFolder,
                                    directories: mode == bot_browser::engine::FileDialogKind::OpenFolder,
                                    multiple: mode == bot_browser::engine::FileDialogKind::OpenMultiple,
                                    prompt: prompt_label,
                                });
                                cx.spawn(async move |_, _| {
                                    let chosen = match rx.await {
                                        Ok(Ok(Some(paths))) if !paths.is_empty() => Some(
                                            paths
                                                .into_iter()
                                                .map(|p| p.to_string_lossy().into_owned())
                                                .collect(),
                                        ),
                                        _ => None,
                                    };
                                    guard.reply(chosen);
                                })
                                .detach();
                            }
                        }
                    }
                }
                CefHostUiEvent::PickedElement { element, .. } => {
                    let is_zh = self.language_id.starts_with("zh");
                    let (page_url, page_title) = self
                        .cef_host
                        .tab(element.tab_id)
                        .map(|t| (t.url, t.title))
                        .unwrap_or_else(|| (self.current_url.clone(), self.page_title.clone()));
                    let status = crate::views::browser::format_picked_element_status_banner(
                        &element, is_zh,
                    );
                    self.dock.add_picked_element(
                        crate::views::browser::DockPickedElement {
                            element,
                            page_url,
                            page_title,
                        },
                    );
                    self.assign_active_input(ActiveBrowserInput::BrowserDockInput);
                    self.status_banner = Some(status);
                    fields_changed = true;
                }
                CefHostUiEvent::DownloadUpdated { tab_id: _, file } => {
                    if file.state == bot_browser::engine::DownloadState::Completed
                        && file.auto_open
                        && !file.path.trim().is_empty()
                        && self.auto_opened_download_ids.insert(file.id.clone())
                    {
                        crate::views::app_shell::shell_stage_actions::open_path_with_os(
                            std::path::Path::new(&file.path),
                            false,
                        );
                    }
                    cx.emit(BrowserWorkspaceEvent::DownloadUpdated(file));
                    fields_changed = true;
                }
                CefHostUiEvent::UnsupportedVideoDetected { tab_id, info } => {
                    fields_changed = true;
                    #[cfg(target_os = "macos")]
                    if !Self::is_headless_or_offline_env() && !info.has_dirty_editable {
                        let matched_ui_key = self.tab_cef_ids.iter().find_map(|(k, &v)| {
                            (v == tab_id
                                && Arc::ptr_eq(&self.cef_host_for_tab(k), &surface_host))
                            .then(|| k.clone())
                        });
                        let active_ui_key = self
                            .session
                            .active_tab_id
                            .clone()
                            .unwrap_or_else(|| self.active_session_id.clone());
                        if let Some(ui_key) = matched_ui_key {
                            let is_active_tab = ui_key == active_ui_key;
                            let is_fp = self.is_tab_isolated_fingerprint(&ui_key);
                            let already_tried =
                                self.tab_auto_wkwebview_attempted.contains(&ui_key);
                            let has_active_agent_turn = matches!(
                                self.control_mode,
                                BrowserControlMode::AiControlling { .. }
                            ) || self
                                .session_registry
                                .get_session(&ui_key)
                                .is_some_and(|s| {
                                    matches!(
                                        s.control_mode(),
                                        BrowserControlMode::AiControlling { .. }
                                    )
                                });
                            let candidate_url = if !info.page_url.trim().is_empty() {
                                info.page_url.trim().to_string()
                            } else {
                                surface_host
                                    .tab(tab_id)
                                    .map(|t| t.url)
                                    .filter(|u| !u.trim().is_empty())
                                    .unwrap_or_else(|| self.current_url.clone())
                            };
                            if is_active_tab
                                && !is_fp
                                && !already_tried
                                && !has_active_agent_turn
                                && candidate_url.starts_with("https://")
                            {
                                self.tab_auto_wkwebview_attempted.insert(ui_key);
                                auto_switch_wk_url = Some(candidate_url);
                            }
                        }
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        let _ = (tab_id, info);
                    }
                }
                CefHostUiEvent::CopiedImage { png_bytes, .. } => {
                    if !png_bytes.is_empty() {
                        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png_bytes);
                        cx.write_to_clipboard(ClipboardItem::new_image(&image));
                    }
                }
                CefHostUiEvent::DownloadSaveRequested { .. } => {}
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(wk_url) = auto_switch_wk_url {
            self.status_banner = Some(
                tr_str(
                    &self.language_id,
                    "检测到 H.264/MP4 视频，已自动切换至原生 WebKit 引擎硬件播放。",
                    "Detected H.264/MP4 video; switched this tab to Native WebKit for hardware playback.",
                )
                .to_string(),
            );
            self.switch_to_native_wkwebview_with_cookies(Some(wk_url.clone()), cx);
            cx.emit(BrowserWorkspaceEvent::SwitchToNativeWkWebView { url: wk_url });
            return;
        }
        if fields_changed {
            self.sync_active_tab_from_fields(cx);
            cx.notify();
        } else if bg_tabs_changed {
            cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            cx.notify();
        }
    }

    #[allow(dead_code)]
    pub(crate) fn wire_cookie_to_browser_cookie(
        wc: &bot_browser::engine::WireCookie,
    ) -> bot_browser::BrowserCookie {
        let same_site = match wc.same_site {
            bot_browser::engine::CookieSameSite::Strict => {
                Some(bot_browser::SameSitePolicy::Strict)
            }
            bot_browser::engine::CookieSameSite::Lax => Some(bot_browser::SameSitePolicy::Lax),
            bot_browser::engine::CookieSameSite::NoRestriction => {
                Some(bot_browser::SameSitePolicy::None)
            }
            bot_browser::engine::CookieSameSite::Unspecified => None,
        };
        let host_only = !wc.host.starts_with('.');
        bot_browser::BrowserCookie {
            name: wc.name.clone(),
            value: wc.value.clone(),
            domain: wc.host.clone(),
            path: if wc.path.is_empty() {
                "/".to_string()
            } else {
                wc.path.clone()
            },
            secure: wc.secure,
            http_only: wc.http_only,
            same_site,
            expires: wc
                .expires
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| v.round() as i64),
            host_only,
            session: wc.expires.is_none(),
        }
    }

    /// Dismisses the active macOS `WKWebView` download status banner for `(id, state)`.
    pub fn dismiss_wkwebview_download_banner(
        &mut self,
        id: String,
        state: bot_browser::engine::DownloadState,
        cx: &mut Context<Self>,
    ) {
        self.dismissed_wk_download_banner = Some((id, state));
        cx.notify();
    }

    /// Retries a browser download on the currently active tab (supports default CEF, pooled
    /// fingerprint CEF, and macOS native `WKWebView` tabs).
    pub fn retry_browser_download(
        &mut self,
        url: &str,
        filename: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        let trimmed = url.trim();
        if !browser_policy::download_url_allowed(trimmed) {
            return false;
        }
        if self.active_engine == BrowserEngineKind::CefEngine {
            let active_key = self
                .session
                .active_tab_id
                .clone()
                .unwrap_or_else(|| self.active_session_id.clone());
            if let Some(&cef_tab_id) = self.tab_cef_ids.get(&active_key) {
                let host = self.cef_host_for_tab(&active_key);
                host.start_video_download(
                    cef_tab_id,
                    trimmed.to_string(),
                    filename.map(ToString::to_string),
                    false,
                );
                return true;
            }
            if let Some(cef_tab_id) = self.active_cef_tab_id() {
                self.active_cef_host().start_video_download(
                    cef_tab_id,
                    trimmed.to_string(),
                    filename.map(ToString::to_string),
                    false,
                );
                return true;
            }
            return false;
        }
        #[cfg(target_os = "macos")]
        if self.active_engine == BrowserEngineKind::WkWebView {
            let active_key = self.active_wkwebview_tab_key();
            if let Some(wv) = self.wkwebviews.get(&active_key) {
                self.dismissed_wk_download_banner = None;
                let backend = wv.backend();
                let url_owned = trimmed.to_string();
                let fname_owned = filename.map(ToString::to_string);
                let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
                cx.spawn(async move |_, _| {
                    let _ = run_on_tokio(&handle, async move {
                        let _ = backend
                            .trigger_browser_download(&url_owned, fname_owned.as_deref())
                            .await;
                    })
                    .await;
                })
                .detach();
                return true;
            }
        }
        let _ = cx;
        false
    }

    /// Exports active CEF cookies and switches the active non-fingerprint tab to macOS native
    /// `WKWebView` (with full hardware H.264/AAC/MP4 playback) while preserving cookies and
    /// per-tab engine isolation so switching tabs never snaps back to CEF.
    pub fn switch_to_native_wkwebview_with_cookies(
        &mut self,
        url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let active_key = self
            .session
            .active_tab_id
            .clone()
            .unwrap_or_else(|| self.active_session_id.clone());
        if self.is_tab_isolated_fingerprint(&active_key) {
            self.status_banner = Some(
                tr_str(
                    &self.language_id,
                    "当前标签页运行在隔离指纹环境中，无法切换至原生 WebKit；请使用“下载并播放”或在系统浏览器打开。",
                    "Isolated fingerprint tabs must stay on Fabushi Chromium; use Download & Play or open externally.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let target_url = url
            .filter(|u| !u.trim().is_empty())
            .or_else(|| (!self.current_url.trim().is_empty()).then(|| self.current_url.clone()));
        #[cfg(target_os = "macos")]
        {
            self.tab_wkwebview_override.insert(active_key.clone());
            let cef_host = self.cef_host_for_tab(&active_key);
            let old_cef_tid = self.tab_cef_ids.remove(&active_key);
            let old_cef_host = self.tab_cef_hosts.remove(&active_key);
            let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
            let tab_key_owned = active_key;
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let cookies = if cef_host.is_connected() {
                    let h = Arc::clone(&cef_host);
                    run_on_tokio(&handle, async move {
                        h.list_profile_cookies_async().await.unwrap_or_default()
                    })
                    .await
                    .unwrap_or_default()
                } else {
                    Vec::new()
                };
                if let Some(tid) = old_cef_tid {
                    let close_host = old_cef_host.unwrap_or(cef_host);
                    close_host.set_tab_ui_attached(tid, false);
                    close_host.close_tab(tid);
                }
                let converted: Vec<bot_browser::BrowserCookie> =
                    bot_browser::browser_sync::deduplicate_shadowing_cookies(
                        cookies
                            .iter()
                            .map(Self::wire_cookie_to_browser_cookie)
                            .filter(|c| {
                                !bot_browser::browser_sync::is_ephemeral_login_handshake_cookie(c)
                            })
                            .map(|mut c| {
                                bot_browser::browser_sync::normalize_cookie_scope(&mut c);
                                c
                            })
                            .collect(),
                    );
                let _ = weak.update(app, |this, cx| {
                    if this.is_tab_isolated_fingerprint(&tab_key_owned) {
                        this.tab_wkwebview_override.remove(&tab_key_owned);
                        return;
                    }
                    if let Some(ref u) = target_url {
                        this.current_url = u.clone();
                        this.url_input = u.clone();
                        if let Some(tab) = this.session.tab_by_id_mut(&tab_key_owned) {
                            tab.url = u.clone();
                        }
                    }
                    if this.wkwebviews.contains_key(&tab_key_owned) {
                        this.set_engine_kind(BrowserEngineKind::WkWebView, cx);
                        if let Some(wv) = this.wkwebviews.get(&tab_key_owned) {
                            let backend = wv.backend();
                            let url_after = target_url.clone();
                            let tab_key_after = tab_key_owned.clone();
                            let handle_imp =
                                resolve_browser_tokio_handle(this.tokio_handle.as_ref());
                            cx.spawn(async move |weak2: WeakEntity<Self>, app2: &mut AsyncApp| {
                                if !converted.is_empty() {
                                    let _ = run_on_tokio(&handle_imp, async move {
                                        let _ = backend.import_cookies(&converted).await;
                                    })
                                    .await;
                                }
                                let _ = weak2.update(app2, |this2, cx2| {
                                    if let (Some(wv2), Some(u)) = (
                                        this2.wkwebviews.get_mut(&tab_key_after),
                                        url_after.as_deref(),
                                    ) {
                                        wv2.load_url(u);
                                    }
                                    cx2.notify();
                                });
                            })
                            .detach();
                        }
                    } else {
                        this.pending_wkwebview_cookies = Some((converted, target_url.clone()));
                        this.wkwebview_pending_urls.remove(&tab_key_owned);
                        this.set_engine_kind(BrowserEngineKind::WkWebView, cx);
                    }
                });
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Some(u) = target_url {
                let _ =
                    crate::views::app_shell::provider_reauth::open_external_url_in_system_browser(
                        &u,
                    );
            }
            cx.notify();
        }
    }

    /// Ensures a real Rust CDP backend is initialized and registered in `BrowserSessionRegistry`
    /// so user-initiated Side Panel / Bot Profile browsing is immediately shared with bots.
    pub fn ensure_cdp_backend_ready(&mut self, cx: &mut Context<Self>) {
        if self.cdp_backend.is_none() && self.orchestrator.is_some() {
            self.active_engine = BrowserEngineKind::RustCdp;
            self.ensure_cdp_backend_async(cx);
        }
    }

    pub fn set_engine_kind(&mut self, engine: BrowserEngineKind, cx: &mut Context<Self>) {
        if engine == BrowserEngineKind::WkWebView
            && (cfg!(not(target_os = "macos")) || Self::is_headless_or_offline_env())
        {
            self.active_engine = BrowserEngineKind::CefEngine;
            self.status_banner = Some(
                tr_str(
                    &self.language_id,
                    "当前环境不支持原生 WKWebView，已保持 Fabushi Chromium 引擎模式。",
                    "Native WebKit unavailable in headless/non-macOS env; staying on Fabushi Chromium Engine.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let active_key_for_guard = self
            .session
            .active_tab_id
            .clone()
            .unwrap_or_else(|| self.active_session_id.clone());
        if engine == BrowserEngineKind::WkWebView
            && self.is_tab_isolated_fingerprint(&active_key_for_guard)
        {
            self.active_engine = BrowserEngineKind::CefEngine;
            self.status_banner = Some(
                tr_str(
                    &self.language_id,
                    "当前标签页运行在隔离指纹环境中，需使用 Fabushi Chromium 引擎（已保持隔离模式）。",
                    "This tab uses an isolated fingerprint profile and requires the Fabushi Chromium engine.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if self.active_engine == engine {
            return;
        }
        self.active_engine = engine;
        self.preferred_engine = match engine {
            BrowserEngineKind::CefEngine => "cef".to_string(),
            BrowserEngineKind::WkWebView => "wkwebview".to_string(),
            BrowserEngineKind::RustCdp => "cdp".to_string(),
        };
        self.sync_cef_visibility(cx);
        match engine {
            BrowserEngineKind::CefEngine => {
                self.set_native_webview_hidden(true);
                let tab_key = self
                    .session
                    .active_tab_id
                    .clone()
                    .unwrap_or_else(|| self.active_session_id.clone());
                self.tab_wkwebview_override.remove(&tab_key);
                let cur_url = if !self.current_url.is_empty() {
                    self.current_url.clone()
                } else {
                    self.url_input.clone()
                };
                let tid = self.ensure_cef_tab_for_key(&tab_key, &cur_url, cx);
                let tab_host = self.cef_host_for_tab(&tab_key);
                if !Self::is_headless_or_offline_env() && tab_host.is_installed() {
                    tab_host.connect_async();
                }
                let backend: Arc<dyn BrowserSessionBackend> =
                    Arc::new(bot_browser::engine::CefEngineBackend::new(tab_host, tid));
                self.register_current_backend_with_registry(backend, cx);
            }
            BrowserEngineKind::RustCdp => {
                self.set_native_webview_hidden(true);
                if let Some(ref backend) = self.cdp_backend {
                    let b = Arc::clone(backend);
                    self.register_current_backend_with_registry(b, cx);
                } else {
                    self.ensure_cdp_backend_async(cx);
                }
            }
            BrowserEngineKind::WkWebView => {
                #[cfg(target_os = "macos")]
                {
                    let show_active = self.is_wkwebview_surface_visible();
                    let active_key = self.active_wkwebview_tab_key();
                    let cur_url = if !self.current_url.is_empty() {
                        self.current_url.clone()
                    } else {
                        self.url_input.clone()
                    };
                    for (k, wv) in self.wkwebviews.iter_mut() {
                        if *k != active_key && !self.floating_visible_tab_ids.contains(k) {
                            wv.set_allow_first_responder(false);
                            wv.set_hidden(true);
                        }
                    }
                    let existing_backend: Option<Arc<dyn BrowserSessionBackend>> =
                        if let Some(wv) = self.wkwebviews.get_mut(&active_key) {
                            wv.set_hidden(!show_active);
                            if !cur_url.is_empty() {
                                wv.load_url_if_changed(&cur_url);
                            }
                            Some(wv.backend() as Arc<dyn BrowserSessionBackend>)
                        } else {
                            if !cur_url.is_empty() && self.pending_wkwebview_cookies.is_none() {
                                self.wkwebview_pending_urls
                                    .insert(active_key.clone(), cur_url);
                            }
                            None
                        };
                    if let Some(backend) = existing_backend {
                        self.register_current_backend_with_registry(backend, cx);
                    }
                }
            }
        }
        cx.notify();
    }

    fn ensure_cdp_backend_async(&mut self, cx: &mut Context<Self>) {
        if let Some(ref backend) = self.cdp_backend {
            let b = Arc::clone(backend);
            self.register_current_backend_with_registry(b, cx);
            return;
        }
        let Some(orch) = self.orchestrator.clone() else {
            let msg = tr_str(
                &self.language_id,
                "BotBrowserOrchestrator 尚未初始化，无法创建 Rust CDP 会话。",
                "BotBrowserOrchestrator is not attached yet; cannot initialize Rust CDP session.",
            )
            .to_string();
            self.status_banner = Some(msg.clone());
            self.last_error = Some(msg);
            cx.notify();
            return;
        };
        let sid = self.active_session_id.clone();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                orch.ensure_session_backend(&sid, None)
                    .await
                    .map(|b| b as Arc<dyn BrowserSessionBackend>)
                    .map_err(|e| e.to_string())
            })
            .await;
            let _ = weak.update(app, |this, cx| match res {
                Ok(Ok(backend)) => {
                    this.set_cdp_backend(backend, cx);
                }
                Ok(Err(err)) | Err(err) => {
                    this.last_error = Some(err);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn navigate(&mut self, raw_url: &str, cx: &mut Context<Self>) {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return;
        }
        let target = if trimmed.eq_ignore_ascii_case("about:blank")
            || trimmed.eq_ignore_ascii_case(BROWSER_NEW_TAB_URL)
        {
            browser_address_url(trimmed)
        } else {
            bot_browser::engine::resolve_address_with_search_engine(
                trimmed,
                self.cef_host.search_engine(),
            )
        };
        self.address_suggestions_open = false;
        self.address_suggestion_active_idx = None;
        self.url_input = target.clone();
        self.last_error = None;
        self.is_loading = true;
        self.nav_request_generation = self.nav_request_generation.wrapping_add(1);
        let nav_gen = self.nav_request_generation;

        if self.session.tabs.is_empty() {
            let owner_id = Some(self.dock.active_agent.agent_id.clone());
            let _ = self.session.open_tab(
                &target,
                owner_id,
                None,
                &self.active_profile_id,
                TabPlacement::default(),
                true,
            );
        } else if let Some(tab) = self.session.active_tab_mut() {
            tab.record_navigation(&target);
            tab.loading = true;
            self.can_go_back = tab.can_go_back;
            self.can_go_forward = tab.can_go_forward;
        }
        self.session.record_visit(&target, "");

        if self.active_engine == BrowserEngineKind::CefEngine {
            let tab_key = self
                .session
                .active_tab_id
                .clone()
                .unwrap_or_else(|| self.active_session_id.clone());
            let tid = self.ensure_cef_tab_for_key(&tab_key, &target, cx);
            let tab_host = self.cef_host_for_tab(&tab_key);
            match tab_host.navigate(tid, &target, true) {
                Ok(resolved) => {
                    self.current_url = resolved.clone();
                    if self.active_input != ActiveBrowserInput::AddressBar {
                        self.url_input = resolved;
                    }
                    if !Self::is_headless_or_offline_env()
                        && tab_host.is_installed()
                        && !tab_host.is_connected()
                    {
                        tab_host.connect_async();
                    }
                }
                Err(code) => {
                    self.is_loading = false;
                    self.opencode_ui.command_failure_notice = Some(
                        bot_browser::engine::refusal_message(&code, self.language_id.starts_with("zh"))
                            .to_string(),
                    );
                }
            }
            self.sync_active_tab_from_fields(cx);
            cx.notify();
            return;
        }

        #[cfg(target_os = "macos")]
        if self.active_engine == BrowserEngineKind::WkWebView && !Self::is_headless_or_offline_env()
        {
            let tab_key = self.active_wkwebview_tab_key();
            if let Some(wv) = self.wkwebviews.get_mut(&tab_key) {
                wv.load_url(&target);
                self.wkwebview_pending_urls.remove(&tab_key);
                self.current_url = target;
                self.sync_active_tab_from_fields(cx);
                cx.notify();
                return;
            }
            self.wkwebview_pending_urls.insert(tab_key, target.clone());
            self.current_url = target;
            self.sync_active_tab_from_fields(cx);
            cx.notify();
            return;
        }

        if let Some(ref surface) = self.cdp_surface {
            if self.cdp_nav_in_flight {
                self.pending_cdp_nav = Some(PendingCdpNav::Navigate(target));
            } else {
                self.cdp_nav_in_flight = true;
                self.pending_cdp_nav = None;
                surface.update(cx, |s, scx| s.navigate_and_refresh(target.clone(), scx));
            }
            self.sync_active_tab_from_fields(cx);
            cx.notify();
            return;
        }

        if let Some(backend) = self.active_backend.clone().or_else(|| self.cdp_backend.clone()) {
            let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
            let target_clone = target.clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let res = run_on_tokio(&handle, async move {
                    backend.navigate(&target_clone).await.map_err(|e| e.to_string())
                })
                .await;
                let _ = weak.update(app, |this, cx| {
                    if this.nav_request_generation != nav_gen {
                        return;
                    }
                    this.is_loading = false;
                    match res {
                        Ok(Ok(nav)) => {
                            this.current_url = nav.url.clone();
                            if this.active_input != ActiveBrowserInput::AddressBar {
                                this.url_input = nav.url;
                            }
                            this.page_title = nav.title;
                            this.last_error = None;
                        }
                        Ok(Err(err)) | Err(err) => {
                            if let Some(tab) = this.session.active_tab_mut() {
                                tab.diagnostic_error_count =
                                    tab.diagnostic_error_count.saturating_add(1);
                            }
                            this.last_error = Some(err);
                        }
                    }
                    this.sync_active_tab_from_fields(cx);
                    cx.notify();
                });
            })
            .detach();
        } else if let Some(orch) = self.orchestrator.clone() {
            let sid = self.active_session_id.clone();
            let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let res = run_on_tokio(&handle, async move {
                    let backend: Arc<dyn BrowserSessionBackend> = orch
                        .ensure_session_backend(&sid, None)
                        .await
                        .map_err(|e| e.to_string())?;
                    let nav = backend.navigate(&target).await.map_err(|e| e.to_string())?;
                    Ok::<_, String>((backend, nav))
                })
                .await;
                let _ = weak.update(app, |this, cx| {
                    if this.nav_request_generation != nav_gen {
                        return;
                    }
                    this.is_loading = false;
                    match res {
                        Ok(Ok((backend, nav))) => {
                            this.set_cdp_backend(backend, cx);
                            this.current_url = nav.url.clone();
                            if this.active_input != ActiveBrowserInput::AddressBar {
                                this.url_input = nav.url;
                            }
                            this.page_title = nav.title;
                            this.last_error = None;
                        }
                        Ok(Err(err)) | Err(err) => {
                            if let Some(tab) = this.session.active_tab_mut() {
                                tab.diagnostic_error_count =
                                    tab.diagnostic_error_count.saturating_add(1);
                            }
                            this.last_error = Some(err);
                        }
                    }
                    this.sync_active_tab_from_fields(cx);
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.is_loading = false;
            self.current_url = target;
            self.last_error = Some("No active browser backend configured".to_string());
            self.sync_active_tab_from_fields(cx);
            cx.notify();
        }
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.session.active_tab_mut() {
            if tab.nav_index > 0 {
                tab.nav_index -= 1;
                tab.can_go_back = tab.nav_index > 0;
                tab.can_go_forward = tab.nav_index + 1 < tab.nav_history.len();
                self.can_go_back = tab.can_go_back;
                self.can_go_forward = tab.can_go_forward;
            }
        }
        if self.active_engine == BrowserEngineKind::CefEngine {
            if let Some((host, tid)) = self.active_cef_tab_target() {
                self.is_loading = true;
                self.last_error = None;
                host.back(tid);
            }
            cx.notify();
            return;
        }
        #[cfg(target_os = "macos")]
        if self.active_engine == BrowserEngineKind::WkWebView && !Self::is_headless_or_offline_env()
        {
            if let Some(wv) = self.active_wkwebview_mut() {
                let _ = wv.go_back();
            }
            cx.notify();
            return;
        }
        if let Some(ref s) = self.cdp_surface {
            self.is_loading = true;
            self.last_error = None;
            if self.cdp_nav_in_flight {
                self.pending_cdp_nav = Some(PendingCdpNav::GoBack);
            } else {
                self.cdp_nav_in_flight = true;
                self.pending_cdp_nav = None;
                s.update(cx, |surface, scx| surface.go_back_and_refresh(scx));
            }
        }
        cx.notify();
    }

    pub fn go_forward(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.session.active_tab_mut() {
            if tab.nav_index + 1 < tab.nav_history.len() {
                tab.nav_index += 1;
                tab.can_go_back = tab.nav_index > 0;
                tab.can_go_forward = tab.nav_index + 1 < tab.nav_history.len();
                self.can_go_back = tab.can_go_back;
                self.can_go_forward = tab.can_go_forward;
            }
        }
        if self.active_engine == BrowserEngineKind::CefEngine {
            if let Some((host, tid)) = self.active_cef_tab_target() {
                self.is_loading = true;
                self.last_error = None;
                host.forward(tid);
            }
            cx.notify();
            return;
        }
        #[cfg(target_os = "macos")]
        if self.active_engine == BrowserEngineKind::WkWebView && !Self::is_headless_or_offline_env()
        {
            if let Some(wv) = self.active_wkwebview_mut() {
                let _ = wv.go_forward();
            }
            cx.notify();
            return;
        }
        if let Some(ref s) = self.cdp_surface {
            self.is_loading = true;
            self.last_error = None;
            if self.cdp_nav_in_flight {
                self.pending_cdp_nav = Some(PendingCdpNav::GoForward);
            } else {
                self.cdp_nav_in_flight = true;
                self.pending_cdp_nav = None;
                s.update(cx, |surface, scx| surface.go_forward_and_refresh(scx));
            }
        }
        cx.notify();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.active_engine == BrowserEngineKind::CefEngine {
            self.sync_cef_visibility(cx);
            let active_host = self.active_cef_host();
            if !Self::is_headless_or_offline_env()
                && active_host.is_installed()
                && !active_host.is_connected()
            {
                active_host.connect_async();
            }
            if let Some((host, tid)) = self.active_cef_tab_target() {
                self.is_loading = true;
                self.last_error = None;
                if let Some(tab) = self.session.active_tab_mut() {
                    tab.loading = true;
                }
                let fallback_url = self
                    .session
                    .active_tab()
                    .map(|t| t.url.clone())
                    .filter(|u| !u.trim().is_empty() && !u.eq_ignore_ascii_case("about:blank"))
                    .or_else(|| {
                        (!self.current_url.trim().is_empty()
                            && !self.current_url.eq_ignore_ascii_case("about:blank"))
                        .then(|| self.current_url.clone())
                    });
                let had_controlled_refusal = host.tab(tid).is_some_and(|t| {
                    t.prompts
                        .refusal
                        .as_ref()
                        .is_some_and(|r| r.code.contains("controlled_permission_refused"))
                        || t.load_error
                            .as_deref()
                            .is_some_and(|e| e.contains("controlled_permission_refused"))
                });
                if had_controlled_refusal {
                    let _ = host.set_agent_driven(tid, false);
                }
                if !host.is_tab_alive(tid) {
                    let _ = host.respawn_tab(tid, fallback_url.as_deref());
                } else {
                    host.reload_with_fallback(tid, false, fallback_url.as_deref());
                }
                if let Some(ref surface) = self.cef_surface {
                    let host_clone = Arc::clone(&host);
                    surface.update(cx, |s, scx| {
                        s.request_repaint_resize();
                        s.set_host_and_tab(host_clone, tid, scx);
                        s.sync_latest_frame(scx);
                    });
                }
            }
            cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            cx.notify();
            return;
        }
        #[cfg(target_os = "macos")]
        if self.active_engine == BrowserEngineKind::WkWebView && !Self::is_headless_or_offline_env()
        {
            let active_key = self.active_wkwebview_tab_key();
            self.wkwebview_passkey_refused.remove(&active_key);
            self.is_loading = true;
            self.last_error = None;
            let fallback_url = self
                .session
                .active_tab()
                .map(|t| t.url.clone())
                .filter(|u| !u.trim().is_empty() && !u.eq_ignore_ascii_case("about:blank"))
                .or_else(|| {
                    (!self.current_url.trim().is_empty()
                        && !self.current_url.eq_ignore_ascii_case("about:blank"))
                    .then(|| self.current_url.clone())
                });
            if let Some(tab) = self.session.active_tab_mut() {
                tab.loading = true;
            }
            if let Some(wv) = self.active_wkwebview_mut() {
                wv.reload_or_load_url(fallback_url.as_deref());
            } else if let Some(url) = fallback_url {
                let key = self.active_wkwebview_tab_key();
                self.wkwebview_pending_urls.insert(key, url);
            }
            cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            cx.notify();
            return;
        }
        if let Some(ref s) = self.cdp_surface {
            self.is_loading = true;
            self.last_error = None;
            if self.cdp_nav_in_flight {
                self.pending_cdp_nav = Some(PendingCdpNav::Reload);
            } else {
                self.cdp_nav_in_flight = true;
                self.pending_cdp_nav = None;
                s.update(cx, |surface, scx| surface.reload_and_refresh(scx));
            }
        }
        cx.notify();
    }

    pub fn stop_loading(&mut self, cx: &mut Context<Self>) {
        self.is_loading = false;
        self.pending_cdp_nav = None;
        self.cdp_nav_in_flight = false;
        self.nav_request_generation = self.nav_request_generation.wrapping_add(1);
        if self.active_engine == BrowserEngineKind::CefEngine {
            if let Some((host, tid)) = self.active_cef_tab_target() {
                host.stop(tid);
            }
        }
        #[cfg(target_os = "macos")]
        if self.active_engine == BrowserEngineKind::WkWebView && !Self::is_headless_or_offline_env()
        {
            if let Some(wv) = self.active_wkwebview_mut() {
                wv.stop_loading();
            }
        }
        if let Some(tab) = self.session.active_tab_mut() {
            tab.loading = false;
        }
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
    }

    pub fn user_take_over(&mut self, cx: &mut Context<Self>) {
        if let Some(ref session) = self.automation_session {
            session.user_take_over();
            self.control_mode = session.control_mode();
        } else {
            self.control_mode = BrowserControlMode::UserTakeover { paused_at_step: 0 };
        }
        self.agent_overlay.hide_cursor(&self.active_session_id);
        let active_space_id = self.task_spaces.active_space_id.clone();
        let is_zh = self.language_id.starts_with("zh");
        let _ = self.task_spaces.take_over_space(&active_space_id, is_zh);
        if active_space_id != crate::views::browser::USER_TASK_SPACE_ID {
            let _ = self
                .session_registry
                .hand_off_task_space(&active_space_id, Some("user_takeover"));
        }
        self.sync_cef_agent_driven_for_tabs(std::slice::from_ref(&self.active_session_id), false);
        if let Some(tab) = self.session.active_tab_mut() {
            tab.user_control = true;
        }
        self.sync_wkwebview_ai_control_state();
        let interactive = self.is_cdp_surface_visible();
        if let Some(ref surface) = self.cef_surface {
            surface.update(cx, |s, _| s.set_interactive_enabled(interactive));
        }
        if let Some(ref surface) = self.cdp_surface {
            if self.active_engine == BrowserEngineKind::RustCdp && self.cdp_nav_in_flight {
                self.pending_cdp_refresh = true;
            }
            surface.update(cx, |s, scx| {
                s.set_interactive_enabled(interactive);
                s.refresh_frame(scx);
                if interactive {
                    s.ensure_auto_refresh(std::time::Duration::from_millis(900), scx);
                }
            });
        }
        self.recorder.push_log(
            BrowserLogLevel::Warning,
            "User took over browser control",
            "AI paused; manual interaction enabled",
            None,
        );
        self.reconcile_dock_auto_tuck();
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
    }

    pub fn user_resume_ai(&mut self, cx: &mut Context<Self>) {
        let _ = self.user_resume_ai_checked(false, cx);
    }

    pub fn user_resume_ai_from_dock(&mut self, cx: &mut Context<Self>) {
        let _ = self.user_resume_ai_checked(true, cx);
    }

    /// Resumes AI control on the active browser session and returns `true` iff a live
    /// suspended takeover waiter was woken. When `emit_resume_event` is `true` and the
    /// session was paused in takeover mode, emits `BrowserWorkspaceEvent::TakeoverResumed`
    /// so `AppShell` can resolve the chat card and wake the bot if no turn was suspended.
    pub fn user_resume_ai_checked(
        &mut self,
        emit_resume_event: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let was_paused = matches!(
            self.control_mode(),
            BrowserControlMode::WaitingForTakeover { .. }
                | BrowserControlMode::UserTakeover { .. }
        ) || self.session.active_tab().is_some_and(|t| t.user_control);
        let had_active_waiter = if let Some(ref session) = self.automation_session {
            let woke = session.user_resume_ai_checked();
            self.control_mode = session.control_mode();
            woke
        } else {
            self.control_mode = BrowserControlMode::Idle;
            false
        };
        let active_space_id = self.task_spaces.active_space_id.clone();
        let is_zh = self.language_id.starts_with("zh");
        let _ = self.task_spaces.hand_back_space(&active_space_id, is_zh);
        if active_space_id != crate::views::browser::USER_TASK_SPACE_ID {
            let _ = self.session_registry.take_over_task_space(&active_space_id);
            self.sync_cef_agent_driven_for_tabs(std::slice::from_ref(&self.active_session_id), true);
        }
        self.takeover_reasons_by_tab.remove(&self.active_session_id);
        self.active_takeover_reason = None;
        self.agent_overlay
            .on_control_mode_changed(&self.active_session_id, &self.control_mode);
        if let Some(tab) = self.session.active_tab_mut() {
            tab.user_control = false;
        }
        self.sync_cdp_surface_interactivity(cx);
        self.recorder.push_log(
            BrowserLogLevel::Info,
            "Control returned to AI",
            "Resuming from live browser state",
            None,
        );
        self.reconcile_dock_auto_tuck();
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        if emit_resume_event && was_paused {
            cx.emit(BrowserWorkspaceEvent::TakeoverResumed {
                session_id: self.active_session_id.clone(),
                had_active_waiter,
            });
        }
        cx.notify();
        had_active_waiter
    }

    /// Clears `user_control` on a specific tab (even when another tab/popup is active in UI).
    pub fn clear_tab_user_control(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if let Some(tab) = self.session.tab_by_id_mut(session_id) {
            if tab.user_control {
                tab.user_control = false;
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                cx.notify();
            }
        }
    }

    /// Reads the freshest live `(url, title)` for `session_id` (falling back to the active tab
    /// or a matching host tab) so takeover resume prompts reflect the user's post-login page.
    pub fn live_url_and_title_for_session(
        &self,
        session_id: &str,
        url_hint: Option<&str>,
    ) -> (Option<String>, Option<String>) {
        let trimmed_sid = session_id.trim();
        let sanitize_url = |u: &str| -> Option<String> {
            let t = u.trim();
            if t.is_empty() || t.eq_ignore_ascii_case("about:blank") {
                None
            } else {
                Some(t.to_string())
            }
        };
        let sanitize_title = |t: &str| -> Option<String> {
            let s = t.trim();
            (!s.is_empty()).then(|| s.to_string())
        };

        if !trimmed_sid.is_empty() {
            #[cfg(target_os = "macos")]
            if let Some(wv) = self.wkwebviews.get(trimmed_sid) {
                let u = sanitize_url(&wv.current_url());
                let t = sanitize_title(&wv.page_title());
                if u.is_some() || t.is_some() {
                    return (u, t);
                }
            }
            if let Some(&cef_tid) = self.tab_cef_ids.get(trimmed_sid) {
                if let Some(ct) = self.cef_host_for_tab(trimmed_sid).tab(cef_tid) {
                    let u = sanitize_url(&ct.url);
                    let t = sanitize_title(&ct.title);
                    if u.is_some() || t.is_some() {
                        return (u, t);
                    }
                }
            }
            if let Some(tab) = self.session.tab_by_id(trimmed_sid) {
                let u = sanitize_url(&tab.url);
                let t = sanitize_title(&tab.title);
                if u.is_some() || t.is_some() {
                    return (u, t);
                }
            }
        }

        if let Some(hint_host) = url_hint
            .and_then(|u| bot_browser::NormalizedOrigin::parse(u).ok())
            .map(|o| o.host().to_ascii_lowercase())
        {
            for tab in &self.session.tabs {
                #[cfg(target_os = "macos")]
                if let Some(wv) = self.wkwebviews.get(&tab.id) {
                    let candidate_url =
                        sanitize_url(&wv.current_url()).or_else(|| sanitize_url(&tab.url));
                    if let Some(ref u) = candidate_url {
                        if let Ok(o) = bot_browser::NormalizedOrigin::parse(u) {
                            if o.host().eq_ignore_ascii_case(&hint_host) {
                                let title = sanitize_title(&wv.page_title())
                                    .or_else(|| sanitize_title(&tab.title));
                                return (candidate_url, title);
                            }
                        }
                    }
                }
                let live_ct = self
                    .tab_cef_ids
                    .get(&tab.id)
                    .and_then(|&tid| self.cef_host_for_tab(&tab.id).tab(tid));
                let candidate_url = live_ct
                    .as_ref()
                    .and_then(|ct| sanitize_url(&ct.url))
                    .or_else(|| sanitize_url(&tab.url));
                if let Some(ref u) = candidate_url {
                    if let Ok(o) = bot_browser::NormalizedOrigin::parse(u) {
                        if o.host().eq_ignore_ascii_case(&hint_host) {
                            let title = live_ct
                                .as_ref()
                                .and_then(|ct| sanitize_title(&ct.title))
                                .or_else(|| sanitize_title(&tab.title));
                            return (candidate_url, title);
                        }
                    }
                }
            }
        }

        #[cfg(target_os = "macos")]
        if self.active_engine == BrowserEngineKind::WkWebView {
            if let Some(wv) = self.active_wkwebview() {
                let u = sanitize_url(&wv.current_url());
                let t = sanitize_title(&wv.page_title());
                if u.is_some() || t.is_some() {
                    return (u, t);
                }
            }
        }
        if let Some((host, tid)) = self.active_cef_tab_target() {
            if let Some(ct) = host.tab(tid) {
                let u = sanitize_url(&ct.url);
                let t = sanitize_title(&ct.title);
                if u.is_some() || t.is_some() {
                    return (u, t);
                }
            }
        }
        (
            sanitize_url(&self.current_url),
            sanitize_title(&self.page_title),
        )
    }

    /// Re-keys an existing live macOS `WKWebView` tab from `old_key` to `new_key` in place so
    /// subsequent `sync_native_wkwebview` frames keep displaying the exact same live webview
    /// instead of hiding it and spawning a second blank `WKWebView` under `new_key`.
    #[cfg(target_os = "macos")]
    fn rekey_wkwebview_tab(&mut self, old_key: &str, new_key: &str) {
        if old_key == new_key || self.wkwebviews.contains_key(new_key) {
            return;
        }
        let Some(wv) = self.wkwebviews.remove(old_key) else {
            return;
        };
        self.wkwebviews.insert(new_key.to_string(), wv);
        if let Some(cell) = self.wkwebview_listeners.remove(old_key) {
            *cell.write() = new_key.to_string();
            self.wkwebview_listeners.insert(new_key.to_string(), cell);
        }
        if let Some(z) = self.wkwebview_zooms.remove(old_key) {
            self.wkwebview_zooms.insert(new_key.to_string(), z);
        }
        if let Some(pk) = self.wkwebview_passkey_refused.remove(old_key) {
            self.wkwebview_passkey_refused
                .insert(new_key.to_string(), pk);
        }
        if let Some(pending) = self.wkwebview_pending_urls.remove(old_key) {
            self.wkwebview_pending_urls
                .insert(new_key.to_string(), pending);
        }
        if let Some(ts) = self.wkwebview_last_warm_snap_attempt.remove(old_key) {
            self.wkwebview_last_warm_snap_attempt
                .insert(new_key.to_string(), ts);
        }
        if self.session.tab_by_id(new_key).is_none() {
            if let Some(tab) = self.session.tab_by_id_mut(old_key) {
                tab.id = new_key.to_string();
            }
        }
        if self.session.active_tab_id.as_deref() == Some(old_key) {
            self.session.active_tab_id = Some(new_key.to_string());
        }
        if self.active_session_id == old_key {
            self.active_session_id = new_key.to_string();
        }
    }

    /// Binds a live browser tab (CEF or macOS `WKWebView`) matching `session_id` (or `url_hint`
    /// host, or active navigated tab) into `self.session_registry` under `session_id` so a
    /// resumed/restarted bot attaches directly to the exact tab where the user just logged in
    /// instead of opening a fresh blank tab.
    pub fn bind_live_cef_tab_for_session(
        &mut self,
        session_id: &str,
        url_hint: Option<&str>,
        open_if_missing: bool,
        cx: &mut Context<Self>,
    ) -> Option<(
        Arc<BrowserAutomationSession>,
        Option<String>,
        Option<String>,
    )> {
        let trimmed_sid = session_id.trim();
        if trimmed_sid.is_empty() {
            return None;
        }
        let requested_profile = self.tab_profile_id(trimmed_sid);
        let requested_is_fingerprint = Self::is_fingerprint_profile_id(&requested_profile);
        let approval_pending = self.has_pending_domain_approval_for_session(trimmed_sid);
        let hint_url = if approval_pending {
            None
        } else {
            url_hint
                .map(str::trim)
                .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"))
        };
        let hint_host = hint_url
            .and_then(|u| bot_browser::NormalizedOrigin::parse(u).ok())
            .map(|o| o.host().to_ascii_lowercase());
        // Only allow fuzzy tab rebinding (matching another tab by host or active tab) during
        // explicit user-takeover resume (`open_if_missing == false`) and NEVER while domain
        // approval is pending, NEVER onto a private user tab (`bot_visible == false`), and
        // NEVER across different fingerprint isolation profiles.
        let allow_fuzzy_rebind = !open_if_missing && !approval_pending;
        let is_bot_visible_candidate = |tab_id: &str| -> bool {
            !self
                .session_registry
                .tab_visibility(tab_id)
                .is_some_and(|scope| !scope.bot_visible)
                && self.tab_profile_id(tab_id) == requested_profile
        };

        #[cfg(target_os = "macos")]
        if !requested_is_fingerprint
            && !self.tab_cef_ids.contains_key(trimmed_sid)
            && self.active_engine == BrowserEngineKind::WkWebView
            && !Self::is_headless_or_offline_env()
        {
            let mut matched_key = self
                .wkwebviews
                .contains_key(trimmed_sid)
                .then(|| trimmed_sid.to_string());
            if matched_key.is_none() && allow_fuzzy_rebind {
                if let Some(ref host) = hint_host {
                    for (k, wv) in &self.wkwebviews {
                        if !is_bot_visible_candidate(k) {
                            continue;
                        }
                        let candidate_url = wv.current_url();
                        if let Ok(o) = bot_browser::NormalizedOrigin::parse(&candidate_url) {
                            if o.host().eq_ignore_ascii_case(host) {
                                matched_key = Some(k.clone());
                                break;
                            }
                        }
                    }
                }
            }
            if matched_key.is_none() && allow_fuzzy_rebind {
                let active_key = self.active_wkwebview_tab_key();
                if is_bot_visible_candidate(&active_key) {
                    if let Some(wv) = self.wkwebviews.get(&active_key) {
                        let cur = wv.current_url();
                        let u = cur.trim();
                        if !u.is_empty()
                            && !u.eq_ignore_ascii_case("about:blank")
                            && !u.eq_ignore_ascii_case(BROWSER_NEW_TAB_URL)
                        {
                            matched_key = Some(active_key);
                        }
                    }
                }
            }
            if matched_key.is_none() && open_if_missing {
                if let Ok(backend) = self.ensure_wkwebview_tab_for_bot_session(trimmed_sid, cx) {
                    if let Some(u) = hint_url {
                        if let Some(wv) = self.wkwebviews.get_mut(trimmed_sid) {
                            let cur = wv.current_url();
                            if cur.trim().is_empty() || cur.trim().eq_ignore_ascii_case("about:blank")
                            {
                                wv.load_url(u);
                            }
                        } else {
                            self.wkwebview_pending_urls
                                .insert(trimmed_sid.to_string(), u.to_string());
                        }
                        if let Some(tab) = self.session.tab_by_id_mut(trimmed_sid) {
                            tab.record_navigation(u);
                            tab.loading = true;
                        }
                    }
                    let sess = self
                        .session_registry
                        .register_active_backend(trimmed_sid.to_string(), backend);
                    let live_url = self
                        .wkwebviews
                        .get(trimmed_sid)
                        .map(|w| w.current_url())
                        .filter(|u| !u.trim().is_empty() && !u.eq_ignore_ascii_case("about:blank"))
                        .or_else(|| hint_url.map(str::to_string));
                    let live_title = self
                        .wkwebviews
                        .get(trimmed_sid)
                        .map(|w| w.page_title())
                        .filter(|t| !t.trim().is_empty() && !t.trim().eq_ignore_ascii_case("about:blank"));
                    return Some((sess, live_url, live_title));
                }
            }
            let key = matched_key?;
            if key != trimmed_sid {
                self.rekey_wkwebview_tab(&key, trimmed_sid);
            }
            let resolved_key = if self.wkwebviews.contains_key(trimmed_sid) {
                trimmed_sid
            } else {
                key.as_str()
            };
            let wv = self.wkwebviews.get(resolved_key)?;
            let backend: Arc<dyn BrowserSessionBackend> = wv.backend();
            let live_url = Some(wv.current_url())
                .map(|u| u.trim().to_string())
                .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"));
            let live_title = Some(wv.page_title())
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("about:blank"));
            let sess = self
                .session_registry
                .register_active_backend(trimmed_sid.to_string(), backend);
            return Some((sess, live_url, live_title));
        }

        if self.active_engine != BrowserEngineKind::CefEngine
            && !requested_is_fingerprint
            && !self.tab_cef_ids.contains_key(trimmed_sid)
        {
            return None;
        }

        let mut resolved_target: Option<(Arc<CefEngineHost>, u64)> = self
            .tab_cef_ids
            .get(trimmed_sid)
            .copied()
            .map(|tid| (self.cef_host_for_tab(trimmed_sid), tid));

        if resolved_target.is_none() && allow_fuzzy_rebind {
            if let Some(ref host) = hint_host {
                for tab in &self.session.tabs {
                    if !is_bot_visible_candidate(&tab.id) {
                        continue;
                    }
                    if let Some(&tid) = self.tab_cef_ids.get(&tab.id) {
                        let tab_host = self.cef_host_for_tab(&tab.id);
                        let candidate_url = tab_host
                            .tab(tid)
                            .map(|ct| ct.url)
                            .filter(|u| !u.trim().is_empty())
                            .unwrap_or_else(|| tab.url.clone());
                        if let Ok(o) = bot_browser::NormalizedOrigin::parse(&candidate_url) {
                            if o.host().eq_ignore_ascii_case(host) {
                                resolved_target = Some((tab_host, tid));
                                break;
                            }
                        }
                    }
                }
            }
        }

        if resolved_target.is_none() && allow_fuzzy_rebind {
            let active_tab_id = self.session.active_tab_id.clone();
            if active_tab_id
                .as_deref()
                .is_none_or(is_bot_visible_candidate)
            {
                if let Some((active_host, active_tid)) = self.active_cef_tab_target() {
                    if let Some(ct) = active_host.tab(active_tid) {
                        let u = ct.url.trim();
                        if !u.is_empty()
                            && !u.eq_ignore_ascii_case("about:blank")
                            && !u.eq_ignore_ascii_case(BROWSER_NEW_TAB_URL)
                        {
                            resolved_target = Some((active_host, active_tid));
                        }
                    }
                }
            }
        }

        if resolved_target.is_none()
            && open_if_missing
            && !requested_is_fingerprint
            && self.cef_host.is_installed()
        {
            let initial_url = hint_url.unwrap_or("about:blank");
            let tid = self.ensure_cef_tab_for_key(trimmed_sid, initial_url, cx);
            resolved_target = Some((self.cef_host_for_tab(trimmed_sid), tid));
        }

        let (resolved_host, cef_tid) = resolved_target?;
        if !resolved_host.is_tab_alive(cef_tid) {
            if resolved_host.is_installed() {
                let _ = resolved_host.respawn_tab(cef_tid, hint_url);
            } else {
                return None;
            }
        }
        resolved_host.set_tab_ui_attached(cef_tid, true);
        self.tab_cef_ids.insert(trimmed_sid.to_string(), cef_tid);
        if !Arc::ptr_eq(&resolved_host, &self.cef_host) {
            self.tab_cef_hosts
                .insert(trimmed_sid.to_string(), Arc::clone(&resolved_host));
        }
        let backend: Arc<dyn BrowserSessionBackend> = Arc::new(
            bot_browser::engine::CefEngineBackend::new(Arc::clone(&resolved_host), cef_tid),
        );
        let sess = self
            .session_registry
            .register_active_backend(trimmed_sid.to_string(), backend);
        let live_tab = resolved_host.tab(cef_tid);
        let live_url = live_tab
            .as_ref()
            .map(|t| t.url.trim().to_string())
            .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"));
        let live_title = live_tab
            .as_ref()
            .map(|t| t.title.trim().to_string())
            .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("about:blank"));
        Some((sess, live_url, live_title))
    }

    pub fn user_cancel_ai(&mut self, cx: &mut Context<Self>) {
        if let Some(ref session) = self.automation_session {
            session.user_cancel_ai();
            self.control_mode = session.control_mode();
        } else {
            self.control_mode = BrowserControlMode::Idle;
        }
        self.takeover_reasons_by_tab.remove(&self.active_session_id);
        self.active_takeover_reason = None;
        if let Some(tab) = self.session.active_tab_mut() {
            tab.user_control = false;
        }
        self.sync_wkwebview_ai_control_state();
        let interactive = self.is_cdp_surface_visible();
        if let Some(ref surface) = self.cef_surface {
            surface.update(cx, |s, _| s.set_interactive_enabled(interactive));
        }
        if let Some(ref surface) = self.cdp_surface {
            surface.update(cx, |s, _| s.set_interactive_enabled(interactive));
        }
        self.recorder.push_log(
            BrowserLogLevel::Warning,
            "AI automation cancelled",
            String::new(),
            None,
        );
        self.reconcile_dock_auto_tuck();
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
    }

    pub fn toggle_dom_recording(&mut self, cx: &mut Context<Self>) {
        if self.recorder.is_dom_recording {
            self.flush_pending_dom_fill();
        }
        self.recorder.is_dom_recording = !self.recorder.is_dom_recording;
        if let Some(tab) = self.session.active_tab_mut() {
            tab.recording = self.recorder.is_dom_recording;
        }
        #[cfg(target_os = "macos")]
        for wv in self.wkwebviews.values() {
            wv.set_dom_recording(self.recorder.is_dom_recording);
        }
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
    }

    // ========================================================================
    // OpenBot 1:1 Multi-Tab, Omnibox, Preview Capture, Dock & Teach Logic
    // ========================================================================

    pub fn now_epoch_ms() -> u64 {
        Utc::now().timestamp_millis().max(0) as u64
    }

    /// True when any GPUI menu/suggestions popover overlaps the viewport (`useBrowserPageCover`).
    pub fn has_covering_popover(&self) -> bool {
        self.page_menu_open
            || self.tab_context_menu_tab_id.is_some()
            || self.login_import.open
            || self.fingerprint.switcher_popover_open
            || self.opencode_ui.has_open_popover()
            || (self.address_suggestions_open && !self.current_address_suggestions().is_empty())
    }

    pub fn close_all_browser_popovers(&mut self) -> bool {
        let had = self.page_menu_open
            || self.tab_context_menu_tab_id.is_some()
            || self.login_import.open
            || self.fingerprint.switcher_popover_open
            || self.address_suggestions_open
            || self.opencode_ui.close_popovers();
        self.page_menu_open = false;
        self.tab_context_menu_tab_id = None;
        self.login_import.open = false;
        self.fingerprint.switcher_popover_open = false;
        self.address_suggestions_open = false;
        self.address_suggestion_active_idx = None;
        had
    }

    pub fn current_address_suggestions(&self) -> Vec<BrowserSuggestion> {
        let comp = browser_completion(&self.url_input, &self.session.history);
        browser_suggestions(
            &self.url_input,
            comp,
            &self.session.tabs,
            self.session.active_tab_id.as_deref(),
            &self.session.history,
        )
    }

    pub fn choose_address_suggestion(
        &mut self,
        row: &BrowserSuggestion,
        cx: &mut Context<Self>,
    ) {
        self.address_suggestions_open = false;
        self.address_suggestion_active_idx = None;
        self.assign_active_input(ActiveBrowserInput::None);
        if let Some(ref tab_id) = row.tab_id {
            self.activate_tab(tab_id, cx);
        } else {
            self.navigate(&row.url, cx);
        }
    }

    pub fn sync_active_tab_from_fields(&mut self, cx: &mut Context<Self>) {
        let url_snapshot = if !self.current_url.is_empty() {
            self.current_url.clone()
        } else {
            self.url_input.clone()
        };
        let title_snapshot = self.page_title.clone();
        let can_back = self.can_go_back;
        let can_fwd = self.can_go_forward;
        let loading = self.is_loading;
        let recording = self.recorder.is_dom_recording || self.teach.is_recording();
        let user_ctrl = matches!(self.control_mode(), BrowserControlMode::UserTakeover { .. });
        let profile = self.active_profile_id.clone();

        if let Some(tab) = self.session.active_tab_mut() {
            if !url_snapshot.is_empty() {
                tab.record_navigation(&url_snapshot);
            }
            if !title_snapshot.is_empty() {
                tab.title = title_snapshot.clone();
            }
            tab.loading = loading;
            tab.can_go_back = tab.can_go_back || can_back;
            tab.can_go_forward = tab.can_go_forward || can_fwd;
            tab.recording = recording;
            tab.user_control = user_ctrl;
            tab.profile_id = profile;
        }
        if !url_snapshot.is_empty() {
            self.session.record_visit(&url_snapshot, &title_snapshot);
            self.session.record_title(&url_snapshot, &title_snapshot);
            self.persist_visit_to_history_store(&url_snapshot, &title_snapshot);
        }
        self.reconcile_dock_auto_tuck();
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
    }

    pub fn update_active_tab_preview(
        &mut self,
        img: Arc<RenderImage>,
        width: u32,
        height: u32,
        cx: &mut Context<Self>,
    ) {
        let now_ms = Self::now_epoch_ms();
        if let Some(tab) = self.session.active_tab_mut() {
            if let Some(prev) = tab.preview.image.replace(Arc::clone(&img)) {
                if !Arc::ptr_eq(&prev, &img) {
                    crate::ui::drop_exclusive_image_app(cx, prev);
                }
            }
            tab.preview.width = width;
            tab.preview.height = height;
            tab.preview.failed = false;
            tab.preview.captured_at_ms = now_ms;
        }
    }

    /// Captures a live preview thumbnail for the active tab (`CefEngine`, `RustCdp`, or `WKWebView`).
    pub fn capture_active_tab_preview(&mut self, cx: &mut Context<Self>) {
        if self.active_engine == BrowserEngineKind::CefEngine {
            if let Some(ref surface) = self.cef_surface {
                let (img, sz) = {
                    let sr = surface.read(cx);
                    (sr.rendered_image().cloned(), sr.frame_pixel_size())
                };
                if let Some(image) = img {
                    let (w, h) = sz.unwrap_or((1280, 800));
                    self.update_active_tab_preview(image, w, h, cx);
                    cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                    cx.notify();
                    return;
                }
            }
        }
        if let Some(ref surface) = self.cdp_surface {
            let (img, sz) = {
                let sr = surface.read(cx);
                (sr.rendered_image().cloned(), sr.frame_pixel_size())
            };
            if let Some(image) = img {
                let (w, h) = sz.unwrap_or((1280, 800));
                self.update_active_tab_preview(image, w, h, cx);
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                cx.notify();
                return;
            }
        }
        if self.pending_preview_capture {
            return;
        }
        let Some(backend) = self.active_backend.clone().or_else(|| self.cdp_backend.clone()) else {
            return;
        };
        let Some(target_tab_id) = self.session.active_tab_id.clone() else {
            return;
        };
        self.pending_preview_capture = true;
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let png = backend
                    .capture_screenshot()
                    .await
                    .map_err(|e| e.to_string())?;
                decode_png_to_render_image(&png)
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                this.pending_preview_capture = false;
                let now_ms = Self::now_epoch_ms();
                if let Some(tab) = this.session.tab_by_id_mut(&target_tab_id) {
                    match res {
                        Ok(Ok((img, (w, h)))) => {
                            if let Some(old) = tab.preview.image.replace(img) {
                                crate::ui::drop_exclusive_image_app(cx, old);
                            }
                            tab.preview.width = w;
                            tab.preview.height = h;
                            tab.preview.failed = false;
                            tab.preview.captured_at_ms = now_ms;
                        }
                        Ok(Err(_)) | Err(_) => {
                            if tab.preview.image.is_none() {
                                tab.preview.failed = true;
                            }
                        }
                    }
                }
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens a new browser tab (`BROWSER_NEW_TAB_URL` by default), optionally focusing the address bar.
    pub fn open_new_tab(
        &mut self,
        raw_url: Option<&str>,
        after_id: Option<String>,
        focus_address: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        self.close_all_browser_popovers();
        let url = raw_url.unwrap_or(BROWSER_NEW_TAB_URL);
        let owner_id = Some(self.dock.active_agent.agent_id.clone());
        let profile = self.active_profile_id.clone();
        let tab_is_fingerprint = Self::is_fingerprint_profile_id(&profile);
        let tab_id = self.session.open_tab(
            url,
            owner_id,
            None,
            &profile,
            TabPlacement {
                after_id,
                index: None,
            },
            true,
        )?;
        self.sync_tab_profile_metadata(&tab_id, &profile);
        if tab_is_fingerprint {
            self.session_registry.set_tab_profile(&tab_id, &profile);
            if let Some(ref orch) = self.orchestrator {
                let _ = orch.bind_session_profile(&tab_id, &profile);
            }
        }
        let resolved_url = self
            .session
            .tab_by_id(&tab_id)
            .map(|t| t.url.clone())
            .unwrap_or_else(|| BROWSER_NEW_TAB_URL.to_string());
        let resolved_title = self
            .session
            .tab_by_id(&tab_id)
            .map(|t| t.title.clone())
            .unwrap_or_default();
        // A user-opened or popup tab is independent of any background bot automation session:
        // stop stale bot events from locking out input or showing bogus Resume/Stop buttons here.
        self.closing_locked_tab_width_px = None;
        self.event_listener_generation = self.event_listener_generation.wrapping_add(1);
        self.automation_session = None;
        self.control_mode = BrowserControlMode::Idle;
        self.active_session_id = tab_id.clone();
        self.task_spaces.register_user_tab(&tab_id, true);
        self.url_input = resolved_url.clone();
        self.current_url = resolved_url.clone();
        self.page_title = resolved_title;
        self.can_go_back = false;
        self.can_go_forward = false;
        self.sync_cdp_surface_interactivity(cx);
        if tab_is_fingerprint
            && self.active_engine == BrowserEngineKind::WkWebView
            && self.cef_host.is_installed()
        {
            self.set_native_webview_hidden(true);
            self.active_engine = BrowserEngineKind::CefEngine;
            self.sync_cef_visibility(cx);
        }
        #[cfg(target_os = "macos")]
        if self.active_engine == BrowserEngineKind::WkWebView {
            // Hide previous tab's native WKWebView immediately so the newly opened tab attaches cleanly.
            self.set_native_webview_hidden(true);
        }
        let opened_directly_in_cef = if self.active_engine == BrowserEngineKind::CefEngine {
            let existed = self.tab_cef_ids.contains_key(&tab_id);
            let _ = self.ensure_cef_tab_for_key(&tab_id, &resolved_url, cx);
            !existed
        } else {
            false
        };
        if focus_address {
            self.set_active_input(ActiveBrowserInput::AddressBar, window, cx);
        }
        if !opened_directly_in_cef {
            self.navigate(&resolved_url, cx);
        } else {
            self.is_loading = !resolved_url.eq_ignore_ascii_case("about:blank");
            self.last_error = None;
        }
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
            kind: BrowserDataMutationKind::Tabs,
        });
        cx.notify();
        Ok(tab_id)
    }

    /// Opens a link in a new background browser tab without stealing focus from the active tab,
    /// preserving the active tab's isolated fingerprint profile when applicable.
    pub fn open_new_background_tab(
        &mut self,
        raw_url: &str,
        after_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let prev_active = self.session.active_tab_id.clone();
        let owner_id = Some(self.dock.active_agent.agent_id.clone());
        let profile = self.active_profile_id.clone();
        let tab_is_fingerprint = Self::is_fingerprint_profile_id(&profile);
        let tab_id = self.session.open_tab(
            raw_url,
            owner_id,
            None,
            &profile,
            TabPlacement {
                after_id,
                index: None,
            },
            false,
        )?;
        self.session.active_tab_id = prev_active;
        self.sync_tab_profile_metadata(&tab_id, &profile);
        if tab_is_fingerprint {
            self.session_registry.set_tab_profile(&tab_id, &profile);
            if let Some(ref orch) = self.orchestrator {
                let _ = orch.bind_session_profile(&tab_id, &profile);
            }
        }
        let resolved_url = self
            .session
            .tab_by_id(&tab_id)
            .map(|t| t.url.clone())
            .unwrap_or_else(|| raw_url.to_string());
        self.task_spaces.register_user_tab(&tab_id, false);
        if self.active_engine == BrowserEngineKind::CefEngine {
            let mut opened_on_pool: Option<(Arc<CefEngineHost>, u64)> = None;
            if tab_is_fingerprint {
                if let (Some(mgr), Some(pool)) =
                    (self.fingerprint_manager.as_ref(), self.cef_host_pool.as_ref())
                {
                    if let Ok(record) = mgr.get_profile(&profile) {
                        if let Ok(pooled_host) =
                            pool.get_or_create_host(&profile, &record.spec.locale_geo.locale)
                        {
                            let is_dark = self.palette.openbot_palette().scheme.is_dark();
                            pooled_host.set_color_scheme(is_dark);
                            let remote_proxy = if record.spec.proxy.is_proxied() {
                                self.proxy_bridges.get_remote_proxy_config(&profile)
                            } else {
                                None
                            };
                            let accept_language =
                                (!record.spec.locale_geo.accept_language.trim().is_empty())
                                    .then(|| record.spec.locale_geo.accept_language.clone());
                            let open_url =
                                if record.spec.proxy.is_proxied() && remote_proxy.is_none() {
                                    "about:blank"
                                } else {
                                    resolved_url.as_str()
                                };
                            let ctx = bot_browser::engine::ContextKind::FingerprintProfile {
                                profile_id: profile.clone(),
                                proxy: remote_proxy,
                                accept_language,
                            };
                            let opts = bot_browser::engine::OpenTabOptions::default()
                                .with_background(true)
                                .with_context(ctx)
                                .with_profile_id(&profile)
                                .with_fingerprint(record.spec.clone());
                            let created = pooled_host.open_tab_with_options(open_url, opts);
                            pooled_host.set_tab_ui_attached(created, true);
                            self.tab_cef_ids.insert(tab_id.clone(), created);
                            self.tab_cef_hosts
                                .insert(tab_id.clone(), Arc::clone(&pooled_host));
                            if !Self::is_headless_or_offline_env()
                                && pooled_host.is_installed()
                                && !pooled_host.is_connected()
                            {
                                pooled_host.connect_async();
                            }
                            opened_on_pool = Some((pooled_host, created));
                        }
                    }
                }
            }
            if opened_on_pool.is_none() && !tab_is_fingerprint {
                let created = self.cef_host.open_tab_with_options(
                    &resolved_url,
                    bot_browser::engine::OpenTabOptions::default().with_background(true),
                );
                self.cef_host.set_tab_ui_attached(created, true);
                self.tab_cef_ids.insert(tab_id.clone(), created);
                self.tab_cef_hosts.remove(&tab_id);
            }
        }
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
            kind: BrowserDataMutationKind::Tabs,
        });
        cx.notify();
        Ok(tab_id)
    }

    /// Switches to an existing tab in `self.session` and synchronizes the active engine
    /// (preserving live CEF/WKWebView tabs or attaching directly to a live `BrowserSessionRegistry` session).
    pub fn activate_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) -> bool {
        self.close_all_browser_popovers();
        let already_active = self.session.active_tab_id.as_deref() == Some(tab_id);
        if !self.session.activate_tab(tab_id) {
            return false;
        }
        self.task_spaces.select_tab(tab_id);
        self.active_takeover_reason = self.takeover_reasons_by_tab.get(tab_id).cloned();
        if let Some(live_sess) = self.session_registry.get_session(tab_id) {
            let tab_meta = self.session.tab_by_id(tab_id).cloned();
            let backend = live_sess.backend();
            let mode = live_sess.control_mode();
            #[cfg(target_os = "macos")]
            let (live_url, live_title, live_back, live_fwd) =
                if let Some(wv) = self.wkwebviews.get(tab_id) {
                    let u = wv.current_url();
                    let t = wv.page_title();
                    (
                        (!u.trim().is_empty() && !u.eq_ignore_ascii_case("about:blank"))
                            .then_some(u)
                            .or_else(|| tab_meta.as_ref().map(|m| m.url.clone())),
                        (!t.trim().is_empty())
                            .then_some(t)
                            .or_else(|| tab_meta.as_ref().map(|m| m.title.clone())),
                        Some(wv.can_go_back()),
                        Some(wv.can_go_forward()),
                    )
                } else {
                    (
                        tab_meta.as_ref().map(|t| t.url.clone()),
                        tab_meta.as_ref().map(|t| t.title.clone()),
                        None,
                        None,
                    )
                };
            #[cfg(not(target_os = "macos"))]
            let (live_url, live_title) = (
                tab_meta.as_ref().map(|t| t.url.clone()),
                tab_meta.as_ref().map(|t| t.title.clone()),
            );
            self.attach_live_bot_session(
                tab_id.to_string(),
                backend,
                live_sess,
                live_url,
                live_title,
                None,
                Some(mode),
                cx,
            );
            #[cfg(target_os = "macos")]
            if let (Some(b), Some(f)) = (live_back, live_fwd) {
                self.can_go_back = b;
                self.can_go_forward = f;
            }
            return true;
        }
        // Switching to a regular user tab: detach any prior bot tab's automation listener and
        // restore full user interactivity so other tabs are never locked by a background bot run.
        self.event_listener_generation = self.event_listener_generation.wrapping_add(1);
        self.automation_session = None;
        self.control_mode = BrowserControlMode::Idle;
        self.active_session_id = tab_id.to_string();
        let tab_profile = self.tab_profile_id(tab_id);
        let tab_is_isolated_fp = self.is_tab_isolated_fingerprint(tab_id);
        self.active_profile_id = tab_profile.clone();
        self.fingerprint.active_profile_id = tab_profile;
        self.sync_cdp_surface_interactivity(cx);
        if let Some(tab) = self.session.tab_by_id(tab_id).cloned() {
            self.url_input = tab.url.clone();
            self.current_url = tab.url.clone();
            self.page_title = tab.title.clone();
            self.can_go_back = tab.can_go_back;
            self.can_go_forward = tab.can_go_forward;
            self.is_loading = tab.loading;
            let tab_override_wk = cfg!(target_os = "macos")
                && !Self::is_headless_or_offline_env()
                && !tab_is_isolated_fp
                && self.tab_wkwebview_override.contains(tab_id);
            let force_cef_for_tab = tab_is_isolated_fp
                || (!tab_override_wk && self.tab_cef_ids.contains_key(tab_id));
            let preferred_is_wkwebview = cfg!(target_os = "macos")
                && !Self::is_headless_or_offline_env()
                && BrowserEngineKind::from_preference_with_cef_available(
                    &self.preferred_engine,
                    false,
                    self.cef_host.is_installed(),
                ) == BrowserEngineKind::WkWebView;
            #[cfg(target_os = "macos")]
            let has_live_wkwebview =
                !Self::is_headless_or_offline_env() && self.wkwebviews.contains_key(tab_id);
            #[cfg(not(target_os = "macos"))]
            let has_live_wkwebview = false;
            let prefer_wkwebview_for_tab = !force_cef_for_tab
                && (tab_override_wk || has_live_wkwebview || preferred_is_wkwebview);

            if force_cef_for_tab && self.active_engine != BrowserEngineKind::CefEngine {
                self.set_native_webview_hidden(true);
                self.active_engine = BrowserEngineKind::CefEngine;
            } else if prefer_wkwebview_for_tab
                && self.active_engine != BrowserEngineKind::WkWebView
            {
                self.active_engine = BrowserEngineKind::WkWebView;
                self.sync_cef_visibility(cx);
            }
            if self.active_engine == BrowserEngineKind::CefEngine {
                self.sync_cef_visibility(cx);
                let had_live_cef = self.tab_cef_ids.contains_key(tab_id);
                let tid = self.ensure_cef_tab_for_key(tab_id, &tab.url, cx);
                let tab_host = self.cef_host_for_tab(tab_id);
                if had_live_cef {
                    if let Some(ref surface) = self.cef_surface {
                        surface.update(cx, |s, scx| {
                            s.sync_latest_frame(scx);
                        });
                    }
                    if let Some(ct) = tab_host.tab(tid) {
                        if !ct.url.is_empty() && !ct.url.eq_ignore_ascii_case("about:blank") {
                            self.current_url = ct.url.clone();
                            self.url_input = ct.url;
                        }
                        if !ct.title.is_empty() {
                            self.page_title = ct.title;
                        }
                        self.can_go_back = ct.can_go_back;
                        self.can_go_forward = ct.can_go_forward;
                        self.is_loading = ct.loading;
                    }
                } else if !already_active && !tab.url.is_empty() {
                    self.navigate(&tab.url, cx);
                }
            } else if self.active_engine == BrowserEngineKind::WkWebView
                && cfg!(target_os = "macos")
                && !Self::is_headless_or_offline_env()
            {
                #[cfg(target_os = "macos")]
                {
                    for (k, wv) in self.wkwebviews.iter_mut() {
                        if k != tab_id && !self.floating_visible_tab_ids.contains(k) {
                            wv.set_allow_first_responder(false);
                            wv.set_hidden(true);
                        }
                    }
                    let existing_backend: Option<Arc<dyn BrowserSessionBackend>> =
                        if let Some(wv) = self.wkwebviews.get(tab_id) {
                            let cur = wv.current_url();
                            if !cur.trim().is_empty() && !cur.eq_ignore_ascii_case("about:blank") {
                                self.current_url = cur.clone();
                                self.url_input = cur;
                            }
                            let title = wv.page_title();
                            if !title.trim().is_empty() {
                                self.page_title = title;
                            }
                            self.can_go_back = wv.can_go_back();
                            self.can_go_forward = wv.can_go_forward();
                            self.is_loading = wv.is_loading();
                            Some(wv.backend() as Arc<dyn BrowserSessionBackend>)
                        } else {
                            if !tab.url.trim().is_empty() {
                                self.wkwebview_pending_urls
                                    .insert(tab_id.to_string(), tab.url.clone());
                            }
                            None
                        };
                    if let Some(backend) = existing_backend {
                        self.register_current_backend_with_registry(backend, cx);
                    }
                }
            } else if !already_active && !tab.url.is_empty() {
                self.navigate(&tab.url, cx);
            }
        }
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
        true
    }

    /// Activates (or attaches) the specific browser tab watched by a background watch task
    /// (matching by `session_id` first, then `url_hint`), so clicking a Browser task jumps
    /// straight to the exact live tab.
    pub fn activate_tab_for_watch(
        &mut self,
        session_id: Option<&str>,
        url_hint: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            if self.session.tab_by_id(sid).is_some() {
                return self.activate_tab(sid, cx);
            }
            if let Some(live_sess) = self.session_registry.get_session(sid) {
                let backend = live_sess.backend();
                let mode = live_sess.control_mode();
                self.attach_live_bot_session(
                    sid.to_string(),
                    backend,
                    live_sess,
                    url_hint.map(str::to_string),
                    None,
                    None,
                    Some(mode),
                    cx,
                );
                return true;
            }
        }
        if let Some(target_url) = url_hint.map(str::trim).filter(|u| !u.is_empty()) {
            if let Some(matched_id) = self
                .session
                .tabs
                .iter()
                .find(|t| {
                    t.url.eq_ignore_ascii_case(target_url)
                        || t.url.contains(target_url)
                        || target_url.contains(&t.url)
                })
                .map(|t| t.id.clone())
            {
                return self.activate_tab(&matched_id, cx);
            }
            if target_url.starts_with("http://") || target_url.starts_with("https://") {
                return self
                    .open_new_tab(Some(target_url), None, false, None, cx)
                    .is_ok();
            }
        }
        false
    }

    pub fn duplicate_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        self.close_all_browser_popovers();
        if let Ok(new_id) = self.session.duplicate_tab(tab_id) {
            let _ = self.activate_tab(&new_id, cx);
        }
    }

    pub fn move_tab(&mut self, tab_id: &str, to_index: usize, cx: &mut Context<Self>) {
        if self.session.move_tab(tab_id, to_index) {
            cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            cx.notify();
        }
    }

    pub fn close_tabs(&mut self, tab_ids: &[String], cx: &mut Context<Self>) -> usize {
        self.close_all_browser_popovers();
        let prev_active = self.session.active_tab_id.clone();
        // Drop GPU images and close CEF / macOS WKWebView instances for closing tabs
        let mut closing_previews = Vec::new();
        for id in tab_ids {
            let closing_profile = self.tab_profile_id(id);
            if let Some(cef_tid) = self.tab_cef_ids.remove(id) {
                let host = self
                    .tab_cef_hosts
                    .remove(id)
                    .unwrap_or_else(|| Arc::clone(&self.cef_host));
                host.set_tab_ui_attached(cef_tid, false);
                host.close_tab(cef_tid);
            } else {
                self.tab_cef_hosts.remove(id);
            }
            if Self::is_fingerprint_profile_id(&closing_profile) {
                if let Some(ref pool) = self.cef_host_pool {
                    pool.schedule_idle_shutdown_if_empty(&closing_profile);
                }
            }
            #[cfg(target_os = "macos")]
            {
                if let Some(mut wv) = self.wkwebviews.remove(id) {
                    wv.destroy();
                }
                self.wkwebview_listeners.remove(id);
                self.wkwebview_pending_urls.remove(id);
                self.wkwebview_last_warm_snap_attempt.remove(id);
            }
            self.wkwebview_zooms.remove(id);
            self.wkwebview_passkey_refused.remove(id);
            self.wkwebview_latest_download.remove(id);
            self.tab_wkwebview_override.remove(id);
            self.tab_auto_wkwebview_attempted.remove(id);
            self.session_registry.unregister_backend(id);
            if let Some(ref orch) = self.orchestrator {
                orch.unbind_session_profile(id);
            }
            self.agent_overlay.clear_session(id);
            if let Some(tab) = self.session.tab_by_id_mut(id) {
                if let Some(img) = tab.preview.image.take() {
                    closing_previews.push(img);
                }
            }
        }
        crate::ui::drop_exclusive_images_app(cx, closing_previews);
        let closed = self.session.close_tabs(tab_ids);
        let open_ids: Vec<String> = self.session.tabs.iter().map(|t| t.id.clone()).collect();
        self.task_spaces
            .sync_with_open_tabs(&open_ids, self.session.active_tab_id.as_deref());
        if closed == 0 {
            return 0;
        }
        if self.session.tabs.is_empty() {
            self.event_listener_generation = self.event_listener_generation.wrapping_add(1);
            self.automation_session = None;
            self.control_mode = BrowserControlMode::Idle;
            self.current_url.clear();
            self.url_input.clear();
            self.page_title.clear();
            self.can_go_back = false;
            self.can_go_forward = false;
            self.is_loading = false;
            self.set_native_webview_hidden(true);
            self.sync_cdp_surface_interactivity(cx);
            cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                kind: BrowserDataMutationKind::Tabs,
            });
            cx.emit(BrowserWorkspaceEvent::BackToChat {
                open_browser_side_panel: true,
            });
            cx.notify();
            return closed;
        }
        if self.session.active_tab_id != prev_active {
            if let Some(next_id) = self.session.active_tab_id.clone() {
                cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                    kind: BrowserDataMutationKind::Tabs,
                });
                let _ = self.activate_tab(&next_id, cx);
                return closed;
            }
        }
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
            kind: BrowserDataMutationKind::Tabs,
        });
        cx.notify();
        closed
    }

    pub fn close_tabs_left(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let Some(idx) = self.session.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        let ids: Vec<String> = self.session.tabs[..idx]
            .iter()
            .map(|t| t.id.clone())
            .collect();
        self.close_tabs(&ids, cx);
    }

    pub fn close_tabs_right(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let Some(idx) = self.session.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        let ids: Vec<String> = self.session.tabs[idx + 1..]
            .iter()
            .map(|t| t.id.clone())
            .collect();
        self.close_tabs(&ids, cx);
    }

    pub fn close_other_tabs(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .session
            .tabs
            .iter()
            .filter(|t| t.id != tab_id)
            .map(|t| t.id.clone())
            .collect();
        self.close_tabs(&ids, cx);
    }

    pub fn reopen_closed_tab(&mut self, cx: &mut Context<Self>) {
        self.close_all_browser_popovers();
        let owner = Some(self.dock.active_agent.agent_id.clone());
        let profile = self.active_profile_id.clone();
        if let Ok(Some(tab_id)) = self.session.reopen_closed_tab(owner, None, &profile) {
            let _ = self.activate_tab(&tab_id, cx);
        }
    }

    /// Captures a sanitized persistence snapshot of user-owned browser tabs and UI state,
    /// excluding transient agent-owned automation tabs (`TaskTabOrigin::Agent`).
    pub fn capture_persisted_session_tabs(
        &self,
    ) -> crate::views::app_shell::tab_session_store::PersistedBrowserSession {
        use crate::views::app_shell::tab_session_store::{
            PersistedBrowserSession, PersistedBrowserTab, PersistedClosedBrowserTab,
            is_safe_http_url, is_safe_persisted_browser_url,
        };
        use crate::views::browser::task_spaces::{TaskTabOrigin, USER_TASK_SPACE_ID};

        let tabs: Vec<PersistedBrowserTab> = self
            .session
            .tabs
            .iter()
            .filter(|tab| {
                self.task_spaces.tab_origin(&tab.id) != TaskTabOrigin::Agent
                    && is_safe_persisted_browser_url(&tab.url)
            })
            .map(|tab| PersistedBrowserTab {
                id: tab.id.clone(),
                title: tab.title.clone(),
                url: tab.url.clone(),
                nav_history: tab.nav_history.clone(),
                nav_index: tab.nav_index,
                profile_id: tab.profile_id.clone(),
                profile_hue: tab.profile_hue,
            })
            .collect();

        let captured_ids: std::collections::HashSet<&str> =
            tabs.iter().map(|t| t.id.as_str()).collect();
        let active_tab_id = self
            .session
            .active_tab_id
            .as_deref()
            .filter(|id| captured_ids.contains(*id))
            .map(ToString::to_string)
            .or_else(|| tabs.first().map(|t| t.id.clone()));

        let closed_tabs: Vec<PersistedClosedBrowserTab> = self
            .session
            .closed_tabs
            .iter()
            .filter(|ct| is_safe_http_url(&ct.url))
            .map(|ct| PersistedClosedBrowserTab {
                title: ct.title.clone(),
                url: ct.url.clone(),
                index: ct.index,
                profile_id: None,
                profile_hue: None,
            })
            .collect();

        let user_task_space_tab_ids: Vec<String> = self
            .task_spaces
            .space_by_id(USER_TASK_SPACE_ID)
            .map(|space| {
                space
                    .tab_ids
                    .iter()
                    .filter(|id| captured_ids.contains(id.as_str()))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let inspector_tab = Some(
            match self.inspector_tab {
                BrowserInspectorTab::Copilot => "copilot",
                BrowserInspectorTab::Recorder => "recorder",
                BrowserInspectorTab::Session => "session",
                BrowserInspectorTab::Store => "store",
                BrowserInspectorTab::Design => "design",
            }
            .to_string(),
        );

        let mut snapshot = PersistedBrowserSession {
            tabs,
            active_tab_id,
            next_tab_seq: self.session.next_tab_seq,
            closed_tabs,
            page_tabs_shown: self.session.page_tabs_shown,
            inspector_open: self.inspector_open,
            inspector_tab,
            user_task_space_tab_ids,
        };
        snapshot.sanitize();
        snapshot
    }

    /// Replaces `self.session` with sanitized persisted browser tabs using lazy native view
    /// hydration (`wkwebview_pending_urls` on macOS; no eager spawning for background tabs)
    /// and registers restored tabs into `我的空间` without restoring stale agent task spaces.
    /// Does not emit `BrowserWorkspaceEvent::TabsUpdated`.
    pub fn restore_persisted_session_tabs(
        &mut self,
        persisted: &crate::views::app_shell::tab_session_store::PersistedBrowserSession,
        cx: &mut Context<Self>,
    ) {
        use crate::views::app_shell::tab_session_store::parse_numeric_tab_seq;
        use crate::views::browser::openbot_session::{BROWSER_CLOSED_LIMIT, ClosedBrowserTab};

        let mut clean = persisted.clone();
        clean.sanitize();

        self.close_all_browser_popovers();
        self.event_listener_generation = self.event_listener_generation.wrapping_add(1);
        self.automation_session = None;
        self.control_mode = BrowserControlMode::Idle;
        self.active_backend = None;
        self.floating_visible_tab_ids.clear();

        let old_cef_hosts = std::mem::take(&mut self.tab_cef_hosts);
        for (id, cef_tid) in std::mem::take(&mut self.tab_cef_ids) {
            let host = old_cef_hosts
                .get(&id)
                .cloned()
                .unwrap_or_else(|| Arc::clone(&self.cef_host));
            host.set_tab_ui_attached(cef_tid, false);
            host.close_tab(cef_tid);
        }
        #[cfg(target_os = "macos")]
        {
            for (tab_key, mut wv) in std::mem::take(&mut self.wkwebviews) {
                wv.destroy();
                self.session_registry.unregister_backend(&tab_key);
            }
            self.wkwebview_listeners.clear();
            self.wkwebview_pending_urls.clear();
            self.wkwebview_last_warm_snap_attempt.clear();
        }
        let mut old_previews = Vec::new();
        for old_tab in &mut self.session.tabs {
            self.session_registry.unregister_backend(&old_tab.id);
            self.agent_overlay.clear_session(&old_tab.id);
            if let Some(img) = old_tab.preview.image.take() {
                old_previews.push(img);
            }
        }
        if !old_previews.is_empty() {
            crate::ui::drop_exclusive_images_app(cx, old_previews);
        }
        self.wkwebview_zooms.clear();

        let mut next_session = OpenBotBrowserSession::new_empty();
        let mut max_seq: u64 = 0;
        for pt in &clean.tabs {
            let profile = if pt.profile_id.trim().is_empty() {
                "default"
            } else {
                pt.profile_id.as_str()
            };
            let mut entry =
                BrowserTabEntry::new(pt.id.clone(), pt.url.clone(), None, None, profile);
            if !pt.title.trim().is_empty() {
                entry.title = pt.title.clone();
            }
            entry.profile_hue = pt.profile_hue;
            if !pt.nav_history.is_empty() {
                entry.nav_history = pt.nav_history.clone();
                entry.nav_index = pt.nav_index.min(entry.nav_history.len().saturating_sub(1));
                entry.can_go_back = entry.nav_index > 0;
                entry.can_go_forward = entry.nav_index + 1 < entry.nav_history.len();
            }
            if let Some(seq) = parse_numeric_tab_seq(&entry.id) {
                max_seq = max_seq.max(seq);
            }
            next_session.noticed_tab_ids.insert(entry.id.clone());
            next_session.tabs.push(entry);
        }
        next_session.next_tab_seq = clean.next_tab_seq.max(max_seq.saturating_add(1)).max(1);
        next_session.active_tab_id = clean
            .active_tab_id
            .clone()
            .filter(|aid| next_session.tabs.iter().any(|t| t.id == *aid))
            .or_else(|| next_session.tabs.first().map(|t| t.id.clone()));
        next_session.closed_tabs = clean
            .closed_tabs
            .iter()
            .take(BROWSER_CLOSED_LIMIT)
            .map(|ct| ClosedBrowserTab {
                url: ct.url.clone(),
                title: ct.title.clone(),
                index: ct.index,
            })
            .collect();
        next_session.page_tabs_shown = clean.page_tabs_shown;
        self.session = next_session;

        self.inspector_open = clean.inspector_open;
        if let Some(tab) = clean.inspector_tab.as_deref().and_then(|raw| match raw {
            "copilot" => Some(BrowserInspectorTab::Copilot),
            "recorder" => Some(BrowserInspectorTab::Recorder),
            "session" => Some(BrowserInspectorTab::Session),
            "store" => Some(BrowserInspectorTab::Store),
            "design" => Some(BrowserInspectorTab::Design),
            _ => None,
        }) {
            self.inspector_tab = tab;
        }

        let mut next_spaces = TaskSpacesState::new(None);
        let mut registered = std::collections::HashSet::new();
        for tid in &clean.user_task_space_tab_ids {
            if self.session.tab_by_id(tid).is_some() && registered.insert(tid.clone()) {
                next_spaces.register_user_tab(tid, true);
            }
        }
        for tab in &self.session.tabs {
            if registered.insert(tab.id.clone()) {
                next_spaces.register_user_tab(&tab.id, true);
            }
        }
        if let Some(ref active_id) = self.session.active_tab_id {
            next_spaces.select_tab(active_id);
        }
        self.task_spaces = next_spaces;

        #[cfg(target_os = "macos")]
        {
            for tab in &self.session.tabs {
                if !tab.url.trim().is_empty() && !Self::is_fingerprint_profile_id(&tab.profile_id) {
                    self.wkwebview_pending_urls
                        .insert(tab.id.clone(), tab.url.clone());
                }
            }
        }

        if let Some(active) = self.session.active_tab().cloned() {
            self.active_session_id = active.id.clone();
            let active_profile = if active.profile_id.trim().is_empty() {
                "default".to_string()
            } else {
                active.profile_id.clone()
            };
            self.active_profile_id = active_profile.clone();
            self.fingerprint.active_profile_id = active_profile.clone();
            self.url_input = active.url.clone();
            self.current_url = active.url.clone();
            self.page_title = active.title.clone();
            self.can_go_back = active.can_go_back;
            self.can_go_forward = active.can_go_forward;
            self.is_loading = false;
            if Self::is_fingerprint_profile_id(&active_profile) && self.cef_host.is_installed() {
                self.active_engine = BrowserEngineKind::CefEngine;
            }
            if self.active_engine == BrowserEngineKind::CefEngine {
                let _ = self.ensure_cef_tab_for_key(&active.id, &active.url, cx);
                let active_host = self.cef_host_for_tab(&active.id);
                if !Self::is_headless_or_offline_env()
                    && active_host.is_installed()
                    && !active_host.is_connected()
                {
                    active_host.connect_async();
                }
            }
        } else {
            self.active_session_id = DEFAULT_BROWSER_SESSION_ID.to_string();
            self.url_input.clear();
            self.current_url.clear();
            self.page_title.clear();
            self.can_go_back = false;
            self.can_go_forward = false;
            self.is_loading = false;
        }

        if !self.is_wkwebview_surface_visible() {
            self.set_native_webview_hidden(true);
        }
        self.sync_cef_visibility(cx);
        self.sync_cdp_surface_interactivity(cx);
        cx.notify();
    }

    /// Dispatches OpenBot's `BrowserViewCommand` keyboard shortcuts (`browser-view-shortcuts.ts`).
    pub fn handle_browser_view_command(
        &mut self,
        cmd: BrowserViewCommand,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        match cmd {
            BrowserViewCommand::Select(offset) => {
                if let Some(id) = self.session.select_offset(offset) {
                    let _ = self.activate_tab(&id, cx);
                }
                true
            }
            BrowserViewCommand::SelectIndex(target) => {
                if let Some(id) = self.session.select_index(target) {
                    let _ = self.activate_tab(&id, cx);
                }
                true
            }
            BrowserViewCommand::Move(offset) => {
                if self.session.move_active_tab(offset) {
                    cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                    cx.notify();
                }
                true
            }
            BrowserViewCommand::NewTab => {
                let _ = self.open_new_tab(None, None, true, window, cx);
                true
            }
            BrowserViewCommand::Reopen => {
                self.reopen_closed_tab(cx);
                true
            }
            BrowserViewCommand::Close => {
                if let Some(id) = self.session.active_tab_id.clone() {
                    self.close_tabs(&[id], cx);
                }
                true
            }
            BrowserViewCommand::FocusAddress => {
                self.address_suggestions_open = true;
                self.address_suggestion_active_idx = None;
                self.set_active_input(ActiveBrowserInput::AddressBar, window, cx);
                crate::components::ui::unified_input_select_all(
                    cx,
                    crate::components::ui::ImeAnchorKey::BrowserInput,
                    &self.url_input,
                );
                true
            }
            BrowserViewCommand::Reload => {
                self.reload(cx);
                true
            }
            BrowserViewCommand::Back => {
                self.go_back(cx);
                true
            }
            BrowserViewCommand::Forward => {
                self.go_forward(cx);
                true
            }
        }
    }

    /// Captures a fresh preview thumbnail, releases user takeover if held (`browser-store.ts` lines 723-733),
    /// and notifies `AppShell` to return to Chat.
    pub fn request_back_to_chat(&mut self, open_browser_side_panel: bool, cx: &mut Context<Self>) {
        self.close_all_browser_popovers();
        self.capture_active_tab_preview(cx);
        if matches!(self.control_mode(), BrowserControlMode::UserTakeover { .. }) {
            self.user_resume_ai(cx);
        }
        cx.emit(BrowserWorkspaceEvent::BackToChat {
            open_browser_side_panel,
        });
        cx.notify();
    }

    /// Synchronizes active Chat / Bot state into the floating `BrowserDock` pill.
    pub fn sync_dock_agent_context(
        &mut self,
        owner: BrowserTabOwner,
        working: bool,
        activity_label: Option<String>,
        latest_reply: Option<(String, String, bool)>,
        queued: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        self.dock.active_agent = owner;
        self.dock.working = working;
        self.dock.activity_label = activity_label;
        self.dock.queued_messages = queued;
        if let Some((reply_id, body, is_q)) = latest_reply {
            let same_id = self
                .dock
                .latest_reply
                .as_ref()
                .is_some_and(|(existing_id, _, _, _)| existing_id == &reply_id);
            if !same_id {
                self.dock.latest_reply = Some((reply_id, body, is_q, Self::now_epoch_ms()));
            }
        }
        self.reconcile_dock_auto_tuck();
        cx.notify();
    }

    pub fn reconcile_dock_auto_tuck(&mut self) {
        let is_zh = self.language_id.starts_with("zh");
        let mode = self.control_mode();
        let island = self.dock.resolve_island(&mode, Self::now_epoch_ms(), is_zh);
        self.dock.reconcile_auto_tuck(island.as_ref());
    }

    pub fn remove_dock_picked_element(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(removed) = self.dock.remove_picked_element(idx) {
            self.cef_host.highlight_node(removed.element.tab_id, None);
            cx.notify();
        }
    }

    pub fn clear_dock_picked_elements(&mut self, cx: &mut Context<Self>) {
        let removed = self.dock.clear_picked_elements();
        if removed.is_empty() {
            return;
        }
        let mut cleared_tabs = std::collections::HashSet::new();
        for item in removed {
            if cleared_tabs.insert(item.element.tab_id) {
                self.cef_host.highlight_node(item.element.tab_id, None);
            }
        }
        cx.notify();
    }

    pub fn submit_dock_message(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let Some((text, agent_context)) = crate::views::browser::build_dock_submission(
            &self.dock.draft,
            &self.dock.picked_elements,
            is_zh,
        ) else {
            return;
        };
        self.dock.draft.clear();
        crate::components::ui::unified_input_force_reset(
            cx,
            crate::components::ui::ImeAnchorKey::BrowserInput,
        );
        self.dock_scroll_handle.set_offset(point(px(0.0), px(0.0)));
        let cleared = self.dock.clear_picked_elements();
        let mut cleared_tabs = std::collections::HashSet::new();
        for item in cleared {
            if cleared_tabs.insert(item.element.tab_id) {
                self.cef_host.highlight_node(item.element.tab_id, None);
            }
        }
        cx.emit(BrowserWorkspaceEvent::SendDockMessage {
            text,
            agent_context,
        });
        cx.notify();
    }

    pub fn toggle_dock_tucked(&mut self, cx: &mut Context<Self>) {
        self.dock.tucked = !self.dock.tucked;
        self.dock.folded_for_takeover = false;
        if self.dock.tucked {
            if self.active_input == ActiveBrowserInput::BrowserDockInput {
                self.set_active_input(ActiveBrowserInput::None, None, cx);
            }
        } else {
            self.set_active_input(ActiveBrowserInput::BrowserDockInput, None, cx);
        }
        cx.notify();
    }

    pub fn open_teach_bar(&mut self, cx: &mut Context<Self>) {
        self.page_menu_open = false;
        if !self.teach.is_active() {
            self.teach = BrowserTeachUiState::Ready;
        }
        cx.notify();
    }

    pub fn start_teach_recording(&mut self, cx: &mut Context<Self>) {
        self.teach = BrowserTeachUiState::Recording {
            started_at_ms: Self::now_epoch_ms(),
            step_count: 0,
        };
        if !self.recorder.is_dom_recording {
            self.toggle_dom_recording(cx);
        } else if let Some(tab) = self.session.active_tab_mut() {
            tab.recording = true;
        }
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
    }

    pub fn save_teach_recording(&mut self, cx: &mut Context<Self>) {
        if self.recorder.is_dom_recording {
            self.toggle_dom_recording(cx);
        }
        self.teach = BrowserTeachUiState::Inactive;
        let is_zh = self.language_id.starts_with("zh");
        let steps: Vec<String> = self
            .automation_session
            .as_ref()
            .map(|s| {
                s.current_trace()
                    .actions
                    .iter()
                    .map(|a| format!("{a:?}"))
                    .collect()
            })
            .unwrap_or_default();
        let prompt = format_teach_message_for_chat(&steps, is_zh);
        cx.emit(BrowserWorkspaceEvent::SendTeachMessage { text: prompt });
        cx.notify();
    }

    pub fn discard_teach_recording(&mut self, cx: &mut Context<Self>) {
        if self.recorder.is_dom_recording {
            self.toggle_dom_recording(cx);
        }
        self.teach = BrowserTeachUiState::Inactive;
        cx.notify();
    }

    pub fn trigger_copilot_prompt(&mut self, cx: &mut Context<Self>) {
        let prompt = self.recorder.copilot_prompt_draft.trim().to_string();
        if prompt.is_empty() || self.recorder.copilot_running {
            return;
        }
        let Some(host) = self.effective_local_fabushi() else {
            self.recorder.push_log(
                BrowserLogLevel::Warning,
                "Copilot unavailable",
                "Local Fabushi agent host is not attached yet.",
                None,
            );
            cx.notify();
            return;
        };
        self.recorder.copilot_running = true;
        self.recorder.copilot_last_reply = None;
        let sid = self.active_session_id.clone();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let mut req = HermesTurnRequest::new(prompt);
                req.session_id = Some(sid);
                req.adaptive_toolsets = Some(vec![ToolsetId::Browser]);
                host.core_engine()
                    .run_turn(req)
                    .await
                    .map(|r| r.response_text)
                    .map_err(|e| e.to_string())
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                this.recorder.copilot_running = false;
                match res {
                    Ok(Ok(reply)) => {
                        this.recorder.copilot_last_reply = Some(reply);
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.recorder.push_log(
                            BrowserLogLevel::Error,
                            "Copilot run failed",
                            err.clone(),
                            None,
                        );
                        this.last_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    #[cfg(target_os = "macos")]
    fn flush_pending_dom_fill(&mut self) {
        if let Some(ev) = self.pending_dom_fill.take() {
            if let Some(ref session) = self.automation_session {
                let val = ev.value.unwrap_or_default();
                session.record_fill(
                    Some(ev.page_url),
                    ev.locator,
                    &val,
                    ev.is_sensitive,
                    None,
                    None,
                    0,
                );
                self.recorder.recorded_dom_count = self.recorder.recorded_dom_count.saturating_add(1);
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn flush_pending_dom_fill(&mut self) {}

    pub fn distill_from_form(&mut self, cx: &mut Context<Self>) -> Result<AutomationScriptApp, String> {
        let name = self.recorder.distill_name_draft.clone();
        let desc = self.recorder.distill_description_draft.clone();
        let cat = self.recorder.distill_category_draft.clone();
        self.distill_last_trace(&name, &desc, &cat, cx)
    }

    pub fn distill_last_trace(
        &mut self,
        name: &str,
        description: &str,
        category: &str,
        cx: &mut Context<Self>,
    ) -> Result<AutomationScriptApp, String> {
        self.flush_pending_dom_fill();
        let version = if self.recorder.distill_version_draft.trim().is_empty() {
            "1.0.0".to_string()
        } else {
            self.recorder.distill_version_draft.trim().to_string()
        };
        let meta = ScriptAppMetadata {
            name: if name.trim().is_empty() {
                "Recorded Browser Script".to_string()
            } else {
                name.trim().to_string()
            },
            version,
            description: description.trim().to_string(),
            category: if category.trim().is_empty() {
                "general".to_string()
            } else {
                category.trim().to_string()
            },
            ..Default::default()
        };
        let res = self
            .session_registry
            .distill_script(&self.active_session_id, meta)
            .map_err(|e| e.to_string());
        match res {
            Ok(app) => {
                self.recorder.upsert_script(app.clone());
                self.store.selected_draft_app = Some(app.clone());
                cx.notify();
                Ok(app)
            }
            Err(err) => {
                self.recorder.distill_error = Some(err.clone());
                cx.notify();
                Err(err)
            }
        }
    }

    pub fn collect_replay_params_for(&self, app: &AutomationScriptApp) -> BTreeMap<String, String> {
        let mut params = BTreeMap::new();
        for p in &app.parameters {
            if !p.is_secret {
                if let Some(v) = self.recorder.param_inputs.get(&p.name) {
                    if !v.is_empty() {
                        params.insert(p.name.clone(), v.clone());
                        continue;
                    }
                }
                if let Some(ref def) = p.default_value {
                    params.insert(p.name.clone(), def.clone());
                }
            }
        }
        params
    }

    fn resolve_vault_resolver(&self) -> Option<Arc<dyn VaultSecretResolver>> {
        if let Some(ref orch) = self.orchestrator {
            return Some(Arc::new(CredentialVaultSecretResolver::new(Arc::clone(
                orch.vault(),
            ))));
        }
        if let Some(ref key) = self.unlocked_vault_key {
            let db_path = self.data_dir.join("vault.db");
            if let Ok(vault) = CredentialVault::open(db_path, key.as_ref()) {
                return Some(Arc::new(CredentialVaultSecretResolver::new(Arc::new(
                    vault,
                ))));
            }
        }
        None
    }

    fn ensure_automation_session_listener(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.session_registry.get_session(&self.active_session_id) {
            let needs_attach = self
                .automation_session
                .as_ref()
                .is_none_or(|existing| !Arc::ptr_eq(existing, &session));
            if needs_attach {
                self.control_mode = session.control_mode();
                self.automation_session = Some(Arc::clone(&session));
                self.start_automation_event_listener(session, cx);
            }
        }
    }

    pub fn replay_script_app(
        &mut self,
        app: AutomationScriptApp,
        params: BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        self.recorder.is_replaying = true;
        self.recorder.replay_error = None;
        self.ensure_automation_session_listener(cx);
        let registry = Arc::clone(&self.session_registry);
        let sid = self.active_session_id.clone();
        let resolver = self.resolve_vault_resolver();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());

        cx.spawn(async move |weak: WeakEntity<Self>, app_cx: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                registry
                    .replay_script(&sid, &app, &params, resolver.as_deref())
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;

            let _ = weak.update(app_cx, |this, cx| {
                this.recorder.is_replaying = false;
                this.ensure_automation_session_listener(cx);
                match res {
                    Ok(Ok(report)) => {
                        if let Some(ref u) = report.final_url {
                            if !this.cdp_nav_in_flight && this.pending_cdp_nav.is_none() {
                                this.current_url = u.clone();
                                if this.active_input != ActiveBrowserInput::AddressBar {
                                    this.url_input = u.clone();
                                }
                            }
                        }
                        if report.success {
                            this.recorder.replay_error = None;
                        } else {
                            this.recorder.replay_error = Some(
                                report
                                    .error
                                    .clone()
                                    .unwrap_or_else(|| "Script replay failed".to_string()),
                            );
                        }
                        this.recorder.push_log(
                            if report.success {
                                BrowserLogLevel::Success
                            } else {
                                BrowserLogLevel::Error
                            },
                            format!("Replay {} (used_llm={})", report.app_id, report.used_llm),
                            format!(
                                "{} steps · {} ms",
                                report.steps_executed, report.total_duration_ms
                            ),
                            Some(report.total_duration_ms),
                        );
                        this.recorder.last_replay_report = Some(report);
                        if this.active_engine == BrowserEngineKind::RustCdp {
                            if let Some(ref surface) = this.cdp_surface {
                                if this.cdp_nav_in_flight {
                                    this.pending_cdp_refresh = true;
                                }
                                surface.update(cx, |s, scx| s.refresh_frame(scx));
                            }
                        }
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.recorder.replay_error = Some(err.clone());
                        this.recorder.push_log(
                            BrowserLogLevel::Error,
                            "Script replay error",
                            err,
                            None,
                        );
                        if this.active_engine == BrowserEngineKind::RustCdp {
                            if let Some(ref surface) = this.cdp_surface {
                                if this.cdp_nav_in_flight {
                                    this.pending_cdp_refresh = true;
                                }
                                surface.update(cx, |s, scx| s.refresh_frame(scx));
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn switch_profile(&mut self, profile_id: String, cx: &mut Context<Self>) {
        let trimmed = profile_id.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        self.active_profile_id = trimmed.clone();
        self.recorder.profile_draft = trimmed.clone();
        if !self.recorder.available_profiles.contains(&trimmed) {
            self.recorder.available_profiles.push(trimmed.clone());
        }
        #[cfg(target_os = "macos")]
        if self.active_engine == BrowserEngineKind::WkWebView && !Self::is_headless_or_offline_env()
        {
            for (tab_key, mut old_wv) in std::mem::take(&mut self.wkwebviews) {
                old_wv.destroy();
                self.session_registry.unregister_backend(&tab_key);
            }
            self.wkwebview_listeners.clear();
            self.wkwebview_pending_urls.clear();
            self.wkwebview_last_warm_snap_attempt.clear();
            self.active_backend = None;
            if !self.current_url.is_empty() {
                let active_key = self.active_wkwebview_tab_key();
                self.wkwebview_pending_urls
                    .insert(active_key, self.current_url.clone());
            }
            self.pending_profile_cookie_restore = true;
            cx.notify();
            return;
        }
        self.restore_active_profile_cookies(cx);
        cx.notify();
    }

    pub fn save_active_profile_cookies(&mut self, cx: &mut Context<Self>) {
        let Some(backend) = self.active_backend.clone() else {
            self.recorder.cookie_status_message = None;
            self.recorder.cookie_error_message = Some("No active browser backend".to_string());
            cx.notify();
            return;
        };
        let profile = self.active_profile_id.clone();
        let data_dir = self.data_dir.clone();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let cookies = backend.export_cookies(None).await.map_err(|e| e.to_string())?;
                let count = cookies.len();
                let store = BrowserProfileStore::new(&data_dir);
                store
                    .save_cookies(&profile, None, &cookies)
                    .map_err(|e| e.to_string())?;
                Ok::<usize, String>(count)
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(Ok(count)) => {
                        this.recorder.last_persisted_cookie_count = count;
                        this.recorder.cookie_error_message = None;
                        this.recorder.cookie_status_message = Some(format!(
                            "Saved {count} cookies to profile '{}'",
                            this.active_profile_id
                        ));
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.recorder.cookie_status_message = None;
                        this.recorder.cookie_error_message = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn restore_active_profile_cookies(&mut self, cx: &mut Context<Self>) {
        let Some(backend) = self.active_backend.clone() else {
            return;
        };
        let profile = self.active_profile_id.clone();
        let data_dir = self.data_dir.clone();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let store = BrowserProfileStore::new(&data_dir);
                let cookies = store
                    .load_active_cookies(&profile, None, Utc::now().timestamp())
                    .map_err(|e| e.to_string())?;
                if cookies.is_empty() {
                    return Ok::<usize, String>(0);
                }
                backend
                    .import_cookies(&cookies)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(Ok(count)) => {
                        this.recorder.last_imported_cookie_count = count;
                        this.recorder.cookie_error_message = None;
                        if count > 0 {
                            this.recorder.cookie_status_message = Some(format!(
                                "Restored {count} cookies for profile '{}'",
                                this.active_profile_id
                            ));
                        }
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.recorder.cookie_status_message = None;
                        this.recorder.cookie_error_message = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn backup_profile_to_vault(&mut self, cx: &mut Context<Self>) {
        let profile = self.active_profile_id.clone();
        let data_dir = self.data_dir.clone();
        let orch = self.orchestrator.clone();
        let unlocked_key = self.unlocked_vault_key.clone();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                tokio::task::spawn_blocking(move || {
                    let store = BrowserProfileStore::new(&data_dir);
                    if let Some(orch) = orch {
                        store
                            .backup_to_credential_vault(
                                orch.vault(),
                                &profile,
                                None,
                                MAX_VAULT_COOKIE_BUNDLE_BYTES,
                            )
                            .map_err(|e| e.to_string())?;
                        return Ok::<String, String>(format!(
                            "Backed up profile '{profile}' into CredentialVault"
                        ));
                    }
                    if let Some(key) = unlocked_key {
                        let vault = CredentialVault::open(data_dir.join("vault.db"), key.as_ref())
                            .map_err(|e| e.to_string())?;
                        store
                            .backup_to_credential_vault(
                                &vault,
                                &profile,
                                None,
                                MAX_VAULT_COOKIE_BUNDLE_BYTES,
                            )
                            .map_err(|e| e.to_string())?;
                        return Ok(format!(
                            "Backed up profile '{profile}' into CredentialVault"
                        ));
                    }
                    Err("CredentialVault is locked or unavailable".to_string())
                })
                .await
                .map_err(|e| e.to_string())?
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(Ok(msg)) => {
                        this.recorder.cookie_error_message = None;
                        this.recorder.vault_sync_status = Some(msg);
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.recorder.cookie_status_message = None;
                        this.recorder.cookie_error_message = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn import_cookies_from_text_async(&mut self, raw_text: String, cx: &mut Context<Self>) {
        let Some(backend) = self.active_backend.clone() else {
            self.recorder.cookie_status_message = None;
            self.recorder.cookie_error_message = Some("No active browser backend".to_string());
            cx.notify();
            return;
        };
        let profile = self.active_profile_id.clone();
        let data_dir = self.data_dir.clone();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let cookies = import_cookies_from_text(&raw_text).map_err(|e| e.to_string())?;
                let imported = backend
                    .import_cookies(&cookies)
                    .await
                    .map_err(|e| e.to_string())?;
                let store = BrowserProfileStore::new(&data_dir);
                let total = store
                    .merge_cookies(&profile, None, &cookies)
                    .map_err(|e| e.to_string())?;
                Ok::<(usize, usize), String>((imported, total))
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(Ok((imported, total))) => {
                        this.recorder.last_imported_cookie_count = imported;
                        this.recorder.last_persisted_cookie_count = total;
                        this.recorder.cookie_error_message = None;
                        this.recorder.cookie_status_message = Some(format!(
                            "Imported {imported} cookies ({total} total in profile '{}')",
                            this.active_profile_id
                        ));
                        if imported > 0 {
                            cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                                kind: BrowserDataMutationKind::ImportedData,
                            });
                        }
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.recorder.cookie_status_message = None;
                        this.recorder.cookie_error_message = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn apply_chrome_probe_result(&mut self, probe: ChromeImportProbe, cx: &mut Context<Self>) {
        self.recorder.chrome_probe = ChromeProbeUiState::from(probe);
        cx.notify();
    }

    pub fn probe_local_chrome(&mut self, cx: &mut Context<Self>) {
        self.recorder.chrome_probe = ChromeProbeUiState::Probing;
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                tokio::task::spawn_blocking(probe_local_chrome_cookies)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(Ok(probe)) => this.apply_chrome_probe_result(probe, cx),
                    Ok(Err(err)) | Err(err) => {
                        this.recorder.cookie_error_message = Some(err);
                        this.recorder.chrome_probe = ChromeProbeUiState::NotFound;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Dismisses the macOS `WKWebView` Apple Passkey refusal banner for `tab_id`.
    pub fn dismiss_wkwebview_passkey_refused(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        if self.wkwebview_passkey_refused.remove(tab_id).is_some() {
            cx.notify();
        }
    }

    /// One-click sign-in import from local Chrome/Chromium cookies directly into the active
    /// browser engine (CEF profile or macOS `WKWebView` cookie store), triggered from the Apple
    /// Passkey handoff bar, followed by automatic reload.
    pub fn import_external_browser_sign_in_cookies(&mut self, cx: &mut Context<Self>) {
        let is_wkwebview = self.active_engine == BrowserEngineKind::WkWebView;
        let active_wk_backend = is_wkwebview
            .then(|| self.active_backend.clone())
            .flatten();
        let active_tab_key = self
            .session
            .active_tab_id
            .clone()
            .unwrap_or_else(|| self.active_session_id.clone());
        let cef_host = self.active_cef_host();
        let cef_host_done = Arc::clone(&cef_host);
        let active_tid = self.active_cef_tab_id();
        let opener_tid = active_tid.and_then(|tid| cef_host.tab(tid)?.opener_tab_id);
        let is_zh = self.language_id.starts_with("zh");
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        self.status_banner = Some(if is_zh {
            "正在从 Chrome 导入登录状态…".to_string()
        } else {
            "Importing sign-in cookies from Chrome…".to_string()
        });
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let report = tokio::task::spawn_blocking(|| {
                    let db_path = match probe_local_chrome_cookies() {
                        ChromeImportProbe::Available { path, .. } => path,
                        ChromeImportProbe::PermissionDeniedTcc { guidance, .. } => {
                            return Err(guidance);
                        }
                        ChromeImportProbe::NotFound => {
                            return Err(
                                "No local Chrome/Chromium cookie database found.".to_string(),
                            );
                        }
                    };
                    import_cookies_from_chrome_sqlite(
                        &db_path,
                        &SystemChromeKeyProvider,
                        &ChromeImportOptions::default(),
                    )
                    .map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| e.to_string())??;
                let cleaned_cookies: Vec<bot_browser::BrowserCookie> =
                    bot_browser::browser_sync::deduplicate_shadowing_cookies(
                        report
                            .cookies
                            .iter()
                            .filter(|c| {
                                !bot_browser::browser_sync::is_ephemeral_login_handshake_cookie(c)
                            })
                            .cloned()
                            .map(|mut c| {
                                bot_browser::browser_sync::normalize_cookie_scope(&mut c);
                                c
                            })
                            .collect(),
                    );
                if is_wkwebview {
                    let Some(wk_backend) = active_wk_backend else {
                        return Err(
                            "No active WKWebView session available to import cookies.".to_string(),
                        );
                    };
                    let imported = wk_backend
                        .import_cookies(&cleaned_cookies)
                        .await
                        .map_err(|e| e.to_string())?;
                    return Ok::<u32, String>(imported.min(u32::MAX as usize) as u32);
                }
                let wire_cookies =
                    bot_browser::browser_sync::browser_cookies_to_wire_cookies(&cleaned_cookies);
                let imported = cef_host
                    .import_profile_cookies_async(wire_cookies)
                    .await?;
                Ok::<u32, String>(imported)
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                let is_zh = this.language_id.starts_with("zh");
                match res {
                    Ok(Ok(count)) => {
                        if is_wkwebview {
                            this.wkwebview_passkey_refused.remove(&active_tab_key);
                        } else {
                            if let Some(tid) = active_tid {
                                cef_host_done.dismiss_passkey_refused(tid);
                            }
                            if let Some(oid) = opener_tid {
                                cef_host_done.reload(oid, false);
                            }
                        }
                        this.status_banner = Some(if is_zh {
                            format!("已导入 {count} 条登录 Cookie，正在刷新页面…")
                        } else {
                            format!("Imported {count} sign-in cookies; reloading…")
                        });
                        if count > 0 {
                            cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                                kind: BrowserDataMutationKind::ImportedData,
                            });
                        }
                        this.reload(cx);
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.status_banner = Some(if is_zh {
                            format!("导入登录状态失败：{err}")
                        } else {
                            format!("Sign-in import failed: {err}")
                        });
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn import_cookies_from_chrome_path(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(backend) = self.active_backend.clone() else {
            self.recorder.cookie_status_message = None;
            self.recorder.cookie_error_message = Some("No active browser backend".to_string());
            cx.notify();
            return;
        };
        let profile = self.active_profile_id.clone();
        let data_dir = self.data_dir.clone();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let db_path = PathBuf::from(&path);
                let report = tokio::task::spawn_blocking(move || {
                    import_cookies_from_chrome_sqlite(
                        &db_path,
                        &SystemChromeKeyProvider,
                        &ChromeImportOptions::default(),
                    )
                })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
                let imported = backend
                    .import_cookies(&report.cookies)
                    .await
                    .map_err(|e| e.to_string())?;
                let store = BrowserProfileStore::new(&data_dir);
                let total = store
                    .merge_cookies(&profile, None, &report.cookies)
                    .map_err(|e| e.to_string())?;
                Ok::<(usize, usize), String>((imported, total))
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(Ok((imported, total))) => {
                        this.recorder.last_imported_cookie_count = imported;
                        this.recorder.last_persisted_cookie_count = total;
                        this.recorder.cookie_error_message = None;
                        this.recorder.cookie_status_message = Some(format!(
                            "Imported {imported} Chrome cookies ({total} total in profile)"
                        ));
                        if imported > 0 {
                            cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                                kind: BrowserDataMutationKind::ImportedData,
                            });
                        }
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.recorder.cookie_status_message = None;
                        this.recorder.cookie_error_message = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn publish_script_app(&mut self, app: AutomationScriptApp, cx: &mut Context<Self>) {
        let changelog = Some(self.store.changelog_draft.clone());
        self.publish_script_app_with_changelog(app, changelog, cx);
    }

    pub fn publish_script_app_with_changelog(
        &mut self,
        app: AutomationScriptApp,
        changelog: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            self.store.publish_error = Some("Fabushi client is not attached".to_string());
            cx.notify();
            return;
        };
        let req = match StorePanelState::build_publish_request(&app, changelog) {
            Ok(r) => r,
            Err(err) => {
                self.store.publish_error = Some(err);
                self.store.publish_secret_rejected = false;
                self.store.publish_success = None;
                cx.notify();
                return;
            }
        };
        self.store.is_publishing = true;
        self.store.publish_error = None;
        self.store.publish_secret_rejected = false;
        self.store.publish_success = None;
        let http = client.http_client.clone();
        let tok_opt = client.token().filter(|t| !t.trim().is_empty());
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app_cx: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let tok = tok_opt.ok_or_else(|| {
                    HttpClientError::Unauthorized("No active session token".to_string())
                })?;
                http.publish_automation_app(&tok, &req).await
            })
            .await;
            if let Ok(Ok(ref detail)) = res {
                client
                    .local_store
                    .upsert_cached_automation_app(detail.clone());
            }
            let _ = weak.update(app_cx, |this, cx| {
                this.store.is_publishing = false;
                match res {
                    Ok(Ok(detail)) => {
                        this.store.publish_error = None;
                        this.store.publish_secret_rejected = false;
                        this.store.publish_success = Some(format!(
                            "Published {} v{} (id={})",
                            detail.name, detail.latest_version, detail.app_id
                        ));
                        this.search_store_apps(cx);
                    }
                    Ok(Err(http_err)) => {
                        let (is_secret, msg) = StorePanelState::format_publish_error(&http_err);
                        this.store.publish_secret_rejected = is_secret;
                        this.store.publish_error = Some(msg);
                    }
                    Err(task_err) => {
                        this.store.publish_error = Some(task_err);
                    }
                }
                cx.notify();
            });
            drop(client);
        })
        .detach();
        cx.notify();
    }

    pub fn search_store_apps(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.store.is_loading_catalog = true;
        self.store.store_error = None;
        let q = self.store.search_query_draft.trim().to_string();
        let cat = self.store.category_filter.clone();
        let http = client.http_client.clone();
        let tok = client.token();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let q_opt = (!q.is_empty()).then_some(q.as_str());
                let c_opt = cat.as_deref();
                http.search_automation_apps(tok.as_deref(), q_opt, c_opt, None, Some(50), Some(0))
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                this.store.is_loading_catalog = false;
                match res {
                    Ok(Ok(resp)) => {
                        this.store.catalog_apps = resp.apps;
                        this.store.store_error = None;
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.store.store_error = Some(err);
                    }
                }
                cx.notify();
            });
            drop(client);
        })
        .detach();
        cx.notify();
    }

    pub fn refresh_installed_store_apps(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let http = client.http_client.clone();
        let tok_opt = client.token().filter(|t| !t.trim().is_empty());
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let tok = tok_opt.ok_or_else(|| "No active session token".to_string())?;
                http.list_installed_automation_apps(&tok)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            if let Ok(Ok(ref resp)) = res {
                client
                    .local_store
                    .replace_installed_automation_apps(resp.apps.clone());
            }
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(Ok(resp)) => {
                        this.store.installed_apps = resp.apps;
                    }
                    Ok(Err(_)) | Err(_) => {
                        if let Some(ref c) = this.client {
                            this.store.installed_apps = c.list_installed_automation_apps_cached();
                        }
                    }
                }
                cx.notify();
            });
            drop(client);
        })
        .detach();
    }

    pub fn install_store_app(&mut self, app_id: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.store.store_error = Some("Fabushi client is not attached".to_string());
            cx.notify();
            return;
        };
        let target_id = app_id.to_string();
        self.store.store_error = None;
        let http = client.http_client.clone();
        let tok_opt = client.token().filter(|t| !t.trim().is_empty());
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let tok = tok_opt.ok_or_else(|| "No active session token".to_string())?;
                http.install_automation_app(&tok, &target_id)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            if let Ok(Ok(ref resp)) = res {
                if !resp.app.app_id.trim().is_empty() {
                    client
                        .local_store
                        .upsert_installed_automation_app(resp.app.clone());
                }
            }
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(Ok(resp)) => {
                        this.store.store_error = None;
                        this.store.last_installed_app_id = Some(resp.app.app_id.clone());
                        if let Some(ref c) = this.client {
                            this.store.installed_apps = c.list_installed_automation_apps_cached();
                        }
                        if let Some(summary) = this
                            .store
                            .catalog_apps
                            .iter_mut()
                            .find(|s| s.app_id == resp.app.app_id)
                        {
                            summary.is_installed = true;
                            summary.install_count = resp.install_count;
                        }
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.store.store_error = Some(err);
                    }
                }
                cx.notify();
            });
            drop(client);
        })
        .detach();
    }

    pub fn uninstall_store_app(&mut self, app_id: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let target_id = app_id.to_string();
        self.store.store_error = None;
        let http = client.http_client.clone();
        let tok_opt = client.token().filter(|t| !t.trim().is_empty());
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let target_for_req = target_id.clone();
            let res = run_on_tokio(&handle, async move {
                let tok = tok_opt.ok_or_else(|| "No active session token".to_string())?;
                http.uninstall_automation_app(&tok, &target_for_req)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            if let Ok(Ok(ref resp)) = res {
                let key = if resp.app_id.trim().is_empty() {
                    target_id.trim()
                } else {
                    resp.app_id.trim()
                };
                client.local_store.remove_installed_automation_app(key);
            }
            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(Ok(resp)) => {
                        this.store.store_error = None;
                        this.store.installed_apps.retain(|a| a.app_id != resp.app_id);
                        if let Some(summary) = this
                            .store
                            .catalog_apps
                            .iter_mut()
                            .find(|s| s.app_id == resp.app_id)
                        {
                            summary.is_installed = false;
                        }
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.store.store_error = Some(err);
                    }
                }
                cx.notify();
            });
            drop(client);
        })
        .detach();
    }

    pub fn run_installed_store_app(
        &mut self,
        installed: InstalledAutomationApp,
        cx: &mut Context<Self>,
    ) {
        let parsed: AutomationScriptApp = match serde_json::from_value(installed.manifest.clone()) {
            Ok(a) => a,
            Err(e) => {
                self.store.store_error = Some(format!("Invalid installed app manifest: {e}"));
                cx.notify();
                return;
            }
        };
        let params = self.collect_replay_params_for(&parsed);
        self.recorder.is_replaying = true;
        self.recorder.replay_error = None;
        self.store.store_error = None;
        self.ensure_automation_session_listener(cx);
        let registry = Arc::clone(&self.session_registry);
        let sid = self.active_session_id.clone();
        let resolver = self.resolve_vault_resolver();
        let client = self.client.clone();
        let http_and_tok = client.as_ref().and_then(|c| {
            c.token()
                .filter(|t| !t.trim().is_empty())
                .map(|t| (c.http_client.clone(), t))
        });
        let app_id = installed.app_id.clone();
        let installed_ver = installed.installed_version.clone();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());

        cx.spawn(async move |weak: WeakEntity<Self>, app_cx: &mut AsyncApp| {
            let app_id_req = app_id.clone();
            let res = run_on_tokio(&handle, async move {
                let report = registry
                    .replay_script(&sid, &parsed, &params, resolver.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
                let mut recorded_run_at: Option<i64> = None;
                if let Some((http, tok)) = http_and_tok {
                    if let Ok(run_resp) = http
                        .record_automation_app_run(
                            &tok,
                            &app_id_req,
                            &RecordAutomationRunRequest {
                                version: Some(installed_ver),
                                success: report.success,
                                steps_executed: report.steps_executed,
                                total_duration_ms: report.total_duration_ms,
                                used_llm: report.used_llm,
                                error: report.error.clone(),
                            },
                        )
                        .await
                    {
                        recorded_run_at = Some(run_resp.last_run_at_ms);
                    }
                }
                Ok::<(ScriptReplayReport, Option<i64>), String>((report, recorded_run_at))
            })
            .await;

            if let Ok(Ok((_, Some(ts)))) = res {
                if let Some(ref c) = client {
                    c.local_store.mark_automation_app_run(&app_id, ts);
                }
            }

            let _ = weak.update(app_cx, |this, cx| {
                this.recorder.is_replaying = false;
                this.ensure_automation_session_listener(cx);
                match res {
                    Ok(Ok((report, _))) => {
                        if report.success {
                            this.store.store_error = None;
                            this.recorder.replay_error = None;
                        } else {
                            let err_msg = report
                                .error
                                .clone()
                                .unwrap_or_else(|| "Script replay failed".to_string());
                            this.store.store_error = Some(err_msg.clone());
                            this.recorder.replay_error = Some(err_msg);
                        }
                        if let Some(ref u) = report.final_url {
                            if !this.cdp_nav_in_flight && this.pending_cdp_nav.is_none() {
                                this.current_url = u.clone();
                                if this.active_input != ActiveBrowserInput::AddressBar {
                                    this.url_input = u.clone();
                                }
                            }
                        }
                        this.recorder.last_replay_report = Some(report);
                        if let Some(ref c) = this.client {
                            this.store.installed_apps = c.list_installed_automation_apps_cached();
                        }
                        if this.active_engine == BrowserEngineKind::RustCdp {
                            if let Some(ref surface) = this.cdp_surface {
                                if this.cdp_nav_in_flight {
                                    this.pending_cdp_refresh = true;
                                }
                                surface.update(cx, |s, scx| s.refresh_frame(scx));
                            }
                        }
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.recorder.replay_error = Some(err.clone());
                        this.store.store_error = Some(err);
                        if this.active_engine == BrowserEngineKind::RustCdp {
                            if let Some(ref surface) = this.cdp_surface {
                                if this.cdp_nav_in_flight {
                                    this.pending_cdp_refresh = true;
                                }
                                surface.update(cx, |s, scx| s.refresh_frame(scx));
                            }
                        }
                    }
                }
                cx.notify();
            });
            drop(client);
        })
        .detach();
        cx.notify();
    }

    fn sync_url_title_from_active_backend(&mut self, cx: &mut Context<Self>) {
        let Some(backend) = self.active_backend.clone() else {
            return;
        };
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let url = backend.current_url().await.unwrap_or_default();
                let title = backend.page_title().await.unwrap_or_default();
                (url, title)
            })
            .await;
            if let Ok((url, title)) = res {
                let _ = weak.update(app, |this, cx| {
                    if this.cdp_nav_in_flight || this.pending_cdp_nav.is_some() {
                        return;
                    }
                    if !url.trim().is_empty() && !url.trim().eq_ignore_ascii_case("about:blank") {
                        this.current_url = url.clone();
                        if this.active_input != ActiveBrowserInput::AddressBar {
                            this.url_input = url;
                        }
                    }
                    if !title.trim().is_empty() && !title.trim().eq_ignore_ascii_case("about:blank")
                    {
                        this.page_title = title;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    #[cfg(target_os = "macos")]
    pub fn process_recorded_dom_event(&mut self, dom_ev: RecordedDomEvent) {
        let is_ai_controlling = matches!(
            self.control_mode(),
            BrowserControlMode::AiControlling { .. }
        );
        if !self.recorder.is_dom_recording || is_ai_controlling {
            return;
        }
        self.apply_recorded_dom_action(dom_ev);
    }

    #[cfg(target_os = "macos")]
    fn apply_recorded_dom_action(&mut self, dom_ev: RecordedDomEvent) {
        match dom_ev.event_kind.as_str() {
            "input" => {
                if let Some(prev) = self.pending_dom_fill.as_mut() {
                    if same_editable_element_locator(&prev.locator, &dom_ev.locator) {
                        *prev = dom_ev;
                    } else {
                        self.flush_pending_dom_fill();
                        self.pending_dom_fill = Some(dom_ev);
                    }
                } else {
                    self.pending_dom_fill = Some(dom_ev);
                }
            }
            "change" => {
                if let Some(prev) = self.pending_dom_fill.take() {
                    if same_editable_element_locator(&prev.locator, &dom_ev.locator) {
                        self.pending_dom_fill = Some(dom_ev);
                    } else {
                        self.pending_dom_fill = Some(prev);
                        self.flush_pending_dom_fill();
                        self.pending_dom_fill = Some(dom_ev);
                    }
                } else {
                    self.pending_dom_fill = Some(dom_ev);
                }
                self.flush_pending_dom_fill();
            }
            "click" => {
                self.flush_pending_dom_fill();
                if let Some(ref session) = self.automation_session {
                    session.record_click(Some(dom_ev.page_url), dom_ev.locator, 0);
                    self.recorder.recorded_dom_count =
                        self.recorder.recorded_dom_count.saturating_add(1);
                }
            }
            "submit" => {
                self.flush_pending_dom_fill();
                if let Some(ref session) = self.automation_session {
                    session.record_press_key(Some(dom_ev.page_url), "Enter".to_string(), 0);
                    self.recorder.recorded_dom_count =
                        self.recorder.recorded_dom_count.saturating_add(1);
                }
            }
            _ => {}
        }
    }

    #[cfg(target_os = "macos")]
    fn spawn_wkwebview_listener_for_tab(
        &mut self,
        tab_key: String,
        mut wakeup_rx: tokio::sync::mpsc::UnboundedReceiver<()>,
        cx: &mut Context<Self>,
    ) {
        let key_cell = Arc::new(SyncRwLock::new(tab_key.clone()));
        self.wkwebview_listeners
            .insert(tab_key, Arc::clone(&key_cell));
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while wakeup_rx.recv().await.is_some() {
                let current_key = key_cell.read().clone();
                let alive = weak
                    .update(app, |this, cx| {
                        this.drain_wkwebview_events_for_tab(&current_key, cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    #[cfg(target_os = "macos")]
    fn build_wkwebview_config_for_tab(&self, tab_key: &str) -> WkWebViewConfig {
        let profile_id = self.wkwebview_profile_id_for_tab(tab_key);
        let is_fp = self.is_tab_isolated_fingerprint(tab_key);
        let is_dark = self.palette.openbot_palette().scheme.is_dark();
        WkWebViewConfig::browser_profile(&profile_id)
            .with_dark_mode(is_dark)
            .with_require_isolated_data_store(is_fp)
            .with_downloads_dir(Some(self.cef_host.downloads_dir()))
    }

    #[cfg(target_os = "macos")]
    fn maybe_migrate_cef_cookies_to_wkwebview_once(
        &mut self,
        tab_key: &str,
        backend: Arc<dyn BrowserSessionBackend>,
        cx: &mut Context<Self>,
    ) {
        if self.cef_cookie_migration_started
            || Self::is_headless_or_offline_env()
            || self.is_tab_isolated_fingerprint(tab_key)
        {
            return;
        }
        self.cef_cookie_migration_started = true;
        let marker = self.data_dir.join("wkwebview_cef_cookies_migrated_v1");
        if marker.exists() {
            return;
        }
        let profile_dir = self.cef_host.profile_dir();
        let has_cef_cookies = [
            profile_dir.join("Cookies"),
            profile_dir.join("Network").join("Cookies"),
            profile_dir.join("Default").join("Cookies"),
            profile_dir.join("Default").join("Network").join("Cookies"),
        ]
        .iter()
        .any(|p| p.is_file());
        if !has_cef_cookies || !self.cef_host.is_installed() {
            if let Some(parent) = marker.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&marker, b"none\n");
            return;
        }
        let cef_host = Arc::clone(&self.cef_host);
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        let tab_key_owned = tab_key.to_string();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let imported = run_on_tokio(&handle, async move {
                if !cef_host.is_connected() {
                    let host_conn = Arc::clone(&cef_host);
                    let _ = tokio::task::spawn_blocking(move || host_conn.ensure_connected()).await;
                }
                let cookies = if cef_host.is_connected() {
                    cef_host.list_profile_cookies_async().await.unwrap_or_default()
                } else {
                    Vec::new()
                };
                if cookies.is_empty() {
                    return 0usize;
                }
                let converted: Vec<bot_browser::BrowserCookie> =
                    bot_browser::browser_sync::deduplicate_shadowing_cookies(
                        cookies
                            .iter()
                            .map(BrowserWorkspace::wire_cookie_to_browser_cookie)
                            .filter(|c| {
                                !bot_browser::browser_sync::is_ephemeral_login_handshake_cookie(c)
                            })
                            .map(|mut c| {
                                bot_browser::browser_sync::normalize_cookie_scope(&mut c);
                                c
                            })
                            .collect(),
                    );
                let count = if converted.is_empty() {
                    0
                } else {
                    backend.import_cookies(&converted).await.unwrap_or(0)
                };
                if let Some(parent) = marker.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(&marker, format!("migrated:{count}\n"));
                count
            })
            .await
            .unwrap_or(0);
            if imported > 0 {
                let _ = weak.update(app, |this, cx| {
                    if let Some(wv) = this.wkwebviews.get_mut(&tab_key_owned) {
                        let cur = wv.current_url();
                        if !cur.trim().is_empty() && !cur.eq_ignore_ascii_case("about:blank") {
                            wv.reload();
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    #[cfg(target_os = "macos")]
    fn drain_wkwebview_events_for_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let mut applied_bgra_snap = false;
        if let Some(snap) = self
            .wkwebviews
            .get(tab_id)
            .and_then(|wv| wv.take_pending_bgra_snapshot())
        {
            let (w, h) = (snap.width, snap.height);
            if let Some(render_img) =
                crate::views::app_shell::webview_occlusion::bgra8_snapshot_to_render_image(
                    w, h, snap.bgra,
                )
            {
                let now_ms = Self::now_epoch_ms();
                if let Some(tab) = self.session.tab_by_id_mut(tab_id) {
                    if let Some(old) = tab.preview.image.replace(render_img) {
                        crate::ui::drop_exclusive_image_app(cx, old);
                    }
                    tab.preview.width = w;
                    tab.preview.height = h;
                    tab.preview.failed = false;
                    tab.preview.captured_at_ms = now_ms;
                    applied_bgra_snap = true;
                }
            }
        }
        let events = match self.wkwebviews.get(tab_id) {
            Some(wv) => wv.drain_webview_events(),
            None => {
                if applied_bgra_snap {
                    cx.notify();
                }
                return;
            }
        };
        if events.is_empty() {
            if applied_bgra_snap {
                cx.notify();
            }
            return;
        }
        let is_active = self.active_wkwebview_tab_key() == tab_id;
        let is_ai_controlling = matches!(
            self.control_mode(),
            BrowserControlMode::AiControlling { .. }
        );
        let mut finished_loading = false;
        let mut tab_finished_loading = false;
        let mut notify_shell_tabs = false;
        let mut pending_new_tabs: Vec<String> = Vec::new();
        let mut pending_adopted_popups: Vec<(u64, String)> = Vec::new();
        for ev in events {
            match ev {
                WkWebViewEvent::NavigationChanged {
                    url,
                    can_go_back,
                    can_go_forward,
                } => {
                    let url_valid = !url.trim().is_empty()
                        && !url.trim().eq_ignore_ascii_case("about:blank");
                    if url_valid {
                        let next_origin = browser_policy::destination_origin(&url);
                        let should_clear_pk = self
                            .wkwebview_passkey_refused
                            .get(tab_id)
                            .is_some_and(|pk| pk.origin != next_origin);
                        if should_clear_pk {
                            self.wkwebview_passkey_refused.remove(tab_id);
                        }
                    }
                    if let Some(tab) = self.session.tab_by_id_mut(tab_id) {
                        if url_valid {
                            tab.record_navigation(&url);
                        }
                        tab.can_go_back = can_go_back;
                        tab.can_go_forward = can_go_forward;
                    }
                    if url_valid {
                        self.session.record_visit(&url, "");
                        self.persist_visit_to_history_store(&url, "");
                    }
                    notify_shell_tabs = true;
                    if is_active {
                        if url_valid {
                            self.current_url = url.clone();
                            if self.active_input != ActiveBrowserInput::AddressBar {
                                self.url_input = url.clone();
                            }
                        }
                        self.can_go_back = can_go_back;
                        self.can_go_forward = can_go_forward;
                        if url_valid && self.recorder.is_dom_recording && !is_ai_controlling {
                            if self.last_recorded_nav_url.as_deref() != Some(url.as_str()) {
                                self.flush_pending_dom_fill();
                                self.last_recorded_nav_url = Some(url.clone());
                                if let Some(ref session) = self.automation_session {
                                    session.record_navigate(&url, 0);
                                }
                            }
                        }
                    }
                }
                WkWebViewEvent::TitleChanged { title } => {
                    let title_valid = !title.trim().is_empty()
                        && !title.trim().eq_ignore_ascii_case("about:blank");
                    if title_valid {
                        let tab_url = if let Some(tab) = self.session.tab_by_id_mut(tab_id) {
                            tab.title = title.clone();
                            tab.url.clone()
                        } else {
                            String::new()
                        };
                        if !tab_url.is_empty() {
                            self.persist_visit_to_history_store(&tab_url, &title);
                        }
                        notify_shell_tabs = true;
                        if is_active {
                            self.page_title = title;
                        }
                    }
                }
                WkWebViewEvent::LoadingChanged { is_loading } => {
                    if let Some(tab) = self.session.tab_by_id_mut(tab_id) {
                        if tab.loading && !is_loading {
                            tab_finished_loading = true;
                        }
                        tab.loading = is_loading;
                    }
                    notify_shell_tabs = true;
                    if is_active {
                        if self.is_loading && !is_loading {
                            finished_loading = true;
                        }
                        self.is_loading = is_loading;
                    }
                }
                WkWebViewEvent::NavigationFailed { url, error } => {
                    if let Some(tab) = self.session.tab_by_id_mut(tab_id) {
                        tab.loading = false;
                        tab.diagnostic_error_count = tab.diagnostic_error_count.saturating_add(1);
                    }
                    notify_shell_tabs = true;
                    if is_active {
                        self.is_loading = false;
                        self.last_error = Some(format!("Navigation failed ({url}): {error}"));
                    }
                }
                WkWebViewEvent::PopupRequested { url } => {
                    if is_active {
                        self.status_banner = Some(format!("Opened popup: {url}"));
                    }
                }
                WkWebViewEvent::AdoptedPopup { popup_id, url } => {
                    pending_adopted_popups.push((popup_id, url));
                }
                WkWebViewEvent::OpenInNewTab { url } => {
                    let trimmed = url.trim();
                    if !trimmed.is_empty() {
                        pending_new_tabs.push(trimmed.to_string());
                    }
                }
                WkWebViewEvent::DownloadUpdated {
                    id,
                    name,
                    path,
                    source_url,
                    mime,
                    bytes,
                    completed,
                    failed_error,
                } => {
                    let state = if failed_error.is_some() {
                        bot_browser::engine::DownloadState::Failed
                    } else if completed {
                        bot_browser::engine::DownloadState::Completed
                    } else {
                        bot_browser::engine::DownloadState::Pending
                    };
                    let file = bot_browser::engine::DownloadFile {
                        id,
                        name,
                        mime,
                        bytes,
                        total_bytes: completed.then_some(bytes),
                        state,
                        path,
                        error: failed_error,
                        source_url,
                        user_save: false,
                        auto_open: false,
                    };
                    self.wkwebview_latest_download
                        .insert(tab_id.to_string(), file.clone());
                    if self
                        .dismissed_wk_download_banner
                        .as_ref()
                        .is_some_and(|(did, st)| did == &file.id && *st != file.state)
                    {
                        self.dismissed_wk_download_banner = None;
                    }
                    cx.emit(BrowserWorkspaceEvent::DownloadUpdated(file));
                    notify_shell_tabs = true;
                }
                WkWebViewEvent::RecordedDomAction(dom_ev) => {
                    if !is_active || !self.recorder.is_dom_recording || is_ai_controlling {
                        continue;
                    }
                    self.apply_recorded_dom_action(dom_ev);
                }
                WkWebViewEvent::BecameFirstResponder => {
                    if is_active
                        && self.is_wkwebview_surface_visible()
                        && self.active_input != ActiveBrowserInput::None
                    {
                        self.assign_active_input(ActiveBrowserInput::None);
                    }
                    notify_shell_tabs = true;
                }
                WkWebViewEvent::PasskeyRefused(pk_ev) => {
                    self.wkwebview_passkey_refused.insert(
                        tab_id.to_string(),
                        bot_browser::engine::PasskeyRefusedInfo {
                            origin: pk_ev.origin,
                            kind: pk_ev.kind,
                            page_url: pk_ev.page_url,
                            opener_url: None,
                        },
                    );
                    notify_shell_tabs = true;
                }
                WkWebViewEvent::BridgeMessage { .. }
                | WkWebViewEvent::FabushiHostRpc { .. }
                | WkWebViewEvent::SceneBridgeJson { .. }
                | WkWebViewEvent::FabushiAppCrashed { .. } => {}
            }
        }
        if tab_finished_loading || finished_loading {
            if let Some(done_url) = self
                .session
                .tab_by_id(tab_id)
                .map(|t| t.url.clone())
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            {
                self.maybe_inject_synced_local_storage_for_url(&done_url, cx);
                cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                    kind: BrowserDataMutationKind::SessionAndHistory,
                });
            }
            if let Some(wv) = self.wkwebviews.get(tab_id) {
                if wv.request_bgra_snapshot() {
                    self.wkwebview_last_warm_snap_attempt
                        .insert(tab_id.to_string(), std::time::Instant::now());
                }
            }
            let tid_followup = tab_id.to_string();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                app.background_executor()
                    .timer(std::time::Duration::from_millis(650))
                    .await;
                let _ = weak.update(app, |this, _| {
                    if let Some(wv) = this.wkwebviews.get(&tid_followup) {
                        if wv.request_bgra_snapshot() {
                            this.wkwebview_last_warm_snap_attempt
                                .insert(tid_followup, std::time::Instant::now());
                        }
                    }
                });
            })
            .detach();
        }
        if is_active {
            self.sync_active_tab_from_fields(cx);
            if finished_loading {
                self.capture_active_tab_preview(cx);
            }
        } else if notify_shell_tabs {
            cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        }
        for new_url in pending_new_tabs {
            if let Ok(new_tid) =
                self.open_new_tab(Some(&new_url), Some(tab_id.to_string()), false, None, cx)
            {
                let bk_opt: Option<Arc<dyn BrowserSessionBackend>> = self
                    .wkwebviews
                    .get(&new_tid)
                    .map(|wv| wv.backend() as Arc<dyn BrowserSessionBackend>)
                    .or_else(|| {
                        let bk = self.ensure_wkwebview_tab_for_bot_session(&new_tid, cx).ok()?;
                        if let Some(pending) = self.wkwebview_pending_urls.remove(&new_tid) {
                            if let Some(wv) = self.wkwebviews.get_mut(&new_tid) {
                                wv.load_url(&pending);
                            }
                        }
                        Some(bk)
                    });
                if let Some(bk) = bk_opt {
                    self.register_popup_tab_in_registry(&new_tid, Some(tab_id), bk);
                }
            }
        }
        for (popup_id, pop_url) in pending_adopted_popups {
            let opener_bot_visible = self
                .session_registry
                .tab_visibility(tab_id)
                .map(|v| v.bot_visible)
                .unwrap_or_else(|| {
                    Self::is_agent_tab_session_id(tab_id)
                        || self.session_registry.tab_origin(tab_id)
                            == bot_browser::PageOrigin::Agent
                });
            let ui_tab_id = if opener_bot_visible {
                format!("atab_wkpop_{popup_id}")
            } else {
                format!("wkpop_{popup_id}")
            };
            let parent_addr = self.wkwebview_host_ns_view.unwrap_or(0);
            let cfg = self.build_wkwebview_config_for_tab(&ui_tab_id);
            if let Some((wv, wakeup_rx)) =
                EmbeddedWkWebView::adopt_pending_popup(popup_id, parent_addr, cfg)
            {
                let backend: Arc<dyn BrowserSessionBackend> = wv.backend();
                wv.set_dom_recording(self.recorder.is_dom_recording);
                self.wkwebviews.insert(ui_tab_id.clone(), wv);
                let initial_url = if pop_url.trim().is_empty() {
                    "about:blank".to_string()
                } else {
                    pop_url
                };
                let opener_profile = self.tab_profile_id(tab_id);
                let owner_id = Some(self.dock.active_agent.agent_id.clone());
                let entry = BrowserTabEntry::new(
                    ui_tab_id.clone(),
                    initial_url,
                    owner_id,
                    None,
                    opener_profile,
                );
                let insert_idx = self
                    .session
                    .tabs
                    .iter()
                    .position(|t| t.id == tab_id)
                    .map(|idx| idx + 1)
                    .unwrap_or(self.session.tabs.len());
                self.session.tabs.insert(insert_idx, entry);
                self.spawn_wkwebview_listener_for_tab(ui_tab_id.clone(), wakeup_rx, cx);
                self.register_popup_tab_in_registry(&ui_tab_id, Some(tab_id), backend);
                if is_active {
                    let _ = self.activate_tab(&ui_tab_id, cx);
                } else {
                    cx.emit(BrowserWorkspaceEvent::TabsUpdated);
                }
            } else if !pop_url.trim().is_empty() {
                if let Ok(new_tid) =
                    self.open_new_tab(Some(&pop_url), Some(tab_id.to_string()), false, None, cx)
                {
                    let bk_opt: Option<Arc<dyn BrowserSessionBackend>> = self
                        .wkwebviews
                        .get(&new_tid)
                        .map(|wv| wv.backend() as Arc<dyn BrowserSessionBackend>)
                        .or_else(|| {
                            let bk =
                                self.ensure_wkwebview_tab_for_bot_session(&new_tid, cx).ok()?;
                            if let Some(pending) = self.wkwebview_pending_urls.remove(&new_tid) {
                                if let Some(wv) = self.wkwebviews.get_mut(&new_tid) {
                                    wv.load_url(&pending);
                                }
                            }
                            Some(bk)
                        });
                    if let Some(bk) = bk_opt {
                        self.register_popup_tab_in_registry(&new_tid, Some(tab_id), bk);
                    }
                }
            }
        }
        cx.notify();
    }

    #[cfg(target_os = "macos")]
    pub fn ensure_wkwebview_tab_for_bot_session(
        &mut self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Result<Arc<dyn BrowserSessionBackend>, String> {
        if Self::is_headless_or_offline_env() {
            return Err("WKWebView unavailable in headless/offline environment".to_string());
        }
        let trimmed_sid = session_id.trim();
        if trimmed_sid.is_empty() {
            return Err("empty browser session id".to_string());
        }
        if self.is_tab_isolated_fingerprint(trimmed_sid) {
            return Err(format!(
                "session `{trimmed_sid}` is bound to isolated fingerprint profile `{}` and cannot run on macOS WKWebView; route through Fabushi Chromium (CEF) host pool instead",
                self.tab_profile_id(trimmed_sid)
            ));
        }
        if let Some(wv) = self.wkwebviews.get(trimmed_sid) {
            return Ok(wv.backend() as Arc<dyn BrowserSessionBackend>);
        }
        let parent_addr = self
            .wkwebview_host_ns_view
            .filter(|&a| a != 0)
            .ok_or_else(|| "macOS host window NSView not ready for WKWebView".to_string())?;
        let cfg = self.build_wkwebview_config_for_tab(trimmed_sid);
        let (wv, wakeup_rx) = EmbeddedWkWebView::attach_to_parent_ns_view_addr(parent_addr, cfg)
            .ok_or_else(|| "failed to attach macOS WKWebView to host window".to_string())?;
        let backend: Arc<dyn BrowserSessionBackend> = wv.backend();
        wv.set_dom_recording(self.recorder.is_dom_recording);
        if let Some(sb) = self
            .orchestrator
            .as_ref()
            .and_then(|o| o.session_sandbox(trimmed_sid))
        {
            wv.set_session_sandbox(Some(sb));
        }
        if let Some(&z) = self.wkwebview_zooms.get(trimmed_sid) {
            let mut wv_mut = wv;
            wv_mut.set_page_zoom(z);
            self.wkwebviews.insert(trimmed_sid.to_string(), wv_mut);
        } else {
            self.wkwebviews.insert(trimmed_sid.to_string(), wv);
        }
        if self.session.tab_by_id(trimmed_sid).is_none() {
            if self.has_only_untouched_default_tab()
                && !self.wkwebviews.contains_key(&self.session.tabs[0].id)
            {
                let old_id = self.session.tabs[0].id.clone();
                self.wkwebview_pending_urls.remove(&old_id);
                let tab = &mut self.session.tabs[0];
                tab.id = trimmed_sid.to_string();
                tab.url = "about:blank".to_string();
                tab.title.clear();
                tab.nav_history.clear();
                tab.nav_index = 0;
                tab.loading = false;
                self.session.active_tab_id = Some(trimmed_sid.to_string());
            } else {
                let mut entry = BrowserTabEntry::new(
                    trimmed_sid.to_string(),
                    "about:blank".to_string(),
                    Some(self.dock.active_agent.agent_id.clone()),
                    None,
                    "default".to_string(),
                );
                entry.title.clear();
                entry.nav_history.clear();
                entry.nav_index = 0;
                entry.loading = false;
                self.session.tabs.push(entry);
                if self.session.active_tab_id.is_none() {
                    self.session.active_tab_id = Some(trimmed_sid.to_string());
                }
            }
        }
        self.spawn_wkwebview_listener_for_tab(trimmed_sid.to_string(), wakeup_rx, cx);
        self.maybe_migrate_cef_cookies_to_wkwebview_once(trimmed_sid, Arc::clone(&backend), cx);
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
        Ok(backend)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn sync_native_wkwebview(
        &mut self,
        window: &mut Window,
        bounds: Bounds<Pixels>,
        visible: bool,
        cx: &mut Context<Self>,
    ) {
        if Self::is_headless_or_offline_env() {
            return;
        }
        if let Some(addr) = EmbeddedWkWebView::window_parent_ns_view_addr(window) {
            self.wkwebview_host_ns_view = Some(addr);
        }
        let active_key = self.active_wkwebview_tab_key();
        let stale_keys: Vec<String> = self
            .wkwebviews
            .iter()
            .filter_map(|(k, wv)| (!wv.matches_window(window)).then(|| k.clone()))
            .collect();
        if !stale_keys.is_empty() {
            for k in stale_keys {
                if let Some(mut old) = self.wkwebviews.remove(&k) {
                    let cur = old.current_url();
                    if !cur.trim().is_empty() && !cur.eq_ignore_ascii_case("about:blank") {
                        self.wkwebview_pending_urls.insert(k.clone(), cur);
                    }
                    old.destroy();
                }
                self.wkwebview_listeners.remove(&k);
            }
            self.active_backend = None;
        }

        // Always hide non-active tabs EXCEPT tabs currently rendered in active chat floating windows.
        let active_is_isolated_fp = self.is_tab_isolated_fingerprint(&active_key);
        for (k, wv) in self.wkwebviews.iter_mut() {
            if (*k != active_key || active_is_isolated_fp)
                && !self.floating_visible_tab_ids.contains(k)
            {
                wv.set_allow_first_responder(false);
                wv.set_hidden(true);
            }
        }
        if active_is_isolated_fp {
            return;
        }

        if !self.wkwebviews.contains_key(&active_key) {
            let cfg = self.build_wkwebview_config_for_tab(&active_key);
            if let Some((mut wv, wakeup_rx)) = EmbeddedWkWebView::attach_with_config(window, cfg) {
                let wk_backend = wv.backend();
                let backend: Arc<dyn BrowserSessionBackend> =
                    Arc::clone(&wk_backend) as Arc<dyn BrowserSessionBackend>;
                let backend_for_handoff = Arc::clone(&backend);
                let backend_for_migration = Arc::clone(&backend);
                wv.set_dom_recording(self.recorder.is_dom_recording);
                if let Some(sb) = self
                    .orchestrator
                    .as_ref()
                    .and_then(|o| o.session_sandbox(&active_key))
                {
                    wv.set_session_sandbox(Some(sb));
                }
                if let Some(&zoom) = self.wkwebview_zooms.get(&active_key) {
                    wv.set_page_zoom(zoom);
                }
                self.wkwebviews.insert(active_key.clone(), wv);
                self.active_session_id = active_key.clone();
                self.register_current_backend_with_registry(backend, cx);
                // Heal any pre-existing poisoned `.host` cookies (e.g., `.mp.weixin.qq.com` `uuid`)
                // in `WKHTTPCookieStore` once per session before loading the first page.
                let should_heal_wk = !active_is_isolated_fp && !self.wkwebview_poisoned_cookies_healed;
                if should_heal_wk {
                    self.wkwebview_poisoned_cookies_healed = true;
                }
                // Preload synced/profile cookies at most once (or on explicit sync restore) so
                // opening additional WKWebView tabs never overwrites live cookies with stale disk state.
                let should_preload_profile_cookies = !active_is_isolated_fp
                    && (self.pending_profile_cookie_restore
                        || (!self.wkwebview_profile_cookies_preloaded
                            && self.pending_wkwebview_cookies.is_none()));
                self.pending_profile_cookie_restore = false;
                if should_preload_profile_cookies {
                    self.wkwebview_profile_cookies_preloaded = true;
                    let store = BrowserProfileStore::new(&self.data_dir);
                    let now_secs = Utc::now().timestamp();
                    if let Ok(profile_cookies) =
                        store.load_active_cookies(&self.tab_profile_id(&active_key), None, now_secs)
                    {
                        let cleaned =
                            bot_browser::browser_sync::sanitize_sync_cookies(&profile_cookies, now_secs);
                        if !cleaned.is_empty() {
                            match self.pending_wkwebview_cookies.as_mut() {
                                Some((existing, _)) => existing.extend(cleaned),
                                None => {
                                    self.pending_wkwebview_cookies = Some((cleaned, None));
                                }
                            }
                        }
                    }
                }
                self.spawn_wkwebview_listener_for_tab(active_key.clone(), wakeup_rx, cx);

                let approval_pending = self.has_pending_domain_approval_for_session(&active_key);
                let is_bot_tab = Self::is_agent_tab_session_id(&active_key);
                if let Some((cookies, url_after)) = self.pending_wkwebview_cookies.take() {
                    let pending_fallback = self.wkwebview_pending_urls.remove(&active_key);
                    let tab_fallback = self
                        .session
                        .tab_by_id(&active_key)
                        .map(|t| t.url.clone())
                        .filter(|u| {
                            let t = u.trim();
                            !t.is_empty() && !t.eq_ignore_ascii_case("about:blank")
                        });
                    let nav_url = if approval_pending {
                        None
                    } else {
                        url_after
                            .or(pending_fallback)
                            .or(tab_fallback)
                            .filter(|u| {
                                let t = u.trim();
                                !t.is_empty() && !t.eq_ignore_ascii_case("about:blank")
                            })
                    };
                    let handle_imp = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
                    let key_after = active_key.clone();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if should_heal_wk || !cookies.is_empty() {
                            let _ = run_on_tokio(&handle_imp, async move {
                                if should_heal_wk {
                                    let _ = wk_backend.heal_poisoned_cookies().await;
                                }
                                if !cookies.is_empty() {
                                    let _ = backend_for_handoff.import_cookies(&cookies).await;
                                }
                            })
                            .await;
                        }
                        let _ = weak.update(app, |this, cx| {
                            if !this.has_pending_domain_approval_for_session(&key_after) {
                                if let (Some(wv), Some(u)) = (
                                    this.wkwebviews.get_mut(&key_after),
                                    nav_url.as_deref(),
                                ) {
                                    wv.load_url(u);
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                } else {
                    let pending = if approval_pending {
                        self.wkwebview_pending_urls.remove(&active_key);
                        None
                    } else {
                        self.wkwebview_pending_urls
                            .remove(&active_key)
                            .or_else(|| {
                                self.session
                                    .tab_by_id(&active_key)
                                    .map(|t| t.url.clone())
                                    .filter(|u| !u.trim().is_empty())
                            })
                            .or_else(|| {
                                (!is_bot_tab && !self.current_url.trim().is_empty())
                                    .then(|| self.current_url.clone())
                            })
                            .filter(|u| {
                                let t = u.trim();
                                !t.is_empty() && !t.eq_ignore_ascii_case("about:blank")
                            })
                    };
                    if should_heal_wk {
                        let handle_heal = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
                        let key_after = active_key.clone();
                        let nav_url = pending;
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            let _ = run_on_tokio(&handle_heal, async move {
                                let _ = wk_backend.heal_poisoned_cookies().await;
                            })
                            .await;
                            let _ = weak.update(app, |this, cx| {
                                if !this.has_pending_domain_approval_for_session(&key_after) {
                                    if let (Some(wv), Some(u)) = (
                                        this.wkwebviews.get_mut(&key_after),
                                        nav_url.as_deref(),
                                    ) {
                                        wv.load_url(u);
                                    }
                                }
                                this.maybe_migrate_cef_cookies_to_wkwebview_once(
                                    &key_after,
                                    backend_for_migration,
                                    cx,
                                );
                                cx.notify();
                            });
                        })
                        .detach();
                    } else {
                        if let (Some(wv), Some(url)) =
                            (self.wkwebviews.get_mut(&active_key), pending.as_deref())
                        {
                            wv.load_url(url);
                        }
                        self.maybe_migrate_cef_cookies_to_wkwebview_once(
                            &active_key,
                            backend_for_migration,
                            cx,
                        );
                    }
                }
            }
        } else if let Some(pending_url) = self.wkwebview_pending_urls.remove(&active_key) {
            if !self.has_pending_domain_approval_for_session(&active_key)
                && !pending_url.trim().is_empty()
                && !pending_url.trim().eq_ignore_ascii_case("about:blank")
            {
                if let Some(wv) = self.wkwebviews.get_mut(&active_key) {
                    wv.load_url(&pending_url);
                }
            }
        }
        self.drain_wkwebview_events_for_tab(&active_key, cx);
        let ai_controlling =
            matches!(self.control_mode(), BrowserControlMode::AiControlling { .. });
        let allow_focus = should_allow_wkwebview_user_focus(
            visible,
            self.drag_passthrough,
            self.popover_passthrough,
            self.has_focused_text_input(),
            ai_controlling,
        );
        const WARM_SNAP_RETRY_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(3);
        let snap_cooldown_elapsed = self
            .wkwebview_last_warm_snap_attempt
            .get(&active_key)
            .is_none_or(|t| t.elapsed() >= WARM_SNAP_RETRY_COOLDOWN);
        let needs_warm_snap = visible
            && snap_cooldown_elapsed
            && self
                .session
                .tab_by_id(&active_key)
                .is_some_and(|t| t.preview.image.is_none() && !t.loading);
        let mut requested_warm_snap = false;
        if let Some(wv) = self.wkwebviews.get_mut(&active_key) {
            wv.set_ai_controlling(ai_controlling);
            wv.set_drag_passthrough(self.drag_passthrough);
            wv.set_popover_passthrough(self.popover_passthrough);
            wv.set_allow_first_responder(allow_focus);
            wv.sync_bounds(bounds, visible);
            if needs_warm_snap {
                requested_warm_snap = wv.request_bgra_snapshot();
            }
        }
        if requested_warm_snap {
            self.wkwebview_last_warm_snap_attempt
                .insert(active_key, std::time::Instant::now());
        }
    }

    /// Synchronizes an individual chat-bound floating browser tab's native `WKWebView` into
    /// its floating window canvas bounds without perturbing the right sidebar's active browser tab.
    pub(crate) fn sync_native_wkwebview_for_floating_tab(
        &mut self,
        tab_id: &str,
        window: &mut Window,
        bounds: Bounds<Pixels>,
        visible: bool,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "macos")]
        {
            if Self::is_headless_or_offline_env()
                || self.has_cef_tab(tab_id)
                || self.is_tab_isolated_fingerprint(tab_id)
            {
                return;
            }
            if let Some(addr) = EmbeddedWkWebView::window_parent_ns_view_addr(window) {
                self.wkwebview_host_ns_view = Some(addr);
            }
            if let Some(existing) = self.wkwebviews.get(tab_id) {
                if !existing.matches_window(window) {
                    if let Some(mut old) = self.wkwebviews.remove(tab_id) {
                        let cur = old.current_url();
                        if !cur.trim().is_empty() && !cur.eq_ignore_ascii_case("about:blank") {
                            self.wkwebview_pending_urls.insert(tab_id.to_string(), cur);
                        }
                        old.destroy();
                    }
                    self.wkwebview_listeners.remove(tab_id);
                }
            }
            if !self.wkwebviews.contains_key(tab_id) {
                let cfg = self.build_wkwebview_config_for_tab(tab_id);
                if let Some((mut wv, wakeup_rx)) = EmbeddedWkWebView::attach_with_config(window, cfg)
                {
                    let backend: Arc<dyn BrowserSessionBackend> = wv.backend();
                    wv.set_dom_recording(self.recorder.is_dom_recording);
                    if let Some(&zoom) = self.wkwebview_zooms.get(tab_id) {
                        wv.set_page_zoom(zoom);
                    }
                    self.wkwebviews.insert(tab_id.to_string(), wv);
                    let _ = self
                        .session_registry
                        .register_active_backend(tab_id, backend);
                    self.spawn_wkwebview_listener_for_tab(tab_id.to_string(), wakeup_rx, cx);
                    let approval_pending = self.has_pending_domain_approval_for_session(tab_id);
                    let target_url = if approval_pending {
                        self.wkwebview_pending_urls.remove(tab_id);
                        None
                    } else {
                        self.wkwebview_pending_urls
                            .remove(tab_id)
                            .or_else(|| {
                                self.session
                                    .tab_by_id(tab_id)
                                    .map(|t| t.url.clone())
                                    .filter(|u| !u.trim().is_empty())
                            })
                            .filter(|u| {
                                let t = u.trim();
                                !t.is_empty() && !t.eq_ignore_ascii_case("about:blank")
                            })
                    };
                    if let (Some(wv), Some(url)) =
                        (self.wkwebviews.get_mut(tab_id), target_url.as_deref())
                    {
                        wv.load_url(url);
                    }
                }
            }
            self.drain_wkwebview_events_for_tab(tab_id, cx);
            let tab_ai_controlling = self
                .session_registry
                .get_session(tab_id)
                .is_some_and(|s| matches!(s.control_mode(), BrowserControlMode::AiControlling { .. }));
            let allow_focus = should_allow_wkwebview_user_focus(
                visible,
                self.drag_passthrough,
                self.popover_passthrough,
                self.has_focused_text_input(),
                tab_ai_controlling,
            );
            const WARM_SNAP_RETRY_COOLDOWN: std::time::Duration =
                std::time::Duration::from_secs(3);
            let snap_cooldown_elapsed = self
                .wkwebview_last_warm_snap_attempt
                .get(tab_id)
                .is_none_or(|t| t.elapsed() >= WARM_SNAP_RETRY_COOLDOWN);
            let needs_warm_snap = visible
                && snap_cooldown_elapsed
                && self
                    .session
                    .tab_by_id(tab_id)
                    .is_some_and(|t| t.preview.image.is_none() && !t.loading);
            let mut requested_warm_snap = false;
            if let Some(wv) = self.wkwebviews.get_mut(tab_id) {
                wv.set_ai_controlling(tab_ai_controlling);
                wv.set_drag_passthrough(self.drag_passthrough);
                wv.set_popover_passthrough(self.popover_passthrough);
                wv.set_allow_first_responder(allow_focus);
                wv.sync_bounds(bounds, visible);
                if needs_warm_snap {
                    requested_warm_snap = wv.request_bgra_snapshot();
                }
            }
            if requested_warm_snap {
                self.wkwebview_last_warm_snap_attempt
                    .insert(tab_id.to_string(), std::time::Instant::now());
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (tab_id, window, bounds, visible, cx);
        }
    }
    /// Returns `(viewport_bounds, frame_pixel_size, css_viewport_size)` for Design Mode overlay projection.
    pub(crate) fn cdp_surface_geometry(
        &self,
        cx: &App,
    ) -> Option<(Bounds<Pixels>, (u32, u32), (u32, u32))> {
        let surface = self.cdp_surface.as_ref()?;
        let s = surface.read(cx);
        let bounds = s.viewport_bounds()?;
        let vp_sz = s.viewport_size();
        let img_sz = s.frame_pixel_size().unwrap_or(vp_sz);
        Some((bounds, img_sz, vp_sz))
    }

    pub fn set_on_design_handoff(
        &mut self,
        cb: Arc<dyn Fn(DesignHandoffTarget, bot_browser::DesignModeChatHandoff) + Send + Sync>,
    ) {
        self.on_design_handoff = Some(cb);
    }

    pub fn toggle_design_mode(&mut self, cx: &mut Context<Self>) {
        let next = !self.design_mode.enabled;
        self.set_design_mode_enabled(next, cx);
    }

    pub fn set_design_mode_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.design_mode.enabled == enabled {
            if enabled {
                self.inspector_open = true;
                self.set_inspector_tab(BrowserInspectorTab::Design, cx);
            }
            return;
        }
        self.design_mode.enabled = enabled;
        if enabled {
            self.design_mode.picker_active = true;
            self.design_mode.last_error = None;
            self.inspector_open = true;
            self.set_inspector_tab(BrowserInspectorTab::Design, cx);
        } else {
            self.design_mode.picker_active = false;
            self.design_mode.hover_target = None;
            self.design_mode.last_hover_css_point = None;
        }
        self.sync_cdp_surface_interactivity(cx);
        cx.notify();
    }

    pub fn set_design_picker_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.design_mode.picker_active = active;
        if !active {
            self.design_mode.hover_target = None;
            self.design_mode.last_hover_css_point = None;
        }
        self.sync_cdp_surface_interactivity(cx);
        cx.notify();
    }

    pub fn clear_design_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(prev) = self.design_mode.clear_selection() {
            crate::ui::drop_exclusive_image_app(cx, prev);
        }
        cx.notify();
    }

    fn resolve_design_backend(&self) -> Option<Arc<dyn BrowserSessionBackend>> {
        self.cdp_backend
            .clone()
            .or_else(|| self.active_backend.clone())
    }

    fn apply_design_capture_result(
        &mut self,
        res: Result<bot_browser::DesignModeCapture, String>,
        cx: &mut Context<Self>,
    ) {
        self.design_mode.is_capturing = false;
        match res {
            Ok(capture) => {
                let decoded_preview = capture
                    .cropped_png_bytes
                    .as_deref()
                    .and_then(|bytes| decode_png_to_render_image(bytes).ok());
                if let Some(prev) = self.design_mode.preview_image.take() {
                    crate::ui::drop_exclusive_image_app(cx, prev);
                }
                let selector = capture.selector.clone();
                self.design_mode.apply_capture(capture);
                if let Some((img, dims)) = decoded_preview {
                    self.design_mode.preview_image = Some(img);
                    self.design_mode.preview_dimensions = Some(dims);
                }
                self.design_mode.last_status = Some(format!("Captured element: {selector}"));
                self.inspector_open = true;
                self.inspector_tab = BrowserInspectorTab::Design;
                cx.emit(BrowserWorkspaceEvent::TabsUpdated);
            }
            Err(err) => {
                self.design_mode.last_error = Some(err);
            }
        }
        cx.notify();
    }

    pub fn probe_design_hover_at_window_point(
        &mut self,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if !self.design_mode.enabled || !self.design_mode.picker_active {
            return;
        }
        let Some((bounds, img_sz, vp_sz)) = self.cdp_surface_geometry(cx) else {
            return;
        };
        let (css_x, css_y) = map_point_contain(pos, bounds, img_sz, vp_sz);
        if let Some((prev_x, prev_y)) = self.design_mode.last_hover_css_point {
            if (css_x - prev_x).abs() < 3.0 && (css_y - prev_y).abs() < 3.0 {
                return;
            }
        }
        let Some(backend) = self.resolve_design_backend() else {
            return;
        };
        self.design_mode.last_hover_css_point = Some((css_x, css_y));
        self.design_mode.hover_probe_generation =
            self.design_mode.hover_probe_generation.wrapping_add(1);
        let generation = self.design_mode.hover_probe_generation;
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let result = run_on_tokio(&handle, async move {
                bot_browser::design_mode::probe_element_at_point(backend.as_ref(), css_x, css_y)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.design_mode.hover_probe_generation != generation
                    || !this.design_mode.enabled
                    || !this.design_mode.picker_active
                {
                    return;
                }
                if let Ok(Ok(target)) = result {
                    this.design_mode.hover_target = target;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn capture_design_element_at_window_point(
        &mut self,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some((bounds, img_sz, vp_sz)) = self.cdp_surface_geometry(cx) else {
            self.design_mode.last_error =
                Some("Browser viewport bounds not ready for Design Mode capture".to_string());
            cx.notify();
            return;
        };
        let Some(backend) = self.resolve_design_backend() else {
            self.design_mode.last_error =
                Some("Navigate to a page first to initialize the Rust CDP backend".to_string());
            cx.notify();
            return;
        };
        let (css_x, css_y) = map_point_contain(pos, bounds, img_sz, vp_sz);
        self.design_mode.capture_generation = self.design_mode.capture_generation.wrapping_add(1);
        let generation = self.design_mode.capture_generation;
        self.design_mode.is_capturing = true;
        self.design_mode.last_error = None;
        let opts = bot_browser::DesignModeCaptureOptions::default();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.notify();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let result = run_on_tokio(&handle, async move {
                bot_browser::design_mode::capture_element_at_point(
                    backend.as_ref(),
                    css_x,
                    css_y,
                    &opts,
                )
                .await
                .map_err(|e| e.to_string())
            })
            .await;
            let flat = match result {
                Ok(inner) => inner,
                Err(e) => Err(e),
            };
            let _ = weak.update(app, |this, cx| {
                if this.design_mode.capture_generation != generation {
                    return;
                }
                this.apply_design_capture_result(flat, cx);
            });
        })
        .detach();
    }

    pub fn capture_design_element_by_selector(
        &mut self,
        selector: String,
        cx: &mut Context<Self>,
    ) {
        let trimmed = selector.trim().to_string();
        if trimmed.is_empty() {
            self.design_mode.last_error = Some("Enter a CSS selector to capture".to_string());
            cx.notify();
            return;
        }
        let Some(backend) = self.resolve_design_backend() else {
            self.design_mode.last_error =
                Some("Navigate to a page first to initialize the Rust CDP backend".to_string());
            cx.notify();
            return;
        };
        self.design_mode.capture_generation = self.design_mode.capture_generation.wrapping_add(1);
        let generation = self.design_mode.capture_generation;
        self.design_mode.is_capturing = true;
        self.design_mode.last_error = None;
        let opts = bot_browser::DesignModeCaptureOptions::default();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.notify();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let result = run_on_tokio(&handle, async move {
                bot_browser::design_mode::capture_element_by_selector(
                    backend.as_ref(),
                    &trimmed,
                    &opts,
                )
                .await
                .map_err(|e| e.to_string())
            })
            .await;
            let flat = match result {
                Ok(inner) => inner,
                Err(e) => Err(e),
            };
            let _ = weak.update(app, |this, cx| {
                if this.design_mode.capture_generation != generation {
                    return;
                }
                this.apply_design_capture_result(flat, cx);
            });
        })
        .detach();
    }

    pub fn send_design_capture_to_target(
        &mut self,
        target: DesignHandoffTarget,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let handoff = self.design_mode.build_handoff_payload()?;
        self.design_mode.last_handoff = Some(handoff.clone());
        self.design_mode.last_error = None;

        match &target {
            DesignHandoffTarget::BrowserCopilot => {
                self.recorder.copilot_prompt_draft = handoff.prompt_markdown.clone();
                self.inspector_open = true;
                self.set_inspector_tab(BrowserInspectorTab::Copilot, cx);
                self.design_mode.last_status =
                    Some("Design capture loaded into Browser Copilot draft".to_string());
            }
            DesignHandoffTarget::OrcaBot { .. } => {
                self.design_mode.last_status =
                    Some("Design capture dispatched to Fabushi Agent".to_string());
            }
            DesignHandoffTarget::ActiveChat => {
                self.design_mode.last_status =
                    Some("Design capture dispatched to Active Chat".to_string());
            }
        }

        if let Some(ref cb) = self.on_design_handoff {
            cb(target.clone(), handoff.clone());
        }
        cx.emit(BrowserWorkspaceEvent::SendDesignCaptureToChat { target, handoff });
        cx.notify();
        Ok(())
    }

    /// Persists a real `http://` or `https://` visit into `browser-history.sqlite` across ALL
    /// engines (including macOS native WKWebView and RustCDP), deduplicating consecutive identical
    /// `(url, title)` pairs and skipping loopback/internal URLs.
    fn persist_visit_to_history_store(&mut self, url: &str, title: &str) {
        let trimmed_url = url.trim();
        if !(trimmed_url.starts_with("http://") || trimmed_url.starts_with("https://")) {
            return;
        }
        if let Ok(origin) = NormalizedOrigin::parse(trimmed_url) {
            if bot_browser::browser_sync::is_loopback_cookie_host(origin.host()) {
                return;
            }
        }
        let trimmed_title = title.trim();
        if self
            .last_persisted_history_entry
            .as_ref()
            .is_some_and(|(u, t)| u == trimmed_url && (trimmed_title.is_empty() || t == trimmed_title))
        {
            return;
        }
        self.last_persisted_history_entry =
            Some((trimmed_url.to_string(), trimmed_title.to_string()));
        self.cef_host
            .record_history(trimmed_url, trimmed_title, None);
    }

    /// Rebuilds the in-memory omnibox/home-page history list from the persistent SQLite
    /// `HistoryStore` (called at startup and after cloud sync merges history).
    pub fn hydrate_history_from_store(&mut self, cx: &mut Context<Self>) {
        let visits = self.cef_host.recent_history(BROWSER_HISTORY_LIMIT);
        self.session.history = visits
            .into_iter()
            .map(|v| BrowserHistoryEntry {
                url: v.url,
                title: v.title,
                visits: v.visit_count.min(u32::MAX as u64).max(1) as u32,
            })
            .collect();
        cx.notify();
    }

    /// Returns whether the active tab's current HTTP(S) page is bookmarked.
    pub fn is_current_page_bookmarked(&self) -> bool {
        let cur = if !self.current_url.is_empty() {
            self.current_url.as_str()
        } else {
            self.url_input.as_str()
        };
        let trimmed = cur.trim();
        if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
            return false;
        }
        self.cef_host.is_bookmarked(trimmed)
    }

    /// Toggles the bookmark state of the active tab's HTTP(S) page and emits a `Bookmarks` sync mutation.
    pub fn toggle_current_page_bookmark(&mut self, cx: &mut Context<Self>) {
        let cur = if !self.current_url.is_empty() {
            self.current_url.clone()
        } else {
            self.url_input.clone()
        };
        let trimmed = cur.trim();
        if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
            return;
        }
        let title = self.page_title.trim().to_string();
        let is_zh = self.language_id.starts_with("zh");
        match self.cef_host.toggle_bookmark(trimmed, &title, None) {
            Some((true, _)) => {
                self.status_banner = Some(if is_zh {
                    "已添加到书签并自动同步到账号".to_string()
                } else {
                    "Added to bookmarks (auto-synced to account)".to_string()
                });
                cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                    kind: BrowserDataMutationKind::Bookmarks,
                });
            }
            Some((false, _)) => {
                self.status_banner = Some(if is_zh {
                    "已从书签移除".to_string()
                } else {
                    "Removed from bookmarks".to_string()
                });
                cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                    kind: BrowserDataMutationKind::Bookmarks,
                });
            }
            None => {}
        }
        cx.notify();
    }

    /// Removes a specific bookmarked URL and emits a `Bookmarks` sync mutation.
    pub fn remove_bookmark_url(&mut self, url: &str, cx: &mut Context<Self>) {
        if self.cef_host.remove_bookmark_by_url(url) {
            cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                kind: BrowserDataMutationKind::Bookmarks,
            });
            cx.notify();
        }
    }

    /// Exports user-owned open tabs and recently closed tabs into a portable cloud sync payload.
    pub fn export_synced_tabs_payload(&self, device_name: &str) -> BrowserTabsSyncPayload {
        let now_ms = Utc::now().timestamp_millis();
        let persisted = self.capture_persisted_session_tabs();
        let tabs = persisted
            .tabs
            .into_iter()
            .filter(|t| t.url.starts_with("http://") || t.url.starts_with("https://"))
            .map(|t| SyncedBrowserTab {
                id: t.id,
                url: t.url,
                title: t.title,
                nav_history: t.nav_history,
                nav_index: t.nav_index,
                profile_id: t.profile_id,
                updated_at_ms: now_ms,
            })
            .collect();
        let closed_tabs = persisted
            .closed_tabs
            .into_iter()
            .filter(|t| t.url.starts_with("http://") || t.url.starts_with("https://"))
            .map(|t| SyncedClosedBrowserTab {
                url: t.url,
                title: t.title,
                closed_at_ms: now_ms,
            })
            .collect();
        let payload = BrowserTabsSyncPayload {
            schema_version: bot_browser::browser_sync::BROWSER_SYNC_SCHEMA_VERSION,
            updated_at_ms: now_ms,
            source_device: device_name.to_string(),
            active_tab_id: persisted.active_tab_id,
            tabs,
            closed_tabs,
        };
        bot_browser::browser_sync::sanitize_tabs_payload(payload)
    }

    /// Restores cloud-synced open tabs and recently closed tabs ONLY when this device currently
    /// has no active user web tabs (only the untouched default tab), so live browsing on the
    /// current device is never unexpectedly overwritten.
    pub fn apply_synced_tabs_if_empty(
        &mut self,
        payload: &BrowserTabsSyncPayload,
        cx: &mut Context<Self>,
    ) -> usize {
        let has_real_local_tabs = self.session.tabs.iter().any(|t| {
            let u = t.url.trim();
            (u.starts_with("http://") || u.starts_with("https://")) && u != BROWSER_NEW_TAB_URL
        });
        if has_real_local_tabs && !self.has_only_untouched_default_tab() {
            return 0;
        }
        let clean = bot_browser::browser_sync::sanitize_tabs_payload(payload.clone());
        if clean.tabs.is_empty() && clean.closed_tabs.is_empty() {
            return 0;
        }
        use crate::views::app_shell::tab_session_store::{
            PersistedBrowserSession, PersistedBrowserTab, PersistedClosedBrowserTab,
        };
        let restored_count = clean.tabs.len();
        if clean.tabs.is_empty() {
            for (idx, ct) in clean.closed_tabs.iter().enumerate() {
                if !self.session.closed_tabs.iter().any(|c| c.url == ct.url) {
                    self.session.closed_tabs.push(
                        crate::views::browser::openbot_session::ClosedBrowserTab {
                            url: ct.url.clone(),
                            title: ct.title.clone(),
                            index: idx,
                        },
                    );
                }
            }
            cx.notify();
            return 0;
        }
        let tabs: Vec<PersistedBrowserTab> = clean
            .tabs
            .iter()
            .map(|t| PersistedBrowserTab {
                id: t.id.clone(),
                title: t.title.clone(),
                url: t.url.clone(),
                nav_history: if t.nav_history.is_empty() {
                    vec![t.url.clone()]
                } else {
                    t.nav_history.clone()
                },
                nav_index: t.nav_index,
                profile_id: if t.profile_id.trim().is_empty() {
                    "default".to_string()
                } else {
                    t.profile_id.clone()
                },
                profile_hue: None,
            })
            .collect();
        let user_ids: Vec<String> = tabs.iter().map(|t| t.id.clone()).collect();
        let closed_tabs: Vec<PersistedClosedBrowserTab> = clean
            .closed_tabs
            .iter()
            .enumerate()
            .map(|(idx, ct)| PersistedClosedBrowserTab {
                title: ct.title.clone(),
                url: ct.url.clone(),
                index: idx,
                profile_id: None,
                profile_hue: None,
            })
            .collect();
        let persisted = PersistedBrowserSession {
            tabs,
            active_tab_id: clean.active_tab_id.clone(),
            next_tab_seq: (restored_count as u64).saturating_add(1),
            closed_tabs,
            page_tabs_shown: restored_count > 1,
            inspector_open: self.inspector_open,
            inspector_tab: None,
            user_task_space_tab_ids: user_ids,
        };
        self.restore_persisted_session_tabs(&persisted, cx);
        cx.emit(BrowserWorkspaceEvent::TabsUpdated);
        cx.notify();
        restored_count
    }

    /// Returns all currently active live `BrowserSessionBackend` instances belonging to the
    /// default browser profile (strictly excluding isolated fingerprint profile tabs so cloud
    /// sync never cross-contaminates separate accounts).
    pub fn live_sync_backends(&self) -> Vec<Arc<dyn BrowserSessionBackend>> {
        let mut out: Vec<Arc<dyn BrowserSessionBackend>> = Vec::new();
        let active_key = self
            .session
            .active_tab_id
            .as_deref()
            .unwrap_or(&self.active_session_id);
        if !self.is_tab_isolated_fingerprint(active_key) {
            if let Some(ref b) = self.active_backend {
                let is_pooled_cef = b
                    .cef_surface_target()
                    .is_some_and(|(host, _)| !Arc::ptr_eq(&host, &self.cef_host));
                if !is_pooled_cef {
                    out.push(Arc::clone(b));
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            for (tab_key, wv) in &self.wkwebviews {
                if self.is_tab_isolated_fingerprint(tab_key) {
                    continue;
                }
                let b: Arc<dyn BrowserSessionBackend> = wv.backend();
                if !out.iter().any(|existing| Arc::ptr_eq(existing, &b)) {
                    out.push(b);
                }
            }
        }
        out
    }

    /// Returns `(cef_tab_id, url)` pairs for currently open default-profile CEF HTTP(S) tabs so
    /// sync can export live `localStorage` via `CefEngineHost::send_cdp_async` without touching
    /// isolated fingerprint profile tabs.
    pub fn open_cef_http_tabs(&self) -> Vec<(u64, String)> {
        let mut out = Vec::new();
        for (tab_key, &cef_tid) in &self.tab_cef_ids {
            if self.is_tab_isolated_fingerprint(tab_key) {
                continue;
            }
            if !Arc::ptr_eq(&self.cef_host_for_tab(tab_key), &self.cef_host) {
                continue;
            }
            if let Some(tab) = self.cef_host.tab(cef_tid) {
                if tab
                    .profile_id
                    .as_deref()
                    .is_some_and(Self::is_fingerprint_profile_id)
                {
                    continue;
                }
                let u = tab.url.trim();
                if u.starts_with("http://") || u.starts_with("https://") {
                    out.push((cef_tid, u.to_string()));
                }
            }
        }
        out
    }

    /// Returns per-fingerprint-profile `(cef_tab_id, url)` pairs for currently open HTTP(S) tabs
    /// inside isolated fingerprint profile CEF hosts so sync can export their `localStorage`.
    pub fn open_fingerprint_cef_http_tabs(
        &self,
    ) -> std::collections::HashMap<String, Vec<(u64, String)>> {
        let mut out: std::collections::HashMap<String, Vec<(u64, String)>> =
            std::collections::HashMap::new();
        for (tab_key, &cef_tid) in &self.tab_cef_ids {
            let pid = self.tab_profile_id(tab_key);
            if !Self::is_fingerprint_profile_id(&pid) {
                continue;
            }
            let host = self.cef_host_for_tab(tab_key);
            if let Some(tab) = host.tab(cef_tid) {
                let u = tab.url.trim();
                if u.starts_with("http://") || u.starts_with("https://") {
                    out.entry(pid).or_default().push((cef_tid, u.to_string()));
                }
            }
        }
        out
    }

    /// Applies cloud-synced cookies and `localStorage` into the active browser engines (CEF 156,
    /// macOS native WKWebView, RustCDP) and schedules deferred injection for origins visited later.
    pub fn apply_synced_cookies_and_storage(
        &mut self,
        cookies: Vec<BrowserCookie>,
        local_storage: LocalStorageMap,
        cx: &mut Context<Self>,
    ) {
        if !local_storage.is_empty() {
            for (origin, entries) in local_storage {
                if entries.is_empty() {
                    continue;
                }
                let dst = self.synced_local_storage_cache.entry(origin.clone()).or_default();
                let mut changed = false;
                for (k, v) in entries {
                    if dst.get(&k) != Some(&v) {
                        dst.insert(k, v);
                        changed = true;
                    }
                }
                if changed {
                    self.hydrated_local_storage_origins.remove(&origin);
                }
            }
        }

        let cookies = bot_browser::browser_sync::sanitize_sync_cookies(&cookies, Utc::now().timestamp());
        if !cookies.is_empty() {
            let cef_host = Arc::clone(&self.cef_host);
            let wire_cookies = browser_cookies_to_wire_cookies(&cookies);
            let live_backends = self.live_sync_backends();
            let cookies_for_backends = cookies.clone();
            let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());

            #[cfg(target_os = "macos")]
            {
                if self.wkwebviews.is_empty() {
                    self.pending_profile_cookie_restore = true;
                    match self.pending_wkwebview_cookies.as_mut() {
                        Some((existing, _)) => existing.extend(cookies.clone()),
                        None => self.pending_wkwebview_cookies = Some((cookies.clone(), None)),
                    }
                }
            }

            if !wire_cookies.is_empty() && !cef_host.is_connected() {
                cef_host.queue_synced_cookies(wire_cookies.clone());
            }

            cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
                let _ = run_on_tokio(&handle, async move {
                    if !wire_cookies.is_empty() {
                        if cef_host.is_connected() {
                            let _ = cef_host.heal_poisoned_profile_cookies_once_async().await;
                            let _ = cef_host.import_profile_cookies_async(wire_cookies).await;
                        } else {
                            cef_host.queue_synced_cookies(wire_cookies);
                        }
                    }
                    for backend in live_backends {
                        let _ = backend.import_cookies(&cookies_for_backends).await;
                    }
                })
                .await;
            })
            .detach();
        }

        // If a default-profile HTTP(S) page is already open and matches synced localStorage,
        // inject immediately (never inject default-profile storage into isolated fingerprint tabs).
        let active_key = self
            .session
            .active_tab_id
            .clone()
            .unwrap_or_else(|| self.active_session_id.clone());
        if self.is_tab_isolated_fingerprint(&active_key) {
            return;
        }
        let cur_url = if !self.current_url.is_empty() {
            self.current_url.clone()
        } else {
            self.url_input.clone()
        };
        if cur_url.starts_with("http://") || cur_url.starts_with("https://") {
            self.maybe_inject_synced_local_storage_for_url(&cur_url, cx);
        }
    }

    /// Applies cloud-synced cookies and `localStorage` strictly for one isolated fingerprint
    /// `profile_id` without ever touching the default profile or other fingerprint profiles.
    pub fn apply_synced_fingerprint_profile_session(
        &mut self,
        profile_id: &str,
        cookies: Vec<BrowserCookie>,
        local_storage: LocalStorageMap,
        cx: &mut Context<Self>,
    ) {
        let pid = profile_id.trim();
        if !Self::is_fingerprint_profile_id(pid) {
            return;
        }
        if !local_storage.is_empty() {
            let profile_cache = self
                .synced_local_storage_by_profile
                .entry(pid.to_owned())
                .or_default();
            let hydrated = self
                .hydrated_local_storage_origins_by_profile
                .entry(pid.to_owned())
                .or_default();
            for (origin, entries) in local_storage {
                if entries.is_empty() {
                    continue;
                }
                let dst = profile_cache.entry(origin.clone()).or_default();
                let mut changed = false;
                for (k, v) in entries {
                    if dst.get(&k) != Some(&v) {
                        dst.insert(k, v);
                        changed = true;
                    }
                }
                if changed {
                    hydrated.remove(&origin);
                }
            }
        }

        let cookies =
            bot_browser::browser_sync::sanitize_sync_cookies(&cookies, Utc::now().timestamp());
        if !cookies.is_empty() {
            if let Some(ref pool) = self.cef_host_pool {
                if let Some(fp_host) = pool.get_host(pid) {
                    let wire_cookies = browser_cookies_to_wire_cookies(&cookies);
                    if !wire_cookies.is_empty() {
                        if fp_host.is_connected() {
                            let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
                            cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
                                let _ = run_on_tokio(&handle, async move {
                                    let _ = fp_host.heal_poisoned_profile_cookies_once_async().await;
                                    let _ = fp_host.import_profile_cookies_async(wire_cookies).await;
                                })
                                .await;
                            })
                            .detach();
                        } else {
                            fp_host.queue_synced_cookies(wire_cookies);
                        }
                    }
                }
            }
        }

        let active_key = self
            .session
            .active_tab_id
            .clone()
            .unwrap_or_else(|| self.active_session_id.clone());
        if self.tab_profile_id(&active_key) == pid {
            let cur_url = if !self.current_url.is_empty() {
                self.current_url.clone()
            } else {
                self.url_input.clone()
            };
            if cur_url.starts_with("http://") || cur_url.starts_with("https://") {
                self.maybe_inject_synced_local_storage_for_fingerprint_url(pid, &cur_url, cx);
            }
        }
    }

    /// Reloads fingerprint profile list into `FingerprintStudioState` after a cloud sync pull.
    pub fn refresh_fingerprint_profiles_from_disk(&mut self, cx: &mut Context<Self>) {
        if let Some(mgr) = self.fingerprint_manager.clone() {
            let _ = self
                .fingerprint
                .sync_from_manager(&mgr, &self.active_profile_id);
            cx.notify();
        }
    }

    /// Clears cached cloud-synced `localStorage` and pending WKWebView restore cookies when the
    /// user explicitly clears all browsing data.
    pub fn clear_synced_local_storage_cache(&mut self) {
        self.synced_local_storage_cache.clear();
        self.hydrated_local_storage_origins.clear();
        #[cfg(target_os = "macos")]
        {
            self.pending_wkwebview_cookies = None;
            self.pending_profile_cookie_restore = false;
        }
    }

    /// Injects cached cloud-synced `localStorage` entries for `url`'s normalized origin once per
    /// session when a default-profile page finishes loading (supports WKWebView, RustCDP, and
    /// default-profile CEF 156; strictly skipped for isolated fingerprint profile tabs).
    fn maybe_inject_synced_local_storage_for_url(&mut self, url: &str, cx: &mut Context<Self>) {
        let active_key = self
            .session
            .active_tab_id
            .as_deref()
            .unwrap_or(&self.active_session_id);
        if self.is_tab_isolated_fingerprint(active_key) {
            return;
        }
        let Ok(origin) = NormalizedOrigin::parse(url) else {
            return;
        };
        let origin_str = origin.as_str().to_string();
        if self.hydrated_local_storage_origins.contains(&origin_str) {
            return;
        }
        let Some(entries) = self.synced_local_storage_cache.get(&origin_str).cloned() else {
            return;
        };
        if entries.is_empty() {
            return;
        }
        self.hydrated_local_storage_origins
            .insert(origin_str.clone());

        let mut single_origin_map = LocalStorageMap::new();
        single_origin_map.insert(origin_str.clone(), entries.clone());
        let backend_opt = self.active_backend.clone().filter(|b| {
            !b.cef_surface_target()
                .is_some_and(|(host, _)| !Arc::ptr_eq(&host, &self.cef_host))
        });
        let cef_target = (self.active_engine == BrowserEngineKind::CefEngine)
            .then(|| self.active_cef_tab_target())
            .flatten()
            .filter(|(host, _)| Arc::ptr_eq(host, &self.cef_host));
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());

        cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
            let _ = run_on_tokio(&handle, async move {
                if let Some(backend) = backend_opt {
                    if backend.import_local_storage(&single_origin_map).await.is_ok() {
                        return;
                    }
                }
                if let Some((cef_host, cef_tid)) = cef_target {
                    if let Ok(entries_json) = serde_json::to_string(&entries) {
                        let safe_json = entries_json
                            .replace('\u{2028}', "\\u2028")
                            .replace('\u{2029}', "\\u2029");
                        let expected_origin =
                            serde_json::to_string(&origin_str).unwrap_or_else(|_| "\"\"".into());
                        let script = format!(
                            r#"(() => {{
  if (window.location.origin !== {expected_origin}) return 0;
  const entries = {safe_json};
  let n = 0;
  for (const [k, v] of Object.entries(entries)) {{
    if (window.localStorage.getItem(k) === null) {{
      window.localStorage.setItem(k, String(v));
      n++;
    }}
  }}
  return n;
}})()"#
                        );
                        let _ = cef_host
                            .send_cdp_async(
                                cef_tid,
                                "Runtime.evaluate",
                                serde_json::json!({
                                    "expression": script,
                                    "returnByValue": true
                                }),
                            )
                            .await;
                    }
                }
            })
            .await;
        })
        .detach();
    }

    /// Injects cached cloud-synced `localStorage` strictly for isolated fingerprint `profile_id`
    /// when a tab belonging to that profile finishes loading on `url`.
    fn maybe_inject_synced_local_storage_for_fingerprint_url(
        &mut self,
        profile_id: &str,
        url: &str,
        cx: &mut Context<Self>,
    ) {
        let pid = profile_id.trim();
        if !Self::is_fingerprint_profile_id(pid) {
            return;
        }
        let Ok(origin) = NormalizedOrigin::parse(url) else {
            return;
        };
        let origin_str = origin.as_str().to_string();
        if self
            .hydrated_local_storage_origins_by_profile
            .get(pid)
            .is_some_and(|set| set.contains(&origin_str))
        {
            return;
        }
        // Lazily warm cache from per-profile BrowserProfileStore on disk if not yet cached in memory.
        if !self.synced_local_storage_by_profile.contains_key(pid) {
            let loaded = BrowserProfileStore::new(&self.data_dir)
                .load_local_storage(pid, None)
                .unwrap_or_default();
            self.synced_local_storage_by_profile
                .insert(pid.to_owned(), loaded);
        }
        let Some(entries) = self
            .synced_local_storage_by_profile
            .get(pid)
            .and_then(|m| m.get(&origin_str))
            .cloned()
        else {
            return;
        };
        if entries.is_empty() {
            return;
        }
        let Some((cef_host, cef_tid)) = self.active_cef_tab_target() else {
            return;
        };
        if Arc::ptr_eq(&cef_host, &self.cef_host) {
            return;
        }
        self.hydrated_local_storage_origins_by_profile
            .entry(pid.to_owned())
            .or_default()
            .insert(origin_str.clone());

        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
            let _ = run_on_tokio(&handle, async move {
                if let Ok(entries_json) = serde_json::to_string(&entries) {
                    let safe_json = entries_json
                        .replace('\u{2028}', "\\u2028")
                        .replace('\u{2029}', "\\u2029");
                    let expected_origin =
                        serde_json::to_string(&origin_str).unwrap_or_else(|_| "\"\"".into());
                    let script = format!(
                        r#"(() => {{
  if (window.location.origin !== {expected_origin}) return 0;
  const entries = {safe_json};
  let n = 0;
  for (const [k, v] of Object.entries(entries)) {{
    if (window.localStorage.getItem(k) === null) {{
      window.localStorage.setItem(k, String(v));
      n++;
    }}
  }}
  return n;
}})()"#
                    );
                    let _ = cef_host
                        .send_cdp_async(
                            cef_tid,
                            "Runtime.evaluate",
                            serde_json::json!({
                                "expression": script,
                                "returnByValue": true
                            }),
                        )
                        .await;
                }
            })
            .await;
        })
        .detach();
    }

    /// Loads saved logins (`CredentialMeta` only, no secrets) from `CredentialVault` for the
    /// active tab's normalized origin to populate the Saved Logins popover.
    pub fn refresh_saved_logins_for_current_origin(&mut self, cx: &mut Context<Self>) {
        let cur = if !self.current_url.is_empty() {
            self.current_url.clone()
        } else {
            self.url_input.clone()
        };
        let Ok(origin) = NormalizedOrigin::parse(&cur) else {
            self.saved_logins_cache_origin = None;
            self.saved_logins_cache.clear();
            cx.notify();
            return;
        };
        let origin_str = origin.as_str().to_string();
        let orch = self.orchestrator.clone();
        let unlocked_key = self.unlocked_vault_key.clone();
        let data_dir = self.data_dir.clone();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        self.saved_login_error = None;

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let origin_for_task = origin_str.clone();
            let res = run_on_tokio(&handle, async move {
                tokio::task::spawn_blocking(move || -> Result<Vec<CredentialMeta>, String> {
                    if let Some(orch) = orch {
                        return orch
                            .vault()
                            .list_for_origin(&origin_for_task)
                            .map_err(|e| e.to_string());
                    }
                    if let Some(key) = unlocked_key {
                        let vault = CredentialVault::open(data_dir.join("vault.db"), key.as_ref())
                            .map_err(|e| e.to_string())?;
                        return vault
                            .list_for_origin(&origin_for_task)
                            .map_err(|e| e.to_string());
                    }
                    Ok(Vec::new())
                })
                .await
                .map_err(|e| e.to_string())?
            })
            .await;

            let _ = weak.update(app, |this, cx| {
                match res {
                    Ok(Ok(metas)) => {
                        this.saved_logins_cache_origin = Some(origin_str);
                        this.saved_logins_cache = metas;
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.saved_login_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Saves the drafted username & password for the current page origin into `CredentialVault`,
    /// clears the password draft immediately, and emits `BrowserDataMutated(Credentials)`.
    pub fn save_current_origin_login(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.language_id.starts_with("zh");
        let cur = if !self.current_url.is_empty() {
            self.current_url.clone()
        } else {
            self.url_input.clone()
        };
        let Ok(origin) = NormalizedOrigin::parse(&cur) else {
            self.saved_login_error = Some(if is_zh {
                "仅支持为 HTTP/HTTPS 网站保存密码".to_string()
            } else {
                "Saved logins are only supported for HTTP/HTTPS sites".to_string()
            });
            cx.notify();
            return;
        };
        let username = self.opencode_ui.save_login_username_draft.trim().to_string();
        let password = zeroize::Zeroizing::new(std::mem::take(
            &mut self.opencode_ui.save_login_password_draft,
        ));
        if username.is_empty() || password.is_empty() {
            self.saved_login_error = Some(if is_zh {
                "请输入用户名和密码".to_string()
            } else {
                "Enter both username and password".to_string()
            });
            cx.notify();
            return;
        }
        let origin_str = origin.as_str().to_string();
        let orch = self.orchestrator.clone();
        let unlocked_key = self.unlocked_vault_key.clone();
        let data_dir = self.data_dir.clone();
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());
        self.saved_login_error = None;
        self.saved_login_status = None;

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let origin_for_task = origin_str.clone();
            let res = run_on_tokio(&handle, async move {
                tokio::task::spawn_blocking(move || -> Result<Vec<CredentialMeta>, String> {
                    if let Some(orch) = orch {
                        orch.vault()
                            .store_credential(
                                &origin_for_task,
                                &username,
                                password.as_str(),
                                None,
                                None,
                                None,
                            )
                            .map_err(|e| e.to_string())?;
                        return orch
                            .vault()
                            .list_for_origin(&origin_for_task)
                            .map_err(|e| e.to_string());
                    }
                    if let Some(key) = unlocked_key {
                        let vault = CredentialVault::open(data_dir.join("vault.db"), key.as_ref())
                            .map_err(|e| e.to_string())?;
                        vault
                            .store_credential(
                                &origin_for_task,
                                &username,
                                password.as_str(),
                                None,
                                None,
                                None,
                            )
                            .map_err(|e| e.to_string())?;
                        return vault
                            .list_for_origin(&origin_for_task)
                            .map_err(|e| e.to_string());
                    }
                    Err("CredentialVault is locked or unavailable".to_string())
                })
                .await
                .map_err(|e| e.to_string())?
            })
            .await;

            let _ = weak.update(app, |this, cx| {
                let is_zh = this.language_id.starts_with("zh");
                match res {
                    Ok(Ok(metas)) => {
                        this.saved_logins_cache_origin = Some(origin_str);
                        this.saved_logins_cache = metas;
                        this.opencode_ui.save_login_username_draft.clear();
                        this.opencode_ui.save_login_password_draft.clear();
                        this.saved_login_error = None;
                        this.saved_login_status = Some(if is_zh {
                            "已加密保存并自动同步到账号".to_string()
                        } else {
                            "Encrypted, saved, and queued for account sync".to_string()
                        });
                        cx.emit(BrowserWorkspaceEvent::BrowserDataMutated {
                            kind: BrowserDataMutationKind::Credentials,
                        });
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.saved_login_status = None;
                        this.saved_login_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Decrypts a saved credential bound to the active tab's exact origin and autofills the
    /// page's visible login form inputs (origin-checked inside the page as well).
    pub fn autofill_saved_login(&mut self, credential_id: String, cx: &mut Context<Self>) {
        let cur = if !self.current_url.is_empty() {
            self.current_url.clone()
        } else {
            self.url_input.clone()
        };
        let Ok(origin) = NormalizedOrigin::parse(&cur) else {
            return;
        };
        let origin_str = origin.as_str().to_string();
        let orch = self.orchestrator.clone();
        let unlocked_key = self.unlocked_vault_key.clone();
        let data_dir = self.data_dir.clone();
        let backend_opt = self.active_backend.clone();
        let cef_target = (self.active_engine == BrowserEngineKind::CefEngine)
            .then(|| self.active_cef_tab_id())
            .flatten()
            .map(|tid| (Arc::clone(&self.cef_host), tid));
        let handle = resolve_browser_tokio_handle(self.tokio_handle.as_ref());

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let origin_for_decrypt = origin_str.clone();
                let secret = tokio::task::spawn_blocking(move || {
                    if let Some(orch) = orch {
                        return orch
                            .vault()
                            .decrypt_for_origin(&credential_id, &origin_for_decrypt, None)
                            .map_err(|e| e.to_string());
                    }
                    if let Some(key) = unlocked_key {
                        let vault = CredentialVault::open(data_dir.join("vault.db"), key.as_ref())
                            .map_err(|e| e.to_string())?;
                        return vault
                            .decrypt_for_origin(&credential_id, &origin_for_decrypt, None)
                            .map_err(|e| e.to_string());
                    }
                    Err("CredentialVault is locked".to_string())
                })
                .await
                .map_err(|e| e.to_string())??;

                let origin_json =
                    serde_json::to_string(&origin_str).map_err(|e| e.to_string())?;
                let user_json = zeroize::Zeroizing::new(
                    serde_json::to_string(secret.username.as_str()).map_err(|e| e.to_string())?,
                );
                let pass_json = zeroize::Zeroizing::new(
                    serde_json::to_string(secret.password.as_str()).map_err(|e| e.to_string())?,
                );
                let user_lit = user_json.as_str();
                let pass_lit = pass_json.as_str();
                let script = zeroize::Zeroizing::new(format!(
                    r#"(() => {{
  if (window.location.origin !== {origin_json}) return false;
  const setNative = (el, val) => {{
    if (!el) return false;
    const proto = Object.getPrototypeOf(el);
    const desc = Object.getOwnPropertyDescriptor(proto, 'value');
    if (desc && desc.set) desc.set.call(el, val); else el.value = val;
    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
    return true;
  }};
  const visible = (el) => el && !el.disabled && el.offsetParent !== null;
  const passEl = Array.from(document.querySelectorAll('input[type="password"]')).find(visible)
    || document.querySelector('input[type="password"]');
  const userEl = Array.from(document.querySelectorAll('input[type="email"], input[type="text"], input[name*="user" i], input[name*="mail" i], input[name*="login" i], input[autocomplete="username"]')).find(visible);
  let filled = false;
  if (userEl) filled = setNative(userEl, {user_lit}) || filled;
  if (passEl) filled = setNative(passEl, {pass_lit}) || filled;
  return filled;
}})()"#
                ));
                let mut ok = false;
                if let Some(backend) = backend_opt {
                    if let Ok(val) = backend.eval_js(&script).await {
                        ok = val.as_bool().unwrap_or(true);
                    }
                }
                if !ok {
                    if let Some((cef_host, cef_tid)) = cef_target {
                        if let Ok(val) = cef_host
                            .send_cdp_async(
                                cef_tid,
                                "Runtime.evaluate",
                                serde_json::json!({
                                    "expression": script.as_str(),
                                    "returnByValue": true
                                }),
                            )
                            .await
                        {
                            ok = val
                                .pointer("/result/value")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(true);
                        }
                    }
                }
                Ok::<bool, String>(ok)
            })
            .await;

            let _ = weak.update(app, |this, cx| {
                let is_zh = this.language_id.starts_with("zh");
                match res {
                    Ok(Ok(true)) => {
                        this.saved_login_error = None;
                        this.saved_login_status = Some(if is_zh {
                            "已自动填充登录表单".to_string()
                        } else {
                            "Autofilled login form".to_string()
                        });
                        this.opencode_ui.saved_logins_popover_open = false;
                    }
                    Ok(Ok(false)) => {
                        this.saved_login_error = Some(if is_zh {
                            "当前页面未检测到可填充的登录输入框".to_string()
                        } else {
                            "No visible login inputs found on this page".to_string()
                        });
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.saved_login_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl EventEmitter<BrowserWorkspaceEvent> for BrowserWorkspace {}

impl Focusable for BrowserWorkspace {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BrowserWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(ref surface) = self.cef_surface {
            let surf_id = surface.entity_id();
            let win_id = window.window_handle().window_id();
            let needs_focus_sub = self
                ._cef_focus_subscription
                .as_ref()
                .is_none_or(|(eid, wid, _)| *eid != surf_id || *wid != win_id);
            if needs_focus_sub {
                let surf_focus = surface.read(cx).focus_handle(cx);
                let sub = cx.on_focus_in(&surf_focus, window, |this, _window, cx| {
                    if !this.is_workspace_occluded() && this.active_input != ActiveBrowserInput::None {
                        this.assign_active_input(ActiveBrowserInput::None);
                        cx.notify();
                    }
                });
                self._cef_focus_subscription = Some((surf_id, win_id, sub));
            }
        } else {
            self._cef_focus_subscription = None;
        }
        if let Some(ref surface) = self.cdp_surface {
            let surf_id = surface.entity_id();
            let win_id = window.window_handle().window_id();
            let needs_focus_sub = self
                ._cdp_focus_subscription
                .as_ref()
                .is_none_or(|(eid, wid, _)| *eid != surf_id || *wid != win_id);
            if needs_focus_sub {
                let surf_focus = surface.read(cx).focus_handle(cx);
                let sub = cx.on_focus_in(&surf_focus, window, |this, _window, cx| {
                    if !this.is_workspace_occluded() && this.active_input != ActiveBrowserInput::None {
                        this.assign_active_input(ActiveBrowserInput::None);
                        cx.notify();
                    }
                });
                self._cdp_focus_subscription = Some((surf_id, win_id, sub));
            }
        } else {
            self._cdp_focus_subscription = None;
        }
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let is_zh = lang.starts_with("zh");
        #[cfg(target_os = "macos")]
        let occluded = self.is_occluded();
        #[cfg(target_os = "macos")]
        let popover_covered = self.has_covering_popover();

        let inspector_body: AnyElement = match self.inspector_tab {
            BrowserInspectorTab::Copilot => render_copilot_tab(self, pal, &lang, cx),
            BrowserInspectorTab::Recorder => render_recorder_tab(self, pal, &lang, cx),
            BrowserInspectorTab::Session => render_fingerprint_or_session_tab(self, pal, &lang, cx),
            BrowserInspectorTab::Store => render_store_tab(self, pal, &lang, cx),
            BrowserInspectorTab::Design => render_design_mode_tab(self, pal, &lang, cx),
        };

        let is_live_native_wkwebview = self.active_engine == BrowserEngineKind::WkWebView
            && cfg!(target_os = "macos")
            && !Self::is_headless_or_offline_env();

        let cached_preview = self
            .session
            .active_tab()
            .and_then(|t| t.preview.image.clone());

        let viewport_element: AnyElement = if self.active_engine == BrowserEngineKind::CefEngine {
            let cef_tab = self.active_cef_tab_state();
            let engine_status = self.active_cef_host().status();
            let modal_overlay = self.render_opencode_modals(&ob, is_zh, cx);

            let body: AnyElement = if let Some(ref tab) = cef_tab {
                if let Some(ref load_err) = tab.load_error {
                    if !tab.loading {
                        self.render_opencode_load_failure_page(load_err, &tab.url, &ob, is_zh, cx)
                    } else if let Some(ref surface) = self.cef_surface {
                        surface.clone().into_any_element()
                    } else {
                        self.render_opencode_home_page(&ob, is_zh, cx)
                    }
                } else if tab.is_blank()
                    && matches!(
                        engine_status,
                        EngineStatus::Ready | EngineStatus::Connecting | EngineStatus::Installed
                    )
                {
                    self.render_opencode_home_page(&ob, is_zh, cx)
                } else if let Some(ref surface) = self.cef_surface {
                    surface.clone().into_any_element()
                } else {
                    self.render_opencode_home_page(&ob, is_zh, cx)
                }
            } else if let Some(ref surface) = self.cef_surface {
                surface.clone().into_any_element()
            } else {
                self.render_opencode_home_page(&ob, is_zh, cx)
            };

            div()
                .id("browser-cef-viewport-host")
                .relative()
                .flex_1()
                .size_full()
                .min_h(px(0.0))
                .overflow_hidden()
                .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                    let had_popovers = this.close_all_browser_popovers();
                    if this.active_input != ActiveBrowserInput::None {
                        this.assign_active_input(ActiveBrowserInput::None);
                        cx.notify();
                    } else if had_popovers {
                        cx.notify();
                    }
                }))
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    if !this.is_workspace_occluded() && this.is_cdp_viewport_focused(window, cx) {
                        let key = ev.keystroke.key.as_str();
                        let mods = ev.keystroke.modifiers;
                        let is_plain =
                            crate::views::browser::engine_surface::is_plain_printable_browser_key(
                                key,
                                mods,
                                ev.keystroke.key_char.as_deref(),
                            );
                        let is_chrome = crate::views::browser::resolve_browser_view_command(
                            key,
                            mods,
                            crate::views::browser::BrowserShortcutPlatform::current(),
                        )
                        .is_some();
                        if !is_plain && !is_chrome {
                            cx.stop_propagation();
                        }
                    }
                }))
                .child(body)
                .when_some(self.render_agent_cursor_overlay(&ob, cx), |host, cursor| {
                    host.child(cursor)
                })
                .when_some(modal_overlay, |host, modal| host.child(modal))
                .when(self.design_mode.enabled, |host| {
                    host.child(render_design_mode_overlay(self, pal, &lang, cx))
                })
                .into_any_element()
        } else if is_live_native_wkwebview {
            #[cfg(target_os = "macos")]
            {
                let entity = cx.entity().clone();
                let show_native = !occluded && !popover_covered;
                div()
                    .id("browser-wkwebview-host")
                    .relative()
                    .flex_1()
                    .size_full()
                    .bg(ob.bg_canvas())
                    .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                        let had_popovers = this.close_all_browser_popovers();
                        if this.active_input != ActiveBrowserInput::None {
                            this.assign_active_input(ActiveBrowserInput::None);
                            cx.notify();
                        } else if had_popovers {
                            cx.notify();
                        }
                    }))
                    .when(!show_native, |host| {
                        host.when_some(cached_preview.clone(), |h, preview_img| {
                            h.child(
                                img(preview_img)
                                    .w_full()
                                    .h_full()
                                    .object_fit(ObjectFit::Cover),
                            )
                        })
                    })
                    .child(
                        canvas(
                            |bounds, _, _| bounds,
                            move |bounds, _, window, cx| {
                                entity.update(cx, |this, wcx| {
                                    this.sync_native_wkwebview(window, bounds, show_native, wcx);
                                });
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .into_any_element()
            }
            #[cfg(not(target_os = "macos"))]
            {
                div().flex_1().into_any_element()
            }
        } else if let Some(ref surface) = self.cdp_surface {
            div()
                .id("browser-cdp-viewport-host")
                .relative()
                .flex_1()
                .size_full()
                .min_h(px(0.0))
                .overflow_hidden()
                .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                    let had_popovers = this.close_all_browser_popovers();
                    if this.active_input != ActiveBrowserInput::None {
                        this.assign_active_input(ActiveBrowserInput::None);
                        cx.notify();
                    } else if had_popovers {
                        cx.notify();
                    }
                }))
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    if !this.is_workspace_occluded() && this.is_cdp_viewport_focused(window, cx) {
                        let key = ev.keystroke.key.as_str();
                        let mods = ev.keystroke.modifiers;
                        let is_plain =
                            crate::views::browser::engine_surface::is_plain_printable_browser_key(
                                key,
                                mods,
                                ev.keystroke.key_char.as_deref(),
                            );
                        let is_chrome = crate::views::browser::resolve_browser_view_command(
                            key,
                            mods,
                            crate::views::browser::BrowserShortcutPlatform::current(),
                        )
                        .is_some();
                        if !is_plain && !is_chrome {
                            cx.stop_propagation();
                        }
                    }
                }))
                .child(surface.clone())
                .when_some(self.render_agent_cursor_overlay(&ob, cx), |host, cursor| {
                    host.child(cursor)
                })
                .when(self.design_mode.enabled, |host| {
                    host.child(render_design_mode_overlay(self, pal, &lang, cx))
                })
                .into_any_element()
        } else {
            let active_url = self
                .session
                .active_tab()
                .map(|t| t.url.clone())
                .unwrap_or_else(|| self.url_input.clone());
            let host_str = browser_display_url(&active_url);
            div()
                .id("browser-empty-viewport")
                .flex_1()
                .size_full()
                .bg(ob.bg_canvas())
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                    if this.close_all_browser_popovers() {
                        cx.notify();
                    }
                }))
                .when_some(cached_preview, |el, preview_img| {
                    el.child(
                        img(preview_img)
                            .w_full()
                            .h_full()
                            .object_fit(ObjectFit::Contain),
                    )
                })
                .when(self.session.active_tab().is_none_or(|t| t.preview.image.is_none()), |el| {
                    el.child(crate::views::browser::openbot_browser_chrome::openbot_browser_icon(
                        crate::views::browser::openbot_browser_chrome::OpenBotBrowserIcon::Globe2,
                        32.0,
                        ob.text_muted(),
                    ))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(ob.text_secondary())
                            .child(if host_str.is_empty() {
                                if is_zh {
                                    "在上方输入网址或搜索词开始浏览".to_string()
                                } else {
                                    "Enter a URL or search above to browse".to_string()
                                }
                            } else {
                                host_str
                            }),
                    )
                })
                .into_any_element()
        };

        let subagent_banners = self.render_agent_takeover_and_dialog_banners(&ob, is_zh, cx);
        let viewport_with_banners: AnyElement = if let Some(banners) = subagent_banners {
            div()
                .flex_1()
                .size_full()
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(banners)
                .child(viewport_element)
                .into_any_element()
        } else {
            viewport_element
        };

        let viewport_width_px = f32::from(window.viewport_size().width).max(320.0);
        self.render_openbot_full_view(
            viewport_with_banners,
            inspector_body,
            !is_live_native_wkwebview,
            viewport_width_px,
            cx,
        )
    }
}

#[cfg(test)]
mod wire_cookie_conversion_tests {
    use super::BrowserWorkspace;

    #[std::prelude::v1::test]
    fn test_wire_cookie_to_browser_cookie_preserves_attributes() {
        let wc = bot_browser::engine::WireCookie {
            name: "SID".to_string(),
            value: "secret-val".to_string(),
            host: ".google.com".to_string(),
            path: String::new(),
            secure: true,
            http_only: true,
            same_site: bot_browser::engine::CookieSameSite::NoRestriction,
            expires: Some(1_893_456_000.4),
        };
        let bc = BrowserWorkspace::wire_cookie_to_browser_cookie(&wc);
        assert_eq!(bc.name, "SID");
        assert_eq!(bc.value, "secret-val");
        assert_eq!(bc.domain, ".google.com");
        assert_eq!(bc.path, "/");
        assert!(bc.secure);
        assert!(bc.http_only);
        assert!(!bc.host_only);
        assert!(!bc.session);
        assert_eq!(bc.same_site, Some(bot_browser::SameSitePolicy::None));
        assert_eq!(bc.expires, Some(1_893_456_000));

        let session_wc = bot_browser::engine::WireCookie {
            name: "host_tok".to_string(),
            value: "v2".to_string(),
            host: "gemini.google.com".to_string(),
            path: "/app".to_string(),
            secure: false,
            http_only: false,
            same_site: bot_browser::engine::CookieSameSite::Strict,
            expires: None,
        };
        let sbc = BrowserWorkspace::wire_cookie_to_browser_cookie(&session_wc);
        assert!(sbc.host_only);
        assert!(sbc.session);
        assert_eq!(sbc.path, "/app");
        assert_eq!(sbc.same_site, Some(bot_browser::SameSitePolicy::Strict));
        assert_eq!(sbc.expires, None);
    }
}

