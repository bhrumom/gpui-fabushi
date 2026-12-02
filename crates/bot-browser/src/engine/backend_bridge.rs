//! Bridges [`CefEngineHost`] into `bot-browser`'s [`CdpTransport`] and [`BrowserSessionBackend`]
//! traits so all Hermes AI tools, Script Replay, Design Mode, Credential Vault auto-fill, and
//! QR assist cards run natively on the OpenCode CEF 156 sidecar.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::backend::{
    ActionOutcome, BrowserHealthReport, BrowserHealthState, BrowserPerformanceMetrics,
    BrowserSessionBackend, CdpBrowserBackend, KeyEventKind, KeyInputEvent, NavigationResult,
    PointerButton, PointerEventKind, PointerInputEvent,
};
use crate::cdp::{CdpBridge, CdpTransport};
use crate::engine::host::CefEngineHost;
use crate::engine::installer::locate_installed_engine;
use crate::engine::protocol::{
    CookieSameSite, MOD_ALT, MOD_CMD, MOD_CTRL, MOD_SHIFT, PointerBtn, WireCookie,
};
use crate::orchestrator::SessionTransportFactory;
use crate::types::{
    BotBrowserError, BotBrowserEvent, BrowserBackendKind, BrowserCookie, BrowserSnapshot,
    NormalizedOrigin, SemanticLocator,
};

/// How long an agent-driven CEF tab stays unthrottled after its last CDP command before
/// automatically releasing back to hidden/throttled (1 FPS) mode if the browser pane is closed.
const AGENT_UNTHROTTLED_IDLE_LEASE: Duration = Duration::from_secs(6);

/// Implements [`CdpTransport`] by forwarding CDP commands over [`CefEngineHost`]'s Unix socket,
/// translating methods that `apps/browser-engine` handles natively (navigation, history, viewport
/// resize, cookies, close) and sanitizing policy-guarded parameters so agent tools never fail with
/// spurious DevTools allow-list rejections.
pub struct CefEngineCdpTransport {
    host: Arc<CefEngineHost>,
    tab_id: u64,
    activity_gen: Arc<AtomicU64>,
}

impl CefEngineCdpTransport {
    pub fn new(host: Arc<CefEngineHost>, tab_id: u64) -> Self {
        Self {
            host,
            tab_id,
            activity_gen: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn host(&self) -> &Arc<CefEngineHost> {
        &self.host
    }

    pub fn tab_id(&self) -> u64 {
        self.tab_id
    }

    /// Marks this agent tab as temporarily unthrottled and schedules an automatic idle release
    /// after [`AGENT_UNTHROTTLED_IDLE_LEASE`] if no newer CDP activity arrives.
    fn bump_unthrottled_lease(&self, ensure_active: bool) {
        let lease_gen = self.activity_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        if ensure_active && !self.host.is_tab_unthrottled(self.tab_id) {
            self.host.set_tab_unthrottled(self.tab_id, true);
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let host = Arc::clone(&self.host);
            let tab_id = self.tab_id;
            let activity_gen = Arc::clone(&self.activity_gen);
            handle.spawn(async move {
                tokio::time::sleep(AGENT_UNTHROTTLED_IDLE_LEASE).await;
                if activity_gen.load(Ordering::Acquire) == lease_gen {
                    host.set_tab_unthrottled(tab_id, false);
                }
            });
        }
    }

    async fn wait_for_navigation_settle(&self, target_url: &str, timeout: Duration) -> Result<String, BotBrowserError> {
        if target_url.eq_ignore_ascii_case("about:blank") || !self.host.is_connected() {
            return Ok(target_url.to_owned());
        }
        let deadline = Instant::now() + timeout;
        // Brief yield so CEF receives `HostMsg::Navigate` and updates `loading` / `url`.
        tokio::time::sleep(Duration::from_millis(60)).await;
        while Instant::now() < deadline {
            if let Some(tab) = self.host.tab(self.tab_id) {
                if let Some(refusal) = tab.prompts.refusal {
                    return Err(BotBrowserError::Cdp(format!(
                        "navigation refused: {}",
                        refusal.code
                    )));
                }
                if let Some(err) = tab.load_error {
                    return Err(BotBrowserError::Cdp(format!(
                        "Page.navigate failed: {err}"
                    )));
                }
                if !tab.loading
                    && !tab.url.is_empty()
                    && !tab.url.eq_ignore_ascii_case("about:blank")
                {
                    return Ok(tab.url);
                }
            }
            tokio::time::sleep(Duration::from_millis(45)).await;
        }
        Ok(self
            .host
            .tab(self.tab_id)
            .map(|t| t.url)
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| target_url.to_owned()))
    }

    async fn capture_surface_png_fallback(&self, wait_ms: u64) -> Option<Vec<u8>> {
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        loop {
            if let Some(surface) = self.host.tab_surface(self.tab_id) {
                if let Some(frame) = surface.latest() {
                    if let Ok(png) = frame.to_png_bytes() {
                        if !png.is_empty() {
                            return Some(png);
                        }
                    }
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn wire_cookie_to_cdp_json(wc: &WireCookie) -> Value {
    let same_site = match wc.same_site {
        CookieSameSite::Strict => Some("Strict"),
        CookieSameSite::Lax => Some("Lax"),
        CookieSameSite::NoRestriction => Some("None"),
        CookieSameSite::Unspecified => None,
    };
    let mut obj = json!({
        "name": wc.name,
        "value": wc.value,
        "domain": wc.host,
        "path": if wc.path.is_empty() { "/" } else { wc.path.as_str() },
        "httpOnly": wc.http_only,
        "secure": wc.secure,
        "session": wc.expires.is_none(),
    });
    if let Some(exp) = wc.expires {
        obj["expires"] = json!(exp);
    }
    if let Some(ss) = same_site {
        obj["sameSite"] = json!(ss);
    }
    obj
}

fn cdp_json_to_wire_cookie(v: &Value) -> Option<WireCookie> {
    let name = v.get("name").and_then(Value::as_str)?.to_owned();
    let value = v.get("value").and_then(Value::as_str).unwrap_or_default().to_owned();
    let domain = v
        .get("domain")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            v.get("url")
                .and_then(Value::as_str)
                .and_then(|u| browser_policy::destination_origin(u).map(|_| u))
        })
        .unwrap_or_default();
    let host = if domain.contains("://") {
        crate::engine::address::host_of(domain)
    } else {
        domain.to_owned()
    };
    if host.is_empty() {
        return None;
    }
    let path = v
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("/")
        .to_owned();
    let same_site = match v.get("sameSite").and_then(Value::as_str) {
        Some("Strict") => CookieSameSite::Strict,
        Some("Lax") => CookieSameSite::Lax,
        Some("None") => CookieSameSite::NoRestriction,
        _ => CookieSameSite::Unspecified,
    };
    Some(WireCookie {
        host,
        name,
        value,
        path,
        secure: v.get("secure").and_then(Value::as_bool).unwrap_or(false),
        http_only: v.get("httpOnly").and_then(Value::as_bool).unwrap_or(false),
        expires: v.get("expires").and_then(Value::as_f64),
        same_site,
    })
}

#[async_trait]
impl CdpTransport for CefEngineCdpTransport {
    async fn send_command(&self, method: &str, mut params: Value) -> Result<Value, BotBrowserError> {
        if method != "Browser.close" {
            if !self.host.is_tab_alive(self.tab_id) {
                let _ = self.host.respawn_tab(self.tab_id, None);
            }
            self.bump_unthrottled_lease(true);
        }
        match method {
            // Native CEF navigation: `apps/browser-engine` routes navigation through `HostMsg::Navigate`
            // (enforcing `browser_policy::refusal`) rather than DevTools `Page.navigate`.
            "Page.navigate" => {
                let raw_url = params
                    .get("url")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BotBrowserError::Cdp("Page.navigate requires a 'url' string".into()))?;
                let target = self
                    .host
                    .navigate(self.tab_id, raw_url, false)
                    .map_err(|code| BotBrowserError::Cdp(format!("navigation refused: {code}")))?;
                let final_url = self
                    .wait_for_navigation_settle(&target, Duration::from_secs(15))
                    .await?;
                return Ok(json!({ "frameId": "main", "url": final_url }));
            }
            "Page.reload" => {
                let ignore_cache = params
                    .get("ignoreCache")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.host.reload(self.tab_id, ignore_cache);
                if self.host.is_connected() {
                    let deadline = Instant::now() + Duration::from_secs(10);
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    while Instant::now() < deadline {
                        if self.host.tab(self.tab_id).is_none_or(|t| !t.loading) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
                return Ok(json!({}));
            }
            "Page.getNavigationHistory" => {
                let tab = self.host.tab(self.tab_id);
                let cur_url = tab.as_ref().map(|t| t.url.clone()).unwrap_or_default();
                let cur_title = tab.as_ref().map(|t| t.title.clone()).unwrap_or_default();
                let can_back = tab.as_ref().is_some_and(|t| t.can_go_back);
                let can_forward = tab.as_ref().is_some_and(|t| t.can_go_forward);
                let mut entries = Vec::new();
                if can_back {
                    entries.push(json!({ "id": 0, "url": "", "title": "" }));
                }
                let current_index = entries.len();
                entries.push(json!({ "id": 1, "url": cur_url, "title": cur_title }));
                if can_forward {
                    entries.push(json!({ "id": 2, "url": "", "title": "" }));
                }
                return Ok(json!({ "currentIndex": current_index, "entries": entries }));
            }
            "Page.navigateToHistoryEntry" => {
                match params.get("entryId").and_then(Value::as_i64) {
                    Some(0) => self.host.back(self.tab_id),
                    Some(2) => self.host.forward(self.tab_id),
                    _ => {}
                }
                return Ok(json!({}));
            }
            // CEF engine natively manages viewport, locale, user-agent, and non-headless defaults.
            "Emulation.setDeviceMetricsOverride" => {
                // When a live desktop pane (`CefEngineSurface`) owns this tab, never let an agent
                // `1280x800` override shrink/letterbox the adaptive split pane back into a window.
                if self.host.ui_viewport().is_some() && self.host.is_tab_ui_attached(self.tab_id) {
                    return Ok(json!({}));
                }
                let width = params
                    .get("width")
                    .and_then(Value::as_f64)
                    .unwrap_or(1280.0)
                    .clamp(240.0, 4096.0) as f32;
                let height = params
                    .get("height")
                    .and_then(Value::as_f64)
                    .unwrap_or(800.0)
                    .clamp(200.0, 4096.0) as f32;
                let dpr = params
                    .get("deviceScaleFactor")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0)
                    .clamp(1.0, 4.0) as f32;
                self.host.resize(self.tab_id, width, height, dpr);
                return Ok(json!({}));
            }
            "Page.enable"
            | "Emulation.setLocaleOverride"
            | "Emulation.setUserAgentOverride"
            | "Network.setExtraHTTPHeaders"
            | "Page.addScriptToEvaluateOnNewDocument" => {
                return Ok(json!({}));
            }
            "Network.getCookies" | "Storage.getCookies" => {
                let wire = self
                    .host
                    .list_profile_cookies_async()
                    .await
                    .map_err(|e| BotBrowserError::Cdp(format!("CEF cookies read: {e}")))?;
                let cookies: Vec<Value> = wire.iter().map(wire_cookie_to_cdp_json).collect();
                return Ok(json!({ "cookies": cookies }));
            }
            "Network.setCookies" | "Storage.setCookies" => {
                let wire: Vec<WireCookie> = params
                    .get("cookies")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(cdp_json_to_wire_cookie).collect())
                    .unwrap_or_default();
                let imported = self
                    .host
                    .import_profile_cookies_async(wire)
                    .await
                    .map_err(|e| BotBrowserError::Cdp(format!("CEF cookies import: {e}")))?;
                return Ok(json!({ "success": true, "imported": imported }));
            }
            "Network.setCookie" => {
                let wire: Vec<WireCookie> = cdp_json_to_wire_cookie(&params).into_iter().collect();
                let imported = self
                    .host
                    .import_profile_cookies_async(wire)
                    .await
                    .map_err(|e| BotBrowserError::Cdp(format!("CEF cookie import: {e}")))?;
                return Ok(json!({ "success": imported > 0 }));
            }
            "Browser.close" => {
                self.host.close_tab(self.tab_id);
                return Ok(json!({}));
            }
            "Page.captureScreenshot" => {
                let health = self.host.tab_health(self.tab_id);
                if matches!(
                    health.state,
                    BrowserHealthState::RendererCrashed
                        | BrowserHealthState::EngineDisconnected
                        | BrowserHealthState::EngineHung
                ) {
                    return Err(BotBrowserError::Cdp(format!(
                        "browser unhealthy ({}): {}",
                        health.state.as_str(),
                        health.summary
                    )));
                }
                let cdp_res = self
                    .host
                    .send_cdp_async(self.tab_id, method, params)
                    .await;
                if let Ok(val) = &cdp_res {
                    if val
                        .get("data")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                    {
                        return Ok(val.clone());
                    }
                }
                // Do not hide a renderer crash, disconnect, or CDP timeout behind a stale cached frame.
                let cdp_err_fatal = cdp_res.as_ref().err().is_some_and(|e| {
                    let low = e.to_ascii_lowercase();
                    low.contains("timed out")
                        || low.contains("disconnected")
                        || low.contains("crashed")
                        || low.contains("terminated")
                });
                let post_health = self.host.tab_health(self.tab_id);
                if !cdp_err_fatal
                    && !matches!(
                        post_health.state,
                        BrowserHealthState::RendererCrashed
                            | BrowserHealthState::EngineDisconnected
                            | BrowserHealthState::EngineHung
                    )
                {
                    if let Some(png) = self.capture_surface_png_fallback(600).await {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(png);
                        return Ok(json!({ "data": b64 }));
                    }
                }
                return cdp_res.map_err(|e| BotBrowserError::Cdp(format!("CEF CDP {method}: {e}")));
            }
            "DOM.getDocument" | "DOM.describeNode" => {
                // `browser_policy::check_cdp` forbids `pierce: true` to protect shadow/extension boundaries.
                if let Some(obj) = params.as_object_mut() {
                    obj.remove("pierce");
                }
            }
            "Runtime.evaluate" | "Runtime.callFunctionOn" => {
                if let Some(obj) = params.as_object_mut() {
                    for key in [
                        "includeCommandLineAPI",
                        "userGesture",
                        "allowUnsafeEvalBlockedByCSP",
                        "executionContextId",
                        "uniqueContextId",
                    ] {
                        obj.remove(key);
                    }
                }
            }
            _ => {}
        }

        self.host
            .send_cdp_async(self.tab_id, method, params)
            .await
            .map_err(|e| BotBrowserError::Cdp(format!("CEF CDP {method}: {e}")))
    }

    async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
        Ok(format!("cef-engine://tab/{}", self.tab_id))
    }

    fn cef_surface_target(&self) -> Option<(Arc<CefEngineHost>, u64)> {
        Some((Arc::clone(&self.host), self.tab_id))
    }

    fn is_pinned_or_user_active(&self, idle_ttl: Duration) -> bool {
        self.host
            .is_tab_protected_from_idle_reap(self.tab_id, idle_ttl)
    }
}

/// Full [`BrowserSessionBackend`] backed by a live [`CefEngineHost`] tab:
/// uses native CEF OSR commands for navigation/input/BGRA frames and `CefEngineCdpTransport` for
/// DOM snapshots, JS evaluation, and semantic locator automation.
pub struct CefEngineBackend {
    host: Arc<CefEngineHost>,
    tab_id: u64,
    cdp_delegate: CdpBrowserBackend,
}

impl CefEngineBackend {
    pub fn new(host: Arc<CefEngineHost>, tab_id: u64) -> Self {
        let transport: Arc<dyn CdpTransport> =
            Arc::new(CefEngineCdpTransport::new(Arc::clone(&host), tab_id));
        let cdp_delegate =
            CdpBrowserBackend::from_transport(BrowserBackendKind::CefEngine, transport);
        Self {
            host,
            tab_id,
            cdp_delegate,
        }
    }

    pub fn host(&self) -> &Arc<CefEngineHost> {
        &self.host
    }

    pub fn tab_id(&self) -> u64 {
        self.tab_id
    }
}

fn map_cdp_mods_to_wire(cdp_mods: u8) -> u8 {
    // CDP Input modifiers: 1=Alt, 2=Ctrl, 4=Meta, 8=Shift.
    let mut m = 0u8;
    if (cdp_mods & 1) != 0 {
        m |= MOD_ALT;
    }
    if (cdp_mods & 2) != 0 {
        m |= MOD_CTRL;
    }
    if (cdp_mods & 4) != 0 {
        m |= MOD_CMD;
    }
    if (cdp_mods & 8) != 0 {
        m |= MOD_SHIFT;
    }
    m
}

fn map_button(btn: PointerButton) -> PointerBtn {
    match btn {
        PointerButton::Left | PointerButton::None => PointerBtn::Primary,
        PointerButton::Right => PointerBtn::Secondary,
        PointerButton::Middle => PointerBtn::Middle,
    }
}

#[async_trait]
impl BrowserSessionBackend for CefEngineBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        BrowserBackendKind::CefEngine
    }

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        let start = Instant::now();
        let target = self
            .host
            .navigate(self.tab_id, url, false)
            .map_err(|code| BotBrowserError::Cdp(format!("navigation refused: {code}")))?;

        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline {
            if let Some(tab) = self.host.tab(self.tab_id) {
                if let Some(refusal) = tab.prompts.refusal {
                    return Err(BotBrowserError::Cdp(format!(
                        "navigation refused: {}",
                        refusal.code
                    )));
                }
                if let Some(err) = tab.load_error {
                    return Err(BotBrowserError::Cdp(format!("navigation failed: {err}")));
                }
                if !tab.loading
                    && !tab.url.is_empty()
                    && !tab.url.eq_ignore_ascii_case("about:blank")
                {
                    let origin = NormalizedOrigin::parse(&tab.url)
                        .map(|o| o.as_str().to_owned())
                        .unwrap_or_else(|_| tab.url.clone());
                    return Ok(NavigationResult {
                        url: tab.url,
                        origin,
                        title: tab.title,
                        duration_ms: start.elapsed().as_millis() as u64,
                        backend: BrowserBackendKind::CefEngine,
                    });
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let tab = self.host.tab(self.tab_id);
        let final_url = tab.as_ref().map(|t| t.url.clone()).unwrap_or(target);
        let title = tab.map(|t| t.title).unwrap_or_default();
        let origin = NormalizedOrigin::parse(&final_url)
            .map(|o| o.as_str().to_owned())
            .unwrap_or_else(|_| final_url.clone());
        Ok(NavigationResult {
            url: final_url,
            origin,
            title,
            duration_ms: start.elapsed().as_millis() as u64,
            backend: BrowserBackendKind::CefEngine,
        })
    }

    async fn go_back(&self) -> Result<(), BotBrowserError> {
        self.host.back(self.tab_id);
        Ok(())
    }

    async fn go_forward(&self) -> Result<(), BotBrowserError> {
        self.host.forward(self.tab_id);
        Ok(())
    }

    async fn reload(&self) -> Result<(), BotBrowserError> {
        self.host.reload(self.tab_id, false);
        Ok(())
    }

    async fn current_url(&self) -> Result<String, BotBrowserError> {
        if let Some(tab) = self.host.tab(self.tab_id) {
            if !tab.url.is_empty() {
                return Ok(tab.url);
            }
        }
        self.cdp_delegate.current_url().await
    }

    async fn page_title(&self) -> Result<String, BotBrowserError> {
        if let Some(tab) = self.host.tab(self.tab_id) {
            if !tab.title.is_empty() {
                return Ok(tab.title);
            }
        }
        self.cdp_delegate.page_title().await
    }

    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
        let collect_recent_downloads = || {
            self.host
                .recent_downloads()
                .into_iter()
                .take(10)
                .map(|d| crate::types::BrowserDownloadedFile {
                    id: d.id,
                    name: d.name,
                    mime: d.mime,
                    state: match d.state {
                        crate::engine::DownloadState::Pending => "pending".to_owned(),
                        crate::engine::DownloadState::Completed => "completed".to_owned(),
                        crate::engine::DownloadState::Failed => "failed".to_owned(),
                    },
                    bytes: d.bytes,
                    total_bytes: d.total_bytes,
                    path: d.path,
                    error: d.error,
                })
                .collect::<Vec<_>>()
        };
        if let Some(tab) = self.host.tab(self.tab_id) {
            if let Some(dlg) = tab.prompts.dialog.open() {
                let kind_str = match dlg.kind {
                    crate::engine::protocol::DialogKind::Alert => "alert",
                    crate::engine::protocol::DialogKind::Confirm => "confirm",
                    crate::engine::protocol::DialogKind::Prompt => "prompt",
                    crate::engine::protocol::DialogKind::Leave => "beforeunload",
                };
                let dialog_desc = if dlg.message.trim().is_empty() {
                    format!("[{kind_str}]")
                } else {
                    format!("[{kind_str}] {}", dlg.message.trim())
                };
                let origin = NormalizedOrigin::parse(&tab.url)
                    .map(|o| o.as_str().to_owned())
                    .unwrap_or_else(|_| tab.url.clone());
                return Ok(BrowserSnapshot {
                    url: tab.url,
                    origin,
                    title: tab.title,
                    text_excerpt: String::new(),
                    interactive_elements: Vec::new(),
                    redacted_field_count: 0,
                    recent_downloads: collect_recent_downloads(),
                    active_dialog: Some(dialog_desc),
                    ..Default::default()
                });
            }
        }
        let mut snap = self.cdp_delegate.snapshot_dom().await?;
        snap.recent_downloads = collect_recent_downloads();
        if snap.active_dialog.is_none() {
            if let Some(tab) = self.host.tab(self.tab_id) {
                if let Some(dlg) = tab.prompts.dialog.open() {
                    let kind_str = match dlg.kind {
                        crate::engine::protocol::DialogKind::Alert => "alert",
                        crate::engine::protocol::DialogKind::Confirm => "confirm",
                        crate::engine::protocol::DialogKind::Prompt => "prompt",
                        crate::engine::protocol::DialogKind::Leave => "beforeunload",
                    };
                    snap.active_dialog = Some(format!("[{kind_str}] {}", dlg.message.trim()));
                }
            }
        }
        Ok(snap)
    }

    async fn eval_js(&self, script: &str) -> Result<Value, BotBrowserError> {
        self.cdp_delegate.eval_js(script).await
    }

    async fn click_locator(
        &self,
        locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate.click_locator(locator).await
    }

    async fn hover_locator(
        &self,
        locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate.hover_locator(locator).await
    }

    async fn fill_locator(
        &self,
        locator: &SemanticLocator,
        value: &str,
        is_secret: bool,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .fill_locator(locator, value, is_secret)
            .await
    }

    async fn press_key(&self, key: &str) -> Result<ActionOutcome, BotBrowserError> {
        match self.cdp_delegate.press_key(key).await {
            Ok(outcome) => Ok(outcome),
            Err(_) => {
                let start = Instant::now();
                self.host
                    .send_key(self.tab_id, true, None, Some(key.to_owned()), 0);
                self.host
                    .send_key(self.tab_id, false, None, Some(key.to_owned()), 0);
                Ok(ActionOutcome {
                    ok: true,
                    operation: "press_key".to_owned(),
                    duration_ms: start.elapsed().as_millis() as u64,
                    matched_strategy: None,
                    matched_selector: None,
                    x: None,
                    y: None,
                    extracted_text: None,
                })
            }
        }
    }

    async fn scroll(&self, delta_x: f64, delta_y: f64) -> Result<ActionOutcome, BotBrowserError> {
        let start = Instant::now();
        self.host
            .send_wheel(self.tab_id, 640.0, 400.0, delta_x as f32, delta_y as f32, 0);
        Ok(ActionOutcome {
            ok: true,
            operation: "scroll".to_owned(),
            duration_ms: start.elapsed().as_millis() as u64,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn wait_for_locator(
        &self,
        locator: &SemanticLocator,
        timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate.wait_for_locator(locator, timeout_ms).await
    }

    async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
        let health = self.host.tab_health(self.tab_id);
        if matches!(
            health.state,
            BrowserHealthState::RendererCrashed
                | BrowserHealthState::EngineDisconnected
                | BrowserHealthState::EngineHung
        ) {
            return Err(BotBrowserError::Cdp(format!(
                "browser unhealthy ({}): {}",
                health.state.as_str(),
                health.summary
            )));
        }
        if let Some(surface) = self.host.tab_surface(self.tab_id) {
            if let Some(frame) = surface.latest() {
                if let Ok(png) = frame.to_png_bytes() {
                    return Ok(png);
                }
            }
        }
        self.cdp_delegate.capture_screenshot().await
    }

    async fn export_cookies(
        &self,
        domain_filter: Option<&str>,
    ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        use crate::types::SameSitePolicy;
        if let Ok(wire_cookies) = self.host.list_profile_cookies_async().await {
            let filter_lower = domain_filter.map(|d| d.trim().to_ascii_lowercase());
            let mut out = Vec::new();
            for wc in wire_cookies {
                if let Some(ref f) = filter_lower {
                    if !wc.host.to_ascii_lowercase().contains(f) {
                        continue;
                    }
                }
                let host_only = !wc.host.starts_with('.');
                let session = wc.expires.is_none();
                out.push(BrowserCookie {
                    name: wc.name,
                    value: wc.value,
                    domain: wc.host,
                    path: wc.path,
                    expires: wc.expires.map(|e| e as i64),
                    http_only: wc.http_only,
                    secure: wc.secure,
                    same_site: match wc.same_site {
                        CookieSameSite::Strict => Some(SameSitePolicy::Strict),
                        CookieSameSite::Lax => Some(SameSitePolicy::Lax),
                        CookieSameSite::NoRestriction => Some(SameSitePolicy::None),
                        CookieSameSite::Unspecified => None,
                    },
                    host_only,
                    session,
                });
            }
            return Ok(out);
        }
        self.cdp_delegate.export_cookies(domain_filter).await
    }

    async fn import_cookies(&self, cookies: &[BrowserCookie]) -> Result<usize, BotBrowserError> {
        use crate::types::SameSitePolicy;
        let wire: Vec<WireCookie> = cookies
            .iter()
            .map(|c| WireCookie {
                host: c.domain.clone(),
                name: c.name.clone(),
                value: c.value.clone(),
                path: if c.path.is_empty() {
                    "/".to_owned()
                } else {
                    c.path.clone()
                },
                secure: c.secure,
                http_only: c.http_only,
                expires: c.expires.map(|e| e as f64),
                same_site: match c.same_site {
                    Some(SameSitePolicy::Strict) => CookieSameSite::Strict,
                    Some(SameSitePolicy::Lax) => CookieSameSite::Lax,
                    Some(SameSitePolicy::None) => CookieSameSite::NoRestriction,
                    None => CookieSameSite::Unspecified,
                },
            })
            .collect();
        if let Ok(n) = self.host.import_profile_cookies_async(wire).await {
            return Ok(n as usize);
        }
        self.cdp_delegate.import_cookies(cookies).await
    }

    async fn dispatch_pointer_event(
        &self,
        event: PointerInputEvent,
    ) -> Result<(), BotBrowserError> {
        let mods = map_cdp_mods_to_wire(event.modifiers);
        match event.kind {
            PointerEventKind::Move => {
                self.host
                    .send_mouse_move(self.tab_id, event.x as f32, event.y as f32, mods, false);
            }
            PointerEventKind::Down => {
                self.host.send_mouse_button(
                    self.tab_id,
                    event.x as f32,
                    event.y as f32,
                    map_button(event.button),
                    false,
                    u32::from(event.click_count.max(1)),
                    mods,
                );
            }
            PointerEventKind::Up => {
                self.host.send_mouse_button(
                    self.tab_id,
                    event.x as f32,
                    event.y as f32,
                    map_button(event.button),
                    true,
                    u32::from(event.click_count.max(1)),
                    mods,
                );
            }
            PointerEventKind::Wheel => {
                self.host.send_wheel(
                    self.tab_id,
                    event.x as f32,
                    event.y as f32,
                    event.delta_x as f32,
                    event.delta_y as f32,
                    mods,
                );
            }
        }
        Ok(())
    }

    async fn dispatch_key_event(&self, event: KeyInputEvent) -> Result<(), BotBrowserError> {
        let mods = map_cdp_mods_to_wire(event.modifiers);
        let down = matches!(event.kind, KeyEventKind::KeyDown | KeyEventKind::Char);
        self.host.send_key(
            self.tab_id,
            down,
            event.text,
            (!event.key.is_empty()).then_some(event.key),
            mods,
        );
        Ok(())
    }

    fn performance_metrics(&self) -> BrowserPerformanceMetrics {
        self.cdp_delegate.performance_metrics()
    }

    fn cdp_bridge(&self) -> Option<&Arc<CdpBridge>> {
        self.cdp_delegate.cdp_bridge()
    }

    async fn set_viewport(
        &self,
        width: u32,
        height: u32,
        device_scale_factor: f64,
    ) -> Result<bool, BotBrowserError> {
        if self.host.ui_viewport().is_some() && self.host.is_tab_ui_attached(self.tab_id) {
            return Ok(true);
        }
        let dpr = if device_scale_factor.is_finite() {
            device_scale_factor.clamp(1.0, 4.0) as f32
        } else {
            1.0
        };
        self.host.resize(
            self.tab_id,
            width.clamp(240, 4096) as f32,
            height.clamp(200, 4096) as f32,
            dpr,
        );
        Ok(true)
    }

    fn cef_surface_target(&self) -> Option<(Arc<CefEngineHost>, u64)> {
        Some((Arc::clone(&self.host), self.tab_id))
    }

    async fn health_report(&self) -> BrowserHealthReport {
        cef_tab_health_report(&self.host, self.tab_id).await
    }

    async fn recover(&self, action: &str) -> Result<String, BotBrowserError> {
        cef_tab_recover(&self.host, self.tab_id, action).await
    }

    async fn close(&self) -> Result<(), BotBrowserError> {
        self.host.close_tab(self.tab_id);
        Ok(())
    }
}

/// Shared CEF tab health evaluator used by both `CefEngineBackend` and `CdpBrowserBackend`.
pub(crate) async fn cef_tab_health_report(
    host: &Arc<CefEngineHost>,
    tab_id: u64,
) -> BrowserHealthReport {
    let mut report = host.tab_health(tab_id);
    // Actively ping the CEF main thread when state looks suspicious so hung engines are caught
    // within 2s instead of waiting for a 30s CDP timeout.
    let should_ping = host.is_connected()
        && (report.state == BrowserHealthState::FrameStalled
            || report.consecutive_cdp_timeouts >= 1
            || report.loading_ms.unwrap_or(0) >= 15_000);
    if should_ping {
        if let Err(err) = host.ping_async(Duration::from_secs(2)).await {
            report.healthy = false;
            report.state = BrowserHealthState::EngineHung;
            report.suggested_recovery = Some("restart_engine".to_owned());
            report.summary = format!("CEF browser engine main thread unresponsive: {err}");
        }
    }
    report
}

/// Shared CEF tab self-healing recovery executor used by `CefEngineBackend` and `CdpBrowserBackend`.
pub(crate) async fn cef_tab_recover(
    host: &Arc<CefEngineHost>,
    tab_id: u64,
    action: &str,
) -> Result<String, BotBrowserError> {
    let normalized = action.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "" | "inspect" => {
            let report = cef_tab_health_report(host, tab_id).await;
            Ok(report.summary)
        }
        "dismiss_dialog" => {
            let dismissed = host.dismiss_active_dialog(tab_id);
            if dismissed {
                Ok("Dismissed active JavaScript dialog on browser tab.".to_owned())
            } else {
                Ok("No active JavaScript dialog found on browser tab.".to_owned())
            }
        }
        "reload" | "hard_reload" => {
            let ignore_cache = normalized == "hard_reload";
            host.reload(tab_id, ignore_cache);
            let deadline = Instant::now() + Duration::from_secs(5);
            tokio::time::sleep(Duration::from_millis(80)).await;
            while Instant::now() < deadline {
                if host.tab(tab_id).is_none_or(|t| !t.loading) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
            let report = cef_tab_health_report(host, tab_id).await;
            Ok(format!(
                "Executed {normalized}; tab state is now {} ({})",
                report.state.as_str(),
                report.summary
            ))
        }
        "restart_tab" => {
            let cur_url = host
                .tab(tab_id)
                .map(|t| t.url)
                .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"));
            if host.respawn_tab(tab_id, cur_url.as_deref()) {
                let deadline = Instant::now() + Duration::from_secs(5);
                tokio::time::sleep(Duration::from_millis(80)).await;
                while Instant::now() < deadline {
                    if host.tab(tab_id).is_none_or(|t| !t.loading) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(60)).await;
                }
                let report = cef_tab_health_report(host, tab_id).await;
                Ok(format!(
                    "Respawned browser tab in a fresh renderer process{}; state is now {} ({})",
                    cur_url
                        .as_deref()
                        .map(|u| format!(" at {u}"))
                        .unwrap_or_default(),
                    report.state.as_str(),
                    report.summary
                ))
            } else {
                host.stop(tab_id);
                if let Some(url) = cur_url {
                    let _ = host.navigate(tab_id, &url, false);
                    Ok(format!("Stopped and re-navigated browser tab to {url}."))
                } else {
                    host.reload(tab_id, true);
                    Ok("Stopped and hard-reloaded browser tab.".to_owned())
                }
            }
        }
        "restart_engine" => {
            host.restart_engine_async()
                .await
                .map_err(BotBrowserError::SidecarStartFailed)?;
            let report = cef_tab_health_report(host, tab_id).await;
            Ok(format!(
                "Restarted CEF browser engine cleanly; tab state is now {} ({})",
                report.state.as_str(),
                report.summary
            ))
        }
        other => Err(BotBrowserError::Cdp(format!(
            "unsupported browser recovery action '{other}' (expected inspect, reload, hard_reload, dismiss_dialog, restart_tab, or restart_engine)"
        ))),
    }
}

/// Production [`SessionTransportFactory`] backed by the OpenCode CEF 156 sidecar engine.
pub struct CefEngineSessionFactory {
    host: Mutex<Option<Arc<CefEngineHost>>>,
    session_tabs: Mutex<HashMap<String, u64>>,
}

impl Default for CefEngineSessionFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl CefEngineSessionFactory {
    pub fn new() -> Self {
        Self {
            host: Mutex::new(None),
            session_tabs: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_shared_host(host: Arc<CefEngineHost>) -> Self {
        Self {
            host: Mutex::new(Some(host)),
            session_tabs: Mutex::new(HashMap::new()),
        }
    }

    fn resolve_or_create_host(&self, data_dir: &Path) -> Arc<CefEngineHost> {
        let mut guard = self.host.lock().expect("cef host mutex");
        if let Some(ref existing) = *guard {
            return Arc::clone(existing);
        }
        let created = CefEngineHost::new(data_dir);
        *guard = Some(Arc::clone(&created));
        created
    }

    pub fn is_available(data_dir: &Path) -> bool {
        locate_installed_engine(data_dir).is_some()
            || std::env::var_os(crate::engine::installer::ENV_ENGINE_SOCKET)
                .filter(|v| !v.is_empty())
                .is_some()
    }

    /// Checks availability using the shared `CefEngineHost` (including global shared engine root)
    /// when configured, falling back to `data_dir` inspection.
    pub fn is_available_for(&self, data_dir: &Path) -> bool {
        if let Ok(guard) = self.host.lock() {
            if let Some(ref existing) = *guard {
                if existing.is_installed() {
                    return true;
                }
            }
        }
        Self::is_available(data_dir)
    }
}

#[async_trait]
impl SessionTransportFactory for CefEngineSessionFactory {
    async fn create_transport(
        &self,
        session_id: &str,
        data_dir: &Path,
        _origin_hint: Option<&NormalizedOrigin>,
        _event_tx: &broadcast::Sender<BotBrowserEvent>,
    ) -> Result<Arc<dyn CdpTransport>, BotBrowserError> {
        let host = self.resolve_or_create_host(data_dir);
        let host_for_connect = Arc::clone(&host);
        tokio::task::spawn_blocking(move || host_for_connect.ensure_connected())
            .await
            .map_err(|e| BotBrowserError::SidecarStartFailed(format!("connect task join: {e}")))?
            .map_err(|f| BotBrowserError::SidecarStartFailed(f.describe(false)))?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !host.status().is_ready() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let tab_id = host.open_tab("about:blank", false, true);
        // Ensure agent-driven tabs stay awake and render live frames under `LifecycleMode::Explicit`
        // even if the side panel is closed or showing another tab.
        host.set_tab_unthrottled(tab_id, true);
        // Only apply a desktop-width fallback when no live desktop UI pane has reported its
        // viewport yet (e.g. headless background automation). When the split pane is open,
        // `open_tab` already sized the tab to `ui_viewport`, avoiding the "window -> adaptive"
        // flash and preventing `last_viewport` from being poisoned to `1280x800`.
        if host.ui_viewport().is_none() {
            if let Some(tab) = host.tab(tab_id) {
                if tab.viewport_pt.0 < 440.0 || tab.viewport_pt.1 < 300.0 {
                    host.resize(tab_id, 1280.0, 800.0, tab.scale.max(1.0));
                }
            }
        }
        self.session_tabs
            .lock()
            .expect("session tabs mutex")
            .insert(session_id.to_owned(), tab_id);
        let transport = Arc::new(CefEngineCdpTransport::new(host, tab_id));
        transport.bump_unthrottled_lease(false);
        Ok(transport)
    }

    async fn close_transport(
        &self,
        session_id: &str,
        _transport: Arc<dyn CdpTransport>,
    ) -> Result<(), BotBrowserError> {
        let removed_tab = self
            .session_tabs
            .lock()
            .expect("session tabs mutex")
            .remove(session_id);
        if let Some(tab_id) = removed_tab {
            let host = self.host.lock().expect("cef host mutex").clone();
            if let Some(h) = host {
                h.set_tab_unthrottled(tab_id, false);
                h.close_tab(tab_id);
            }
        }
        Ok(())
    }
}
