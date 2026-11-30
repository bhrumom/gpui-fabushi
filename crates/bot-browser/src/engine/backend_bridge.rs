//! Bridges [`CefEngineHost`] into `bot-browser`'s [`CdpTransport`] and [`BrowserSessionBackend`]
//! traits so all Hermes AI tools, Script Replay, Design Mode, Credential Vault auto-fill, and
//! QR assist cards run natively on the OpenCode CEF 156 sidecar.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::broadcast;

use crate::backend::{
    ActionOutcome, BrowserPerformanceMetrics, BrowserSessionBackend, CdpBrowserBackend,
    KeyEventKind, KeyInputEvent, NavigationResult, PointerButton, PointerEventKind,
    PointerInputEvent,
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

/// Implements [`CdpTransport`] by forwarding CDP commands over [`CefEngineHost`]'s Unix socket.
pub struct CefEngineCdpTransport {
    host: Arc<CefEngineHost>,
    tab_id: u64,
}

impl CefEngineCdpTransport {
    pub fn new(host: Arc<CefEngineHost>, tab_id: u64) -> Self {
        Self { host, tab_id }
    }

    pub fn host(&self) -> &Arc<CefEngineHost> {
        &self.host
    }

    pub fn tab_id(&self) -> u64 {
        self.tab_id
    }
}

#[async_trait]
impl CdpTransport for CefEngineCdpTransport {
    async fn send_command(&self, method: &str, params: Value) -> Result<Value, BotBrowserError> {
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
        self.cdp_delegate.snapshot_dom().await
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

    async fn close(&self) -> Result<(), BotBrowserError> {
        self.host.close_tab(self.tab_id);
        Ok(())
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
        host.ensure_connected()
            .map_err(|f| BotBrowserError::SidecarStartFailed(f.describe(false)))?;
        let tab_id = host.open_tab("about:blank", false, true);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !host.status().is_ready() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        self.session_tabs
            .lock()
            .expect("session tabs mutex")
            .insert(session_id.to_owned(), tab_id);
        Ok(Arc::new(CefEngineCdpTransport::new(host, tab_id)))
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
                h.close_tab(tab_id);
            }
        }
        Ok(())
    }
}
