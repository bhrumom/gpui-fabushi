//! Bridges [`CefEngineHost`] into `bot-browser`'s [`CdpTransport`] and [`BrowserSessionBackend`]
//! traits so all Hermes AI tools, Script Replay, Design Mode, Credential Vault auto-fill, and
//! QR assist cards run natively on the OpenCode CEF 156 sidecar.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, watch};

use crate::backend::{
    ActionOutcome, BrowserHealthReport, BrowserHealthState, BrowserPerformanceMetrics,
    BrowserSessionBackend, CdpBrowserBackend, KeyInputEvent, NavigationResult, PointerInputEvent,
    is_allow_offline_dns_resolution, is_unsafe_data_download_url,
    validate_navigation_dns_ips_with_offline_opt_in,
};
use crate::cdp::{CdpBridge, CdpTransport, validate_cdp_command};
use crate::engine::host::{CefEngineHost, OpenTabOptions};
use crate::engine::host_pool::CefEngineHostPool;
use crate::engine::installer::locate_installed_engine;
use crate::engine::protocol::{ContextKind, CookieSameSite, DownloadState, WireCookie};
use crate::fingerprint_profiles::FingerprintProfileManager;
use crate::host_facts::HostFactsCollector;
use crate::orchestrator::SessionTransportFactory;
use crate::proxy_bridge::ProxyBridgeManager;
use crate::readonly_eval::ReadOnlyEvalResult;
use crate::sandbox::{SandboxDownloadRecord, SessionSandbox};
use crate::session_import::LocalStorageMap;
use crate::types::{
    BotBrowserError, BotBrowserEvent, BrowserBackendKind, BrowserCookie, BrowserSnapshot,
    BrowserTransientEvent, CdpDownloadEvent, ClickOptions, FileChooserEvent, FillOptions,
    JsDialogState, NormalizedOrigin, PageProtectionSignals, PointerButton, PopupEvent,
    SelectChoice, SemanticLocator, WaitElementState,
};

/// How long an agent-driven CEF tab stays unthrottled after its last CDP command before
/// automatically releasing back to hidden/throttled (1 FPS) mode if the browser pane is closed.
const AGENT_UNTHROTTLED_IDLE_LEASE: Duration = Duration::from_secs(20);

/// Awaits the next `watch` notification before `deadline`, returning `false` on timeout or closure.
async fn wait_watch_until(rx: &mut watch::Receiver<u64>, deadline: Instant) -> bool {
    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
        return false;
    };
    if rem.is_zero() {
        return false;
    }
    matches!(tokio::time::timeout(rem, rx.changed()).await, Ok(Ok(())))
}

#[derive(Default)]
struct UnthrottledLeaseState {
    activity_gen: u64,
    timer_running: bool,
    lease_active: bool,
}

fn accept_language_for_locale_cef(locale: &str) -> String {
    let trimmed = locale.trim();
    if trimmed.is_empty() {
        return "en-US,en;q=0.9".to_owned();
    }
    let normalized = trimmed.replace('_', "-");
    let low = normalized.to_ascii_lowercase();
    if low == "zh" || low.starts_with("zh-cn") || low.starts_with("zh-hans") {
        "zh-CN,zh;q=0.9,en;q=0.8".to_owned()
    } else if low.starts_with("zh-tw") || low.starts_with("zh-hk") || low.starts_with("zh-hant") {
        "zh-TW,zh;q=0.9,en;q=0.8".to_owned()
    } else if let Some((lang, _)) = normalized.split_once('-') {
        format!("{normalized},{lang};q=0.9,en;q=0.8")
    } else {
        format!("{normalized},en;q=0.8")
    }
}

fn is_stale_isolated_context_error_cef(err: &BotBrowserError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("cannot find context")
        || lower.contains("execution context")
        || lower.contains("context was destroyed")
        || lower.contains("-32000")
}

fn parse_cef_timeout_ms(err: &str) -> Option<u64> {
    let lower = err.to_ascii_lowercase();
    let idx = lower.find("timed out after ")?;
    let after = &lower[idx + "timed out after ".len()..];
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let rest = &after[digits.len()..];
    if !rest.starts_with("ms") {
        return None;
    }
    digits.parse::<u64>().ok()
}

fn map_cef_cdp_error(method: &str, err: String, context: Option<&str>) -> BotBrowserError {
    if let Some(timeout_ms) = parse_cef_timeout_ms(&err) {
        return BotBrowserError::SidecarTimeout {
            method: method.to_owned(),
            timeout_ms,
        };
    }
    match context {
        Some(ctx) => BotBrowserError::Cdp(format!("CEF CDP {method} ({ctx}): {err}")),
        None => BotBrowserError::Cdp(format!("CEF CDP {method}: {err}")),
    }
}

fn hash_regular_file_sha256_streaming(
    path: &Path,
) -> Result<(PathBuf, u64, String), BotBrowserError> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| BotBrowserError::Io(format!("download file unavailable: {e}")))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(BotBrowserError::PermissionDenied(
            "downloaded path is not a regular non-symlink file".to_string(),
        ));
    }
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&canonical)
            .map_err(|e| BotBrowserError::Io(format!("failed opening downloaded file: {e}")))?
    };
    #[cfg(not(unix))]
    let mut file = std::fs::File::open(&canonical)
        .map_err(|e| BotBrowserError::Io(format!("failed opening downloaded file: {e}")))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = std::io::Read::read(&mut file, &mut buf)
            .map_err(|e| BotBrowserError::Io(format!("failed reading downloaded file: {e}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((canonical, total, hex::encode(hasher.finalize())))
}

/// Implements [`CdpTransport`] by forwarding CDP commands over [`CefEngineHost`]'s Unix socket,
/// translating methods that `apps/browser-engine` handles natively (navigation, history, viewport
/// resize, cookies, close) and sanitizing policy-guarded parameters so agent tools never fail with
/// spurious DevTools allow-list rejections.
pub struct CefEngineCdpTransport {
    host: Arc<CefEngineHost>,
    tab_id: u64,
    lease_state: Arc<Mutex<UnthrottledLeaseState>>,
    isolated_world_contexts: Arc<Mutex<HashMap<(String, String), i64>>>,
}

impl CefEngineCdpTransport {
    pub fn new(host: Arc<CefEngineHost>, tab_id: u64) -> Self {
        Self {
            host,
            tab_id,
            lease_state: Arc::new(Mutex::new(UnthrottledLeaseState::default())),
            isolated_world_contexts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn host(&self) -> &Arc<CefEngineHost> {
        &self.host
    }

    pub fn tab_id(&self) -> u64 {
        self.tab_id
    }

    /// Marks this agent tab as temporarily unthrottled and coalesces idle release into at most
    /// one background timer task per tab (never spawning a new sleep task on every CDP command).
    ///
    /// Both the generation increment + `set_tab_unthrottled(true)` and the timer's expiry check +
    /// `set_tab_unthrottled(false)` execute mutually exclusively under `lease_state`, eliminating
    /// any TOCTOU window where an expiring timer could throttle a concurrently arriving command.
    fn bump_unthrottled_lease(&self, ensure_active: bool) {
        self.bump_unthrottled_lease_with_ttl(ensure_active, AGENT_UNTHROTTLED_IDLE_LEASE);
    }

    fn bump_unthrottled_lease_with_ttl(&self, ensure_active: bool, lease_ttl: Duration) {
        let should_spawn = {
            let mut st = self.lease_state.lock();
            st.activity_gen = st.activity_gen.wrapping_add(1);
            if ensure_active {
                st.lease_active = true;
                if !self.host.is_tab_unthrottled(self.tab_id) {
                    self.host.set_tab_unthrottled(self.tab_id, true);
                }
            }
            if st.timer_running {
                false
            } else {
                st.timer_running = true;
                true
            }
        };

        if !should_spawn {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let host = Arc::clone(&self.host);
            let tab_id = self.tab_id;
            let lease_state = Arc::clone(&self.lease_state);
            handle.spawn(async move {
                loop {
                    let observed = lease_state.lock().activity_gen;
                    tokio::time::sleep(lease_ttl).await;
                    let mut st = lease_state.lock();
                    if st.activity_gen == observed {
                        st.lease_active = false;
                        st.timer_running = false;
                        host.set_tab_unthrottled(tab_id, false);
                        break;
                    }
                    if st.lease_active && !host.is_tab_unthrottled(tab_id) {
                        host.set_tab_unthrottled(tab_id, true);
                    }
                }
            });
        } else {
            self.lease_state.lock().timer_running = false;
        }
    }

    async fn wait_for_navigation_settle(
        &self,
        target_url: &str,
        prev_doc: u64,
        prev_url: &str,
        prev_download_ids: &HashSet<String>,
        prev_download_guids: &HashSet<String>,
        timeout: Duration,
        mut state_rx: watch::Receiver<u64>,
    ) -> Result<String, BotBrowserError> {
        if target_url.eq_ignore_ascii_case("about:blank") || !self.host.is_connected() {
            return Ok(target_url.to_owned());
        }
        let deadline = Instant::now() + timeout;
        loop {
            let _ = state_rx.borrow_and_update();
            let download_started = self
                .host
                .tab_or_child_downloads(self.tab_id)
                .iter()
                .any(|d| !prev_download_ids.contains(&d.id))
                || self
                    .host
                    .recent_download_events(self.tab_id)
                    .iter()
                    .any(|ev| !prev_download_guids.contains(&ev.guid));
            if download_started {
                let keep_url = if !prev_url.trim().is_empty()
                    && !prev_url.trim().eq_ignore_ascii_case("about:blank")
                {
                    prev_url.to_owned()
                } else {
                    target_url.to_owned()
                };
                return Ok(keep_url);
            }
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
                // Require an authoritative engine commit (`tab.document > prev_doc`, or hash
                // fragment update on the same document). Never trust host-side optimistic
                // `tab.url != prev_url` set by `host.navigate()` when `prev_doc == 0`, which
                // causes newly opened `about:blank` tabs to settle prematurely before CEF loads.
                let doc_committed = is_navigation_document_committed(
                    prev_doc,
                    prev_url,
                    target_url,
                    tab.document,
                    &tab.url,
                );
                if !tab.loading && doc_committed {
                    return Ok(tab.url);
                }
            }
            if !wait_watch_until(&mut state_rx, deadline).await {
                break;
            }
        }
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
            if is_navigation_document_committed(
                prev_doc,
                prev_url,
                target_url,
                tab.document,
                &tab.url,
            ) {
                return Ok(tab.url);
            }
        }
        self.host.stop(self.tab_id);
        Err(BotBrowserError::Cdp(
            "CEF navigation timed out before committing a new document".to_string(),
        ))
    }

    async fn capture_surface_png_fallback(&self, wait_ms: u64) -> Option<Vec<u8>> {
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        let mut state_rx = self.host.subscribe_state();
        loop {
            let _ = state_rx.borrow_and_update();
            if let Some(surface) = self.host.tab_surface(self.tab_id) {
                let mut frame_rx = surface.subscribe_frames();
                loop {
                    let _ = frame_rx.borrow_and_update();
                    if let Some(frame) = surface.latest() {
                        if let Ok(png) = frame.to_png_bytes() {
                            if !png.is_empty() {
                                return Some(png);
                            }
                        }
                    }
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        return None;
                    };
                    if rem.is_zero() {
                        return None;
                    }
                    let surface_replaced = tokio::select! {
                        res = tokio::time::timeout(rem, frame_rx.changed()) => {
                            match res {
                                Ok(Ok(())) => false,
                                Ok(Err(_)) | Err(_) => return None,
                            }
                        }
                        res = state_rx.changed() => {
                            match res {
                                Ok(()) => true,
                                Err(_) => return None,
                            }
                        }
                    };
                    if surface_replaced {
                        break;
                    }
                }
            } else if !wait_watch_until(&mut state_rx, deadline).await {
                return None;
            }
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
    let host_only = !wc.host.starts_with('.') || wc.name.starts_with("__Host-");
    let mut obj = json!({
        "name": wc.name,
        "value": wc.value,
        "domain": wc.host,
        "hostOnly": host_only,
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
    let raw_domain = v
        .get("domain")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let explicit_host_only = v
        .get("hostOnly")
        .or_else(|| v.get("host_only"))
        .and_then(Value::as_bool);
    let (mut host, from_url_only) = if let Some(d) = raw_domain {
        if d.contains("://") {
            (crate::engine::address::host_of(d), true)
        } else {
            (d.to_owned(), false)
        }
    } else {
        let u = v
            .get("url")
            .and_then(Value::as_str)
            .and_then(|u| browser_policy::destination_origin(u).map(|_| u))?;
        (crate::engine::address::host_of(u), true)
    };
    if host.is_empty() {
        return None;
    }
    let force_host_only = from_url_only
        || explicit_host_only == Some(true)
        || crate::browser_sync::is_strictly_host_only_known_cookie(&host, &name);
    if force_host_only {
        host = host.trim_start_matches('.').to_owned();
    } else if explicit_host_only == Some(false) && !host.starts_with('.') {
        host = format!(".{host}");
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
    async fn send_command(&self, method: &str, params: Value) -> Result<Value, BotBrowserError> {
        validate_cdp_command(method, &params)?;
        if !self.host.is_tab_alive(self.tab_id) {
            let _ = self.host.respawn_tab(self.tab_id, None);
        }
        self.bump_unthrottled_lease(true);

        if method == "Page.captureScreenshot" {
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
            return cdp_res.map_err(|e| map_cef_cdp_error(method, e, None));
        }

        self.host
            .send_cdp_async(self.tab_id, method, params)
            .await
            .map_err(|e| map_cef_cdp_error(method, e, None))
    }

    async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
        Ok(format!("cef-engine://tab/{}", self.tab_id))
    }

    fn is_real_browser_transport(&self) -> bool {
        true
    }

    async fn host_navigate(&self, url: &str) -> Result<Value, BotBrowserError> {
        if !self.host.is_tab_alive(self.tab_id) {
            let _ = self.host.respawn_tab(self.tab_id, None);
        }
        self.bump_unthrottled_lease(true);
        let state_rx = self.host.subscribe_state();
        let (prev_doc, prev_url) = self
            .host
            .tab(self.tab_id)
            .map(|t| (t.document, t.url))
            .unwrap_or((0, String::new()));
        let prev_dl_ids: HashSet<String> = self
            .host
            .tab_or_child_downloads(self.tab_id)
            .into_iter()
            .map(|d| d.id)
            .collect();
        let prev_dl_guids: HashSet<String> = self
            .host
            .recent_download_events(self.tab_id)
            .into_iter()
            .map(|ev| ev.guid)
            .collect();
        let target = self
            .host
            .navigate(self.tab_id, url, false)
            .map_err(|code| BotBrowserError::Cdp(format!("navigation refused: {code}")))?;
        let final_url = self
            .wait_for_navigation_settle(
                &target,
                prev_doc,
                &prev_url,
                &prev_dl_ids,
                &prev_dl_guids,
                Duration::from_secs(20),
                state_rx,
            )
            .await?;
        Ok(json!({ "frameId": "main", "url": final_url }))
    }

    async fn host_reload(&self, ignore_cache: bool) -> Result<Value, BotBrowserError> {
        if !self.host.is_tab_alive(self.tab_id) {
            let _ = self.host.respawn_tab(self.tab_id, None);
        }
        self.bump_unthrottled_lease(true);
        let mut state_rx = self.host.subscribe_state();
        self.host.reload(self.tab_id, ignore_cache);
        if self.host.is_connected() {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let _ = state_rx.borrow_and_update();
                if self.host.tab(self.tab_id).is_none_or(|t| !t.loading) {
                    break;
                }
                if !wait_watch_until(&mut state_rx, deadline).await {
                    break;
                }
            }
        }
        Ok(json!({}))
    }

    async fn host_get_navigation_history(&self) -> Result<Value, BotBrowserError> {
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
        Ok(json!({ "currentIndex": current_index, "entries": entries }))
    }

    async fn host_navigate_to_history_entry(&self, entry_id: i64) -> Result<Value, BotBrowserError> {
        match entry_id {
            0 => self.host.back(self.tab_id),
            2 => self.host.forward(self.tab_id),
            _ => {}
        }
        Ok(json!({}))
    }

    async fn host_set_viewport(
        &self,
        width: u32,
        height: u32,
        device_scale_factor: f64,
    ) -> Result<(), BotBrowserError> {
        if self.host.ui_viewport().is_some() {
            return Ok(());
        }
        let w = (width as f32).clamp(240.0, 4096.0);
        let h = (height as f32).clamp(200.0, 4096.0);
        let dpr = if device_scale_factor.is_finite() {
            device_scale_factor.clamp(1.0, 4.0) as f32
        } else {
            1.0
        };
        self.host.resize(self.tab_id, w, h, dpr);
        Ok(())
    }

    async fn host_configure_desktop_locale(
        &self,
        width: u32,
        height: u32,
        locale: &str,
    ) -> Result<(), BotBrowserError> {
        self.host_set_viewport(width, height, 1.0).await?;
        let trimmed = locale.trim();
        if !trimmed.is_empty() {
            self.host.set_locale(trimmed);
        }
        if !self.host.is_connected() {
            return Ok(());
        }
        self.bump_unthrottled_lease(true);
        let _ = self.host.send_cdp_async(self.tab_id, "Page.enable", json!({})).await;
        let _ = self
            .host
            .send_cdp_async(self.tab_id, "Network.enable", json!({}))
            .await;
        let _ = self
            .host
            .send_cdp_async(
                self.tab_id,
                "Target.setAutoAttach",
                json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": false,
                    "flatten": true
                }),
            )
            .await;
        if !trimmed.is_empty() {
            let accept_lang = accept_language_for_locale_cef(trimmed);
            let _ = self
                .host
                .send_cdp_async(
                    self.tab_id,
                    "Emulation.setLocaleOverride",
                    json!({ "locale": trimmed }),
                )
                .await;
            let _ = self
                .host
                .send_cdp_async(
                    self.tab_id,
                    "Network.setExtraHTTPHeaders",
                    json!({ "headers": { "Accept-Language": accept_lang } }),
                )
                .await;
        }
        let _ = self
            .host
            .send_cdp_async(
                self.tab_id,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({
                    "source": crate::observer::FABUSHI_OBSERVER_BOOT_JS,
                    "worldName": crate::observer::FABUSHI_OBSERVER_ISOLATED_WORLD_NAME
                }),
            )
            .await;
        Ok(())
    }

    async fn host_apply_fingerprint_profile(
        &self,
        spec: &browser_policy::FingerprintProfileSpec,
    ) -> Result<(), BotBrowserError> {
        if !spec.locale_geo.locale.trim().is_empty() {
            self.host.set_locale(&spec.locale_geo.locale);
        }
        self.host.update_tab_fingerprint(self.tab_id, spec.clone());
        Ok(())
    }

    async fn host_eval_in_isolated_world(
        &self,
        world_name: &str,
        expression: &str,
    ) -> Result<Value, BotBrowserError> {
        if !self.host.is_tab_alive(self.tab_id) {
            let _ = self.host.respawn_tab(self.tab_id, None);
        }
        self.bump_unthrottled_lease(true);

        let frame_tree = self
            .host
            .send_cdp_async(self.tab_id, "Page.getFrameTree", json!({}))
            .await
            .map_err(|e| map_cef_cdp_error("Page.getFrameTree", e, Some("isolated")))?;
        let frame_id = frame_tree
            .get("frameTree")
            .and_then(|ft| ft.get("frame"))
            .and_then(|f| f.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                BotBrowserError::Cdp(
                    "CEF Page.getFrameTree missing main frame.id for isolated world".to_string(),
                )
            })?
            .to_string();

        let cache_key = (frame_id.clone(), world_name.to_string());
        let cached_ctx = self.isolated_world_contexts.lock().get(&cache_key).copied();
        if let Some(ctx_id) = cached_ctx {
            match self
                .host
                .send_cdp_in_session_async(
                    self.tab_id,
                    "Runtime.evaluate",
                    json!({
                        "expression": expression,
                        "contextId": ctx_id,
                        "returnByValue": true
                    }),
                    None,
                    Some(frame_id.clone()),
                )
                .await
                .map_err(|e| map_cef_cdp_error("Runtime.evaluate", e, Some("isolated")))
            {
                Ok(val) => return Ok(val),
                Err(err) if is_stale_isolated_context_error_cef(&err) => {
                    self.isolated_world_contexts.lock().remove(&cache_key);
                }
                Err(err) => return Err(err),
            }
        }

        let created = self
            .host
            .send_cdp_in_session_async(
                self.tab_id,
                "Page.createIsolatedWorld",
                json!({
                    "frameId": frame_id,
                    "worldName": world_name,
                    "grantUniveralAccess": false
                }),
                None,
                Some(frame_id.clone()),
            )
            .await
            .map_err(|e| map_cef_cdp_error("Page.createIsolatedWorld", e, Some("isolated")))?;
        let ctx_id = created
            .get("executionContextId")
            .and_then(Value::as_i64)
            .filter(|&id| id > 0)
            .ok_or_else(|| {
                BotBrowserError::Cdp(
                    "CEF Page.createIsolatedWorld returned missing/non-positive executionContextId"
                        .to_string(),
                )
            })?;
        self.isolated_world_contexts.lock().insert(cache_key, ctx_id);

        self.host
            .send_cdp_in_session_async(
                self.tab_id,
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "contextId": ctx_id,
                    "returnByValue": true
                }),
                None,
                Some(frame_id),
            )
            .await
            .map_err(|e| map_cef_cdp_error("Runtime.evaluate", e, Some("isolated")))
    }

    async fn send_command_in_session(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, BotBrowserError> {
        let clean_sid = session_id.map(str::trim).filter(|s| !s.is_empty());
        if clean_sid.is_none() {
            return self.send_command(method, params).await;
        }
        validate_cdp_command(method, &params)?;
        if !self.host.is_tab_alive(self.tab_id) {
            let _ = self.host.respawn_tab(self.tab_id, None);
        }
        self.bump_unthrottled_lease(true);
        let frame_id = params
            .get("frameId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                clean_sid.and_then(|sid| {
                    self.host
                        .list_oopif_sessions(self.tab_id)
                        .into_iter()
                        .find(|(_, s)| s == sid)
                        .map(|(fid, _)| fid)
                })
            });
        self.host
            .send_cdp_in_session_async(
                self.tab_id,
                method,
                params,
                clean_sid.map(ToString::to_string),
                frame_id,
            )
            .await
            .map_err(|e| map_cef_cdp_error(method, e, Some("session")))
    }

    fn list_oopif_sessions(&self) -> Vec<(String, String)> {
        self.host.list_oopif_sessions(self.tab_id)
    }

    fn active_js_dialog(&self) -> Option<JsDialogState> {
        self.host.active_js_dialog(self.tab_id)
    }

    fn take_recent_popups(&self) -> Vec<PopupEvent> {
        self.host.take_recent_popups(self.tab_id)
    }

    fn take_recent_file_choosers(&self) -> Vec<FileChooserEvent> {
        self.host.take_recent_file_choosers(self.tab_id)
    }

    fn recent_download_events(&self) -> Vec<CdpDownloadEvent> {
        self.host.recent_download_events(self.tab_id)
    }

    async fn host_get_cookies(&self) -> Result<Vec<Value>, BotBrowserError> {
        let wire = self
            .host
            .list_profile_cookies_async()
            .await
            .map_err(|e| BotBrowserError::Cdp(format!("CEF cookies read: {e}")))?;
        Ok(wire.iter().map(wire_cookie_to_cdp_json).collect())
    }

    async fn host_set_cookies(&self, cookies: &[Value]) -> Result<usize, BotBrowserError> {
        if cookies.is_empty() {
            return Ok(0);
        }
        let wire: Vec<WireCookie> = cookies.iter().filter_map(cdp_json_to_wire_cookie).collect();
        let imported = self
            .host
            .import_profile_cookies_async(wire)
            .await
            .map_err(|e| BotBrowserError::Cdp(format!("CEF cookies import: {e}")))?;
        Ok(imported as usize)
    }

    async fn host_close(&self) -> Result<(), BotBrowserError> {
        self.host.close_tab(self.tab_id);
        Ok(())
    }

    async fn set_file_input_files_sandboxed(
        &self,
        backend_node_id: i64,
        verified_paths: &[PathBuf],
    ) -> Result<Value, BotBrowserError> {
        self.set_file_input_files_sandboxed_in_session(backend_node_id, verified_paths, None)
            .await
    }

    async fn set_file_input_files_sandboxed_in_session(
        &self,
        backend_node_id: i64,
        verified_paths: &[PathBuf],
        session_id: Option<&str>,
    ) -> Result<Value, BotBrowserError> {
        if !self.host.is_tab_alive(self.tab_id) {
            let _ = self.host.respawn_tab(self.tab_id, None);
        }
        self.bump_unthrottled_lease(true);
        let clean_sid = session_id.map(str::trim).filter(|s| !s.is_empty());
        let frame_id = clean_sid.and_then(|sid| {
            self.host
                .list_oopif_sessions(self.tab_id)
                .into_iter()
                .find(|(_, s)| s == sid)
                .map(|(fid, _)| fid)
        });
        self.host
            .upload_files_async(
                self.tab_id,
                backend_node_id,
                verified_paths,
                clean_sid.map(ToString::to_string),
                frame_id,
            )
            .await
            .map_err(|e| BotBrowserError::Cdp(format!("CEF UploadFiles: {e}")))
    }

    async fn host_drop_files_sandboxed(
        &self,
        x: f64,
        y: f64,
        verified_paths: &[PathBuf],
    ) -> Result<(), BotBrowserError> {
        if !self.host.is_tab_alive(self.tab_id) {
            let _ = self.host.respawn_tab(self.tab_id, None);
        }
        self.bump_unthrottled_lease(true);
        self.host
            .drop_files_async(self.tab_id, x, y, verified_paths)
            .await
            .map(|_| ())
            .map_err(|e| BotBrowserError::Cdp(format!("CEF DropFiles: {e}")))
    }

    fn host_observer_events_since(
        &self,
        since_seq: u64,
        limit: usize,
    ) -> Vec<BrowserTransientEvent> {
        self.host
            .host_observer_events_since(self.tab_id, since_seq, limit)
    }

    fn inflight_network_count(&self) -> usize {
        self.host.inflight_network_count(self.tab_id)
    }

    fn last_network_activity_ms(&self) -> i64 {
        self.host.last_network_activity_ms(self.tab_id)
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
    consumed_host_download_ids: Arc<Mutex<HashSet<String>>>,
    allow_offline_dns: bool,
}

impl CefEngineBackend {
    pub fn new(host: Arc<CefEngineHost>, tab_id: u64) -> Self {
        let transport: Arc<dyn CdpTransport> =
            Arc::new(CefEngineCdpTransport::new(Arc::clone(&host), tab_id));
        let cdp_delegate =
            CdpBrowserBackend::from_transport(BrowserBackendKind::CefEngine, transport);
        if let Some(sb) = host.tab_sandbox(tab_id) {
            cdp_delegate.set_sandbox(Some(sb));
        }
        Self {
            host,
            tab_id,
            cdp_delegate,
            consumed_host_download_ids: Arc::new(Mutex::new(HashSet::new())),
            allow_offline_dns: false,
        }
    }

    pub fn with_offline_dns_resolution(mut self, allow: bool) -> Self {
        self.allow_offline_dns = allow;
        self.cdp_delegate = self.cdp_delegate.with_offline_dns_resolution(allow);
        self
    }

    fn effective_allow_offline_dns(&self) -> bool {
        self.allow_offline_dns || is_allow_offline_dns_resolution()
    }

    pub fn host(&self) -> &Arc<CefEngineHost> {
        &self.host
    }

    pub fn tab_id(&self) -> u64 {
        self.tab_id
    }

    pub fn with_origin_policy(self, config: browser_policy::OriginPolicyConfig) -> Self {
        self.cdp_delegate.set_origin_policy(Some(config));
        self
    }

    pub fn set_origin_policy(&self, config: Option<browser_policy::OriginPolicyConfig>) {
        self.cdp_delegate.set_origin_policy(config);
    }

    pub fn origin_policy(&self) -> Option<browser_policy::OriginPolicyConfig> {
        self.cdp_delegate.origin_policy()
    }

    pub fn allow_session_origin(&self, origin: impl Into<String>) {
        self.cdp_delegate.allow_session_origin(origin);
    }

    pub fn session_allowed_origins(&self) -> Vec<String> {
        self.cdp_delegate.session_allowed_origins()
    }

    pub fn with_sandbox(self, sandbox: Arc<SessionSandbox>) -> Self {
        self.set_sandbox(Some(sandbox));
        self
    }

    pub fn set_sandbox(&self, sandbox: Option<Arc<SessionSandbox>>) {
        match sandbox.as_ref() {
            Some(sb) => self.host.bind_tab_sandbox(self.tab_id, Arc::clone(sb)),
            None => self.host.unbind_tab_sandbox(self.tab_id),
        }
        self.cdp_delegate.set_sandbox(sandbox);
    }

    pub fn sandbox(&self) -> Option<Arc<SessionSandbox>> {
        self.cdp_delegate.sandbox()
    }

    pub fn with_host_facts(self, collector: Arc<HostFactsCollector>) -> Self {
        self.cdp_delegate.set_host_facts(Some(collector));
        self
    }

    pub fn set_host_facts(&self, collector: Option<Arc<HostFactsCollector>>) {
        self.cdp_delegate.set_host_facts(collector);
    }

    pub fn host_facts(&self) -> Option<Arc<HostFactsCollector>> {
        self.cdp_delegate.host_facts()
    }

    async fn wait_for_cef_history_settle(
        &self,
        prev_doc: u64,
        prev_url: &str,
        mut state_rx: watch::Receiver<u64>,
    ) {
        if !self.host.is_connected() {
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let _ = state_rx.borrow_and_update();
            if let Some(tab) = self.host.tab(self.tab_id) {
                let changed = tab.document != prev_doc || tab.url != prev_url;
                if !tab.loading && changed {
                    break;
                }
            }
            if !wait_watch_until(&mut state_rx, deadline).await {
                break;
            }
        }
    }

    async fn enforce_cef_post_action_origin_policy(
        &self,
        action: &str,
    ) -> Result<(), BotBrowserError> {
        let tab_opt = self.host.tab(self.tab_id);
        let auth_url = match tab_opt
            .as_ref()
            .map(|t| t.url.trim().to_string())
            .filter(|u| !u.is_empty())
        {
            Some(url) => url,
            None => match self.cdp_delegate.bridge().authoritative_main_frame_url().await {
                Ok(url) => url,
                Err(origin_err) => {
                    let _ = self.host.navigate(self.tab_id, "about:blank", false);
                    self.cdp_delegate.clear_sandbox_uploads_and_record();
                    let deny = BotBrowserError::OriginDenied {
                        code: "authoritative_origin_unavailable".to_string(),
                        reason: format!(
                            "unable to verify authoritative CEF tab URL after {action}: {origin_err}"
                        ),
                    };
                    self.cdp_delegate
                        .record_post_action_block_if_facts("about:blank", action, &deny);
                    return Err(deny);
                }
            },
        };

        let trimmed = auth_url.trim();
        if !trimmed.eq_ignore_ascii_case("about:blank") {
            let policy_opt = self.origin_policy();
            let check_res: Result<(), BotBrowserError> =
                match self.cdp_delegate.validate_and_canonicalize_target_url(trimmed) {
                    Ok((canon, _)) => {
                        validate_navigation_dns_ips_with_offline_opt_in(
                            &canon,
                            policy_opt.as_ref(),
                            self.effective_allow_offline_dns(),
                        )
                        .await
                    }
                    Err(err) => Err(err),
                };
            if let Err(err) = check_res {
                let _ = self.host.navigate(self.tab_id, "about:blank", false);
                self.host.clear_tab_staged_uploads(self.tab_id);
                self.cdp_delegate.clear_sandbox_uploads_and_record();
                if let Some(sandbox) = self.sandbox() {
                    let _ = sandbox.on_origin_changed("about:blank");
                }
                self.cdp_delegate
                    .record_post_action_block_if_facts(trimmed, action, &err);
                if let Some(facts) = self.host_facts() {
                    facts.update_current_page("about:blank", Some("about:blank".to_string()), "");
                }
                return Err(err);
            }
        }

        let origin = if trimmed.eq_ignore_ascii_case("about:blank") {
            "about:blank".to_string()
        } else {
            NormalizedOrigin::parse(trimmed)
                .map(|o| o.as_str().to_string())
                .unwrap_or_else(|_| trimmed.to_string())
        };
        let mut origin_changed = false;
        if let Some(sandbox) = self.sandbox() {
            if let Ok(report) = sandbox.on_origin_changed(&origin) {
                origin_changed = report.origin_changed;
                if origin_changed {
                    self.host.clear_tab_staged_uploads(self.tab_id);
                }
                if report.removed_files > 0 {
                    if let Some(facts) = self.host_facts() {
                        facts.record_uploads_cleaned(report.removed_files);
                    }
                }
            }
            self.cdp_delegate.ingest_sandbox_downloads(Some(&origin));
        }
        if let Some(facts) = self.host_facts() {
            let prev_origin = facts.current_origin();
            if origin_changed || prev_origin.as_deref() != Some(origin.as_str()) {
                let title = tab_opt.map(|t| t.title);
                facts.record_navigation_observation(action, &origin, trimmed, title.as_deref());
            }
        }
        Ok(())
    }
    fn collect_recent_downloads(&self) -> Vec<crate::types::BrowserDownloadedFile> {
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
            .collect()
    }

    fn format_dialog_desc(dlg: &crate::engine::protocol::PageDialog) -> String {
        let kind_str = match dlg.kind {
            crate::engine::protocol::DialogKind::Alert => "alert",
            crate::engine::protocol::DialogKind::Confirm => "confirm",
            crate::engine::protocol::DialogKind::Prompt => "prompt",
            crate::engine::protocol::DialogKind::Leave => "beforeunload",
        };
        if dlg.message.trim().is_empty() {
            format!("[{kind_str}]")
        } else {
            format!("[{kind_str}] {}", dlg.message.trim())
        }
    }

    fn active_dialog_snapshot_if_blocked(&self) -> Option<BrowserSnapshot> {
        let tab = self.host.tab(self.tab_id)?;
        let dlg = tab.prompts.dialog.open().or(tab.agent_dialog.as_ref())?;
        let dialog_desc = Self::format_dialog_desc(dlg);
        let origin = NormalizedOrigin::parse(&tab.url)
            .map(|o| o.as_str().to_owned())
            .unwrap_or_else(|_| tab.url.clone());
        Some(BrowserSnapshot {
            url: tab.url,
            origin,
            title: tab.title,
            text_excerpt: String::new(),
            interactive_elements: Vec::new(),
            redacted_field_count: 0,
            recent_downloads: self.collect_recent_downloads(),
            active_dialog: Some(dialog_desc),
            unsupported_video: self.host.tab_unsupported_video(self.tab_id),
            ..Default::default()
        })
    }
}

/// Returns `true` when navigating from `prev_url` to `target_url` only updates the `#fragment`
/// on the same non-blank document (where Chromium does not fire a full document load or bump
/// `TabSnapshot.document`).
fn same_document_hash_nav(prev_url: &str, target_url: &str) -> bool {
    let prev = prev_url.trim();
    let target = target_url.trim();
    if prev.is_empty()
        || target.is_empty()
        || prev.eq_ignore_ascii_case("about:blank")
        || target.eq_ignore_ascii_case("about:blank")
        || !target.contains('#')
    {
        return false;
    }
    let prev_base = prev.split_once('#').map_or(prev, |(b, _)| b);
    let target_base = target.split_once('#').map_or(target, |(b, _)| b);
    !prev_base.is_empty() && prev_base == target_base
}

/// Returns `true` only when the CEF engine has authoritatively committed a non-blank document
/// (either `tab_doc > prev_doc`, or a same-document `#fragment` transition on the same non-blank
/// URL). Never treats host-side optimistic `tab.url != prev_url` while `tab_doc == 0` as committed.
fn is_navigation_document_committed(
    prev_doc: u64,
    prev_url: &str,
    target_url: &str,
    tab_doc: u64,
    tab_url: &str,
) -> bool {
    let trimmed = tab_url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return false;
    }
    tab_doc > prev_doc
        || (same_document_hash_nav(prev_url, target_url) && trimmed == target_url.trim())
}

#[async_trait]
impl BrowserSessionBackend for CefEngineBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        BrowserBackendKind::CefEngine
    }

    fn sync_origin_policy(&self, policy: Option<browser_policy::OriginPolicyConfig>) {
        self.set_origin_policy(policy);
    }

    fn grant_session_allowed_origin(&self, origin: &str) {
        self.allow_session_origin(origin);
    }

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        let start = Instant::now();
        self.cdp_delegate.mark_action_started();
        let (canonical_url, _) = match self.cdp_delegate.validate_and_canonicalize_target_url(url) {
            Ok(pair) => pair,
            Err(err) => {
                self.cdp_delegate.record_blocked_if_facts(url, &err);
                return Err(err);
            }
        };
        if !canonical_url.eq_ignore_ascii_case("about:blank") {
            let policy_opt = self.origin_policy();
            if let Err(err) = validate_navigation_dns_ips_with_offline_opt_in(
                &canonical_url,
                policy_opt.as_ref(),
                self.effective_allow_offline_dns(),
            )
            .await
            {
                self.cdp_delegate.record_blocked_if_facts(&canonical_url, &err);
                return Err(err);
            }
        }
        let mut state_rx = self.host.subscribe_state();
        let (prev_doc, prev_url, prev_title) = self
            .host
            .tab(self.tab_id)
            .map(|t| (t.document, t.url, t.title))
            .unwrap_or((0, String::new(), String::new()));
        let prev_download_ids: HashSet<String> = self
            .host
            .tab_or_child_downloads(self.tab_id)
            .into_iter()
            .map(|d| d.id)
            .collect();
        let prev_download_guids: HashSet<String> = self
            .host
            .recent_download_events(self.tab_id)
            .into_iter()
            .map(|ev| ev.guid)
            .collect();

        let _target = self
            .host
            .navigate(self.tab_id, &canonical_url, false)
            .map_err(|code| BotBrowserError::Cdp(format!("navigation refused: {code}")))?;

        let deadline = Instant::now() + Duration::from_secs(20);
        let mut resolved_tab: Option<(String, String)> = None;
        let mut attachment_download_started = false;
        if canonical_url.eq_ignore_ascii_case("about:blank") {
            resolved_tab = Some(("about:blank".to_string(), String::new()));
        } else {
            loop {
                let _ = state_rx.borrow_and_update();
                let download_started = self
                    .host
                    .tab_or_child_downloads(self.tab_id)
                    .iter()
                    .any(|d| !prev_download_ids.contains(&d.id))
                    || self
                        .host
                        .recent_download_events(self.tab_id)
                        .iter()
                        .any(|ev| !prev_download_guids.contains(&ev.guid));
                if download_started {
                    attachment_download_started = true;
                    break;
                }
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
                    // Require an authoritative engine commit (`tab.document > prev_doc`, or hash
                    // fragment update on the same document). Never trust host-side optimistic
                    // `tab.url != prev_url` set by `host.navigate()` when `prev_doc == 0`, which
                    // would misreport a refused/stalled load as `Ok`.
                    let doc_committed = is_navigation_document_committed(
                        prev_doc,
                        &prev_url,
                        &canonical_url,
                        tab.document,
                        &tab.url,
                    );
                    if !tab.loading && doc_committed {
                        resolved_tab = Some((tab.url, tab.title));
                        break;
                    }
                }
                if !wait_watch_until(&mut state_rx, deadline).await {
                    break;
                }
            }
        }

        if attachment_download_started {
            // `Content-Disposition: attachment` responses initiate a download without committing
            // a new document (CEF cancels the navigation with ERR_ABORTED). Return cleanly
            // without calling `host.stop()` (which could abort the download) or wiping `uploads/`.
            let active_url = if !prev_url.trim().is_empty()
                && !prev_url.trim().eq_ignore_ascii_case("about:blank")
            {
                prev_url
            } else {
                canonical_url
            };
            let origin = NormalizedOrigin::parse(&active_url)
                .map(|o| o.as_str().to_owned())
                .unwrap_or_else(|_| active_url.clone());
            return Ok(NavigationResult {
                url: active_url,
                origin,
                title: prev_title,
                duration_ms: start.elapsed().as_millis() as u64,
                backend: BrowserBackendKind::CefEngine,
            });
        }

        let (final_url, title) = match resolved_tab {
            Some(pair) => pair,
            None => {
                // Fail-Closed: if a new document actually committed (e.g. a heavy SPA still
                // fetching background subresources after `on_load_start`), proceed using its
                // authoritative URL so the mandatory post-redirect SSRF/origin check below runs.
                // If no new document committed at all, stop the stalled load without blanking a
                // pre-validated tab into `about:blank` (unless an unexpected non-blank URL is
                // present) and wipe uploads/.
                let committed_tab = self.host.tab(self.tab_id).filter(|t| {
                    is_navigation_document_committed(
                        prev_doc,
                        &prev_url,
                        &canonical_url,
                        t.document,
                        &t.url,
                    )
                });
                if let Some(t) = committed_tab {
                    (t.url, t.title)
                } else {
                    if let Some(tab) = self.host.tab(self.tab_id) {
                        if let Some(refusal) = tab.prompts.refusal {
                            self.cdp_delegate.clear_sandbox_uploads_and_record();
                            return Err(BotBrowserError::Cdp(format!(
                                "navigation refused: {}",
                                refusal.code
                            )));
                        }
                        if let Some(err) = tab.load_error {
                            self.cdp_delegate.clear_sandbox_uploads_and_record();
                            return Err(BotBrowserError::Cdp(format!("navigation failed: {err}")));
                        }
                    }
                    self.host.stop(self.tab_id);
                    self.cdp_delegate.clear_sandbox_uploads_and_record();
                    let err = BotBrowserError::Cdp(
                        "CEF navigation failed closed: authoritative post-navigation document did not commit"
                            .to_string(),
                    );
                    tracing::warn!(
                        tab_id = self.tab_id,
                        phase = "cef_navigate_settle",
                        elapsed_ms = start.elapsed().as_millis() as u64,
                        "CEF navigation failed closed: document did not commit before timeout"
                    );
                    if let Some(facts) = self.host_facts() {
                        facts.record_blocked_origin(
                            &canonical_url,
                            browser_policy::destination_origin(&canonical_url),
                            "authoritative_origin_unavailable",
                            err.to_string(),
                        );
                    }
                    return Err(err);
                }
            }
        };

        // Secondary post-redirect origin verification prevents allowlisted open-redirect escapes
        // and post-redirect DNS rebinding to private/loopback/metadata IPs.
        if !final_url.trim().eq_ignore_ascii_case("about:blank") {
            let post_check: Result<(), BotBrowserError> =
                match self.cdp_delegate.validate_and_canonicalize_target_url(&final_url) {
                    Ok((final_canon, _)) => {
                        let policy_opt = self.origin_policy();
                        validate_navigation_dns_ips_with_offline_opt_in(
                            &final_canon,
                            policy_opt.as_ref(),
                            self.effective_allow_offline_dns(),
                        )
                        .await
                    }
                    Err(err) => Err(err),
                };
            if let Err(err) = post_check {
                tracing::warn!(
                    tab_id = self.tab_id,
                    phase = "cef_post_redirect_policy",
                    error = %err,
                    "CEF post-redirect origin policy denied navigation; resetting tab to about:blank"
                );
                let _ = self.host.navigate(self.tab_id, "about:blank", false);
                self.cdp_delegate.clear_sandbox_uploads_and_record();
                self.cdp_delegate.record_blocked_if_facts(&final_url, &err);
                return Err(err);
            }
        }

        let origin = NormalizedOrigin::parse(&final_url)
            .map(|o| o.as_str().to_owned())
            .unwrap_or_else(|_| final_url.clone());

        if let Some(sandbox) = self.sandbox() {
            if let Ok(report) = sandbox.on_origin_changed(&origin) {
                if report.origin_changed {
                    self.host.clear_tab_staged_uploads(self.tab_id);
                }
                if report.removed_files > 0 {
                    if let Some(facts) = self.host_facts() {
                        facts.record_uploads_cleaned(report.removed_files);
                    }
                }
            }
        }
        if let Some(facts) = self.host_facts() {
            facts.record_navigation_observation("navigate", &origin, &final_url, Some(&title));
        }
        self.cdp_delegate.ref_registry().lock().invalidate_all("main");

        Ok(NavigationResult {
            url: final_url,
            origin,
            title,
            duration_ms: start.elapsed().as_millis() as u64,
            backend: BrowserBackendKind::CefEngine,
        })
    }

    async fn go_back(&self) -> Result<(), BotBrowserError> {
        let state_rx = self.host.subscribe_state();
        let (prev_doc, prev_url) = self
            .host
            .tab(self.tab_id)
            .map(|t| (t.document, t.url))
            .unwrap_or((0, String::new()));
        self.host.back(self.tab_id);
        self.wait_for_cef_history_settle(prev_doc, &prev_url, state_rx)
            .await;
        self.cdp_delegate.ref_registry().lock().invalidate_all("main");
        self.enforce_cef_post_action_origin_policy("go_back").await
    }

    async fn go_forward(&self) -> Result<(), BotBrowserError> {
        let state_rx = self.host.subscribe_state();
        let (prev_doc, prev_url) = self
            .host
            .tab(self.tab_id)
            .map(|t| (t.document, t.url))
            .unwrap_or((0, String::new()));
        self.host.forward(self.tab_id);
        self.wait_for_cef_history_settle(prev_doc, &prev_url, state_rx)
            .await;
        self.cdp_delegate.ref_registry().lock().invalidate_all("main");
        self.enforce_cef_post_action_origin_policy("go_forward")
            .await
    }

    async fn reload(&self) -> Result<(), BotBrowserError> {
        let state_rx = self.host.subscribe_state();
        let (prev_doc, prev_url) = self
            .host
            .tab(self.tab_id)
            .map(|t| (t.document, t.url))
            .unwrap_or((0, String::new()));
        self.host.reload(self.tab_id, false);
        self.wait_for_cef_history_settle(prev_doc, &prev_url, state_rx)
            .await;
        self.cdp_delegate.ref_registry().lock().invalidate_all("main");
        self.enforce_cef_post_action_origin_policy("reload").await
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
        if let Some(blocked) = self.active_dialog_snapshot_if_blocked() {
            return Ok(blocked);
        }
        let mut snap = self.cdp_delegate.snapshot_dom().await?;
        snap.recent_downloads = self.collect_recent_downloads();
        snap.unsupported_video = self.host.tab_unsupported_video(self.tab_id);
        if snap.active_dialog.is_none() {
            if let Some(tab) = self.host.tab(self.tab_id) {
                if let Some(dlg) = tab.prompts.dialog.open().or(tab.agent_dialog.as_ref()) {
                    snap.active_dialog = Some(Self::format_dialog_desc(dlg));
                }
            }
        }
        Ok(snap)
    }

    async fn eval_js(&self, script: &str) -> Result<Value, BotBrowserError> {
        self.cdp_delegate.eval_js(script).await
    }

    async fn eval_observer_js(&self, script: &str) -> Result<Value, BotBrowserError> {
        self.cdp_delegate.eval_observer_js(script).await
    }

    fn host_observer_events_since(
        &self,
        since_seq: u64,
        limit: usize,
    ) -> Vec<BrowserTransientEvent> {
        self.cdp_delegate.host_observer_events_since(since_seq, limit)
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
        // Route strictly through `cdp_delegate` -> `Input.dispatchKeyEvent` -> `InputGuard`
        // (which asserts OSR `set_focus(1)` and verifies frame authority). Never fall back to the
        // human `HostMsg::Key` channel (which flips `user_reclaimed`, grants `popup_credit`, drops
        // non-canonical keys, and fabricates `ok: true` even when disconnected).
        self.cdp_delegate.press_key(key).await
    }

    async fn press_key_with_options(
        &self,
        key: &str,
        locator: Option<&SemanticLocator>,
        modifiers: u8,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .press_key_with_options(key, locator, modifiers)
            .await
    }

    async fn scroll(&self, delta_x: f64, delta_y: f64) -> Result<ActionOutcome, BotBrowserError> {
        // Route through `cdp_delegate` -> CDP `Input.dispatchMouseEvent(mouseWheel)` at viewport
        // center with standard positive-down delta sign, `InputGuard` enforcement, and scroll-delta
        // fallback (instead of raw `HostMsg::Wheel` at hardcoded off-viewport `(640, 400)` with
        // inverted CEF sign).
        self.cdp_delegate.scroll(delta_x, delta_y).await
    }

    async fn wait_for_locator(
        &self,
        locator: &SemanticLocator,
        timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate.wait_for_locator(locator, timeout_ms).await
    }

    fn bind_sandbox(&self, sandbox: Arc<SessionSandbox>) {
        self.set_sandbox(Some(sandbox));
    }

    fn bound_sandbox(&self) -> Option<Arc<SessionSandbox>> {
        self.sandbox()
    }

    async fn upload_sandboxed_files(
        &self,
        locator: &SemanticLocator,
        verified_paths: &[PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .upload_sandboxed_files(locator, verified_paths)
            .await
    }

    async fn inspect_page_protection_signals(
        &self,
    ) -> Result<PageProtectionSignals, BotBrowserError> {
        self.cdp_delegate.inspect_page_protection_signals().await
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
            let normalized_filter = domain_filter
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|d| {
                    let norm = d.trim_start_matches('.').to_ascii_lowercase();
                    let dot = format!(".{norm}");
                    (norm, dot)
                });
            let mut out = Vec::new();
            for wc in wire_cookies {
                if let Some((ref norm_filter, ref dot_filter)) = normalized_filter {
                    let norm_host = wc.host.trim().trim_start_matches('.').to_ascii_lowercase();
                    if norm_host != *norm_filter && !norm_host.ends_with(dot_filter.as_str()) {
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
        let has_disallowed = |s: &str| {
            s.chars()
                .any(|c| c.is_ascii_control() || matches!(c, '\r' | '\n' | '\0' | ';'))
        };
        let mut normalized_cookies: Vec<BrowserCookie> = Vec::with_capacity(cookies.len());
        let mut wire: Vec<WireCookie> = Vec::with_capacity(cookies.len());
        for cookie in cookies {
            if has_disallowed(&cookie.name)
                || has_disallowed(&cookie.value)
                || has_disallowed(&cookie.domain)
                || has_disallowed(&cookie.path)
            {
                return Err(BotBrowserError::CookieImport(
                    "cookie contains disallowed control characters or ';'".to_string(),
                ));
            }
            if cookie.name.trim().is_empty() {
                continue;
            }
            let mut normalized = cookie.clone();
            crate::session_import::validate_and_normalize_cookie(&mut normalized)?;
            wire.push(crate::browser_sync::browser_cookie_to_wire_cookie(
                &normalized,
            ));
            normalized_cookies.push(normalized);
        }
        if wire.is_empty() {
            return Ok(0);
        }
        if let Ok(n) = self.host.import_profile_cookies_async(wire).await {
            return Ok(n as usize);
        }
        self.cdp_delegate.import_cookies(&normalized_cookies).await
    }

    async fn dispatch_pointer_event(
        &self,
        event: PointerInputEvent,
    ) -> Result<(), BotBrowserError> {
        // Route through `cdp_delegate` -> CDP `Input.dispatchMouseEvent` so pointer/wheel sign
        // conventions, `InputGuard` security verification, OSR focus, and error propagation stay
        // consistent without spoofing human `user_reclaimed` / `popup_credit`.
        self.cdp_delegate.dispatch_pointer_event(event).await
    }

    async fn dispatch_key_event(&self, event: KeyInputEvent) -> Result<(), BotBrowserError> {
        // Route through `cdp_delegate` -> CDP `Input.dispatchKeyEvent` / `Input.insertText` so
        // `RawKeyDown`/`KeyDown`/`Char`/`KeyUp`, `unmodified_text`, `native_virtual_key_code`,
        // `InputGuard`, and OSR focus are all enforced cleanly without spoofing human `HostMsg::Key`.
        self.cdp_delegate.dispatch_key_event(event).await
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
        if self.host.ui_viewport().is_some() {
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

    async fn snapshot_dom_with_options(
        &self,
        options: &crate::snapshot_v2::SnapshotCaptureOptions,
    ) -> Result<BrowserSnapshot, BotBrowserError> {
        if let Some(blocked) = self.active_dialog_snapshot_if_blocked() {
            return Ok(blocked);
        }
        let mut snap = self.cdp_delegate.snapshot_dom_with_options(options).await?;
        snap.recent_downloads = self.collect_recent_downloads();
        snap.unsupported_video = self.host.tab_unsupported_video(self.tab_id);
        if snap.active_dialog.is_none() {
            if let Some(tab) = self.host.tab(self.tab_id) {
                if let Some(dlg) = tab.prompts.dialog.open().or(tab.agent_dialog.as_ref()) {
                    snap.active_dialog = Some(Self::format_dialog_desc(dlg));
                }
            }
        }
        Ok(snap)
    }

    async fn handle_js_dialog(
        &self,
        accept: bool,
        prompt_text: Option<&str>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let start = Instant::now();
        let has_prompt_dialog = self
            .host
            .tab(self.tab_id)
            .is_some_and(|t| t.prompts.dialog.open().is_some());
        if has_prompt_dialog && !accept && prompt_text.is_none() && self.host.dismiss_active_dialog(self.tab_id) {
            return Ok(ActionOutcome {
                ok: true,
                operation: "handle_js_dialog".to_owned(),
                duration_ms: start.elapsed().as_millis() as u64,
                matched_strategy: Some("cef_dialog".to_owned()),
                matched_selector: None,
                x: None,
                y: None,
                extracted_text: None,
            });
        }
        self.cdp_delegate.handle_js_dialog(accept, prompt_text).await
    }

    async fn click_locator_with_options(
        &self,
        locator: &SemanticLocator,
        options: &ClickOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .click_locator_with_options(locator, options)
            .await
    }

    async fn click_coords_with_options(
        &self,
        x: f64,
        y: f64,
        options: &ClickOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .click_coords_with_options(x, y, options)
            .await
    }

    async fn mouse_move_steps(
        &self,
        x: f64,
        y: f64,
        steps: u32,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate.mouse_move_steps(x, y, steps).await
    }

    async fn mouse_down(
        &self,
        x: f64,
        y: f64,
        button: PointerButton,
        click_count: u8,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .mouse_down(x, y, button, click_count)
            .await
    }

    async fn mouse_up(
        &self,
        x: f64,
        y: f64,
        button: PointerButton,
        click_count: u8,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate.mouse_up(x, y, button, click_count).await
    }

    async fn mouse_wheel_at(
        &self,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .mouse_wheel_at(x, y, delta_x, delta_y)
            .await
    }

    async fn fill_locator_with_options(
        &self,
        locator: &SemanticLocator,
        value: &str,
        options: &FillOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .fill_locator_with_options(locator, value, options)
            .await
    }

    async fn keyboard_down(&self, key: &str) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate.keyboard_down(key).await
    }

    async fn keyboard_up(&self, key: &str) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate.keyboard_up(key).await
    }

    async fn keyboard_type(
        &self,
        text: &str,
        delay_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate.keyboard_type(text, delay_ms).await
    }

    async fn select_options_multi(
        &self,
        locator: &SemanticLocator,
        selections: &[SelectChoice],
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .select_options_multi(locator, selections)
            .await
    }

    async fn wait_for_locator_state(
        &self,
        locator: &SemanticLocator,
        state: WaitElementState,
        timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .wait_for_locator_state(locator, state, timeout_ms)
            .await
    }

    async fn wait_for_function(
        &self,
        expression: &str,
        timeout_ms: u64,
        polling_ms: u64,
    ) -> Result<ReadOnlyEvalResult, BotBrowserError> {
        self.cdp_delegate
            .wait_for_function(expression, timeout_ms, polling_ms)
            .await
    }

    async fn wait_for_url_match(
        &self,
        pattern: &str,
        timeout_ms: u64,
    ) -> Result<String, BotBrowserError> {
        self.cdp_delegate.wait_for_url_match(pattern, timeout_ms).await
    }

    async fn wait_for_file_chooser(
        &self,
        timeout_ms: u64,
    ) -> Result<FileChooserEvent, BotBrowserError> {
        self.cdp_delegate.wait_for_file_chooser(timeout_ms).await
    }

    async fn set_file_chooser_files(
        &self,
        backend_node_id: i64,
        verified_paths: &[PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .set_file_chooser_files(backend_node_id, verified_paths)
            .await
    }

    async fn wait_for_download(
        &self,
        timeout_ms: u64,
    ) -> Result<SandboxDownloadRecord, BotBrowserError> {
        if self.sandbox().is_some() {
            let res = self.cdp_delegate.wait_for_download(timeout_ms).await;
            return match res {
                Ok(rec) => Ok(rec),
                Err(BotBrowserError::Cdp(msg)) if msg.contains("canceled") => {
                    if let Some(detail) = self
                        .host
                        .tab_or_child_downloads(self.tab_id)
                        .into_iter()
                        .rev()
                        .find(|d| d.state == DownloadState::Failed && d.error.is_some())
                        .and_then(|d| d.error.map(|e| format!("download '{}' failed: {e}", d.name)))
                    {
                        Err(BotBrowserError::Cdp(detail))
                    } else {
                        Err(BotBrowserError::Cdp(msg))
                    }
                }
                Err(err) => Err(err),
            };
        }

        // Unsandboxed Desktop Bot tabs: monitor CEF host downloads for this tab (and adopted
        // popups) reactively via `subscribe_state()`, verifying dangerous-download policy and
        // streaming SHA-256 without requiring a pre-bound `SessionSandbox`.
        let mut state_rx = self.host.subscribe_state();
        let call_started_ms = chrono::Utc::now().timestamp_millis();
        let last_action_ms = self.cdp_delegate.last_action_started_ms();
        let recent_cutoff_ms = if last_action_ms > 0
            && call_started_ms.saturating_sub(last_action_ms) <= 15_000
        {
            last_action_ms.saturating_sub(500)
        } else {
            call_started_ms.saturating_sub(3_000)
        };
        let event_ts_by_id: HashMap<String, i64> = self
            .host
            .recent_download_events(self.tab_id)
            .into_iter()
            .map(|ev| (ev.guid, ev.updated_at_ms))
            .collect();
        let initial_downloads = self.host.tab_or_child_downloads(self.tab_id);
        let baseline_completed: HashMap<String, String> = {
            let consumed = self.consumed_host_download_ids.lock();
            initial_downloads
                .iter()
                .filter(|d| d.state == DownloadState::Completed)
                .filter(|d| {
                    consumed.contains(&d.id)
                        || event_ts_by_id
                            .get(&d.id)
                            .copied()
                            .unwrap_or(0)
                            < recent_cutoff_ms
                })
                .map(|d| (d.id.clone(), d.path.clone()))
                .collect()
        };
        let baseline_failed: HashSet<String> = initial_downloads
            .iter()
            .filter(|d| d.state == DownloadState::Failed)
            .map(|d| d.id.clone())
            .collect();
        let mut last_bytes: HashMap<String, u64> = HashMap::new();
        let base_timeout = Duration::from_millis(timeout_ms.max(1));
        let now = Instant::now();
        let hard_deadline = now
            + Duration::from_millis(
                timeout_ms
                    .max(1)
                    .saturating_mul(4)
                    .clamp(timeout_ms.max(1), 600_000),
            );
        let mut stall_deadline = now + base_timeout;

        loop {
            let _ = state_rx.borrow_and_update();
            let downloads = self.host.tab_or_child_downloads(self.tab_id);
            let mut progress_advanced = false;
            for dl in &downloads {
                if dl.state == DownloadState::Pending {
                    let prev = last_bytes.get(&dl.id).copied().unwrap_or(0);
                    if dl.bytes > prev {
                        last_bytes.insert(dl.id.clone(), dl.bytes);
                        progress_advanced = true;
                    }
                }
            }
            if progress_advanced {
                stall_deadline = (Instant::now() + base_timeout).min(hard_deadline);
            }

            if let Some(failed) = downloads
                .iter()
                .rev()
                .find(|d| d.state == DownloadState::Failed && !baseline_failed.contains(&d.id))
            {
                let reason = failed
                    .error
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("canceled");
                return Err(BotBrowserError::Cdp(format!(
                    "download '{}' failed: {reason}",
                    failed.name
                )));
            }

            let completed_opt = {
                let consumed = self.consumed_host_download_ids.lock();
                downloads
                    .iter()
                    .rev()
                    .find(|d| {
                        d.state == DownloadState::Completed
                            && !consumed.contains(&d.id)
                            && baseline_completed.get(&d.id).map(String::as_str)
                                != Some(d.path.as_str())
                    })
                    .cloned()
            };

            if let Some(done) = completed_opt {
                if browser_policy::is_dangerous_download(&done.name, &done.mime) {
                    self.consumed_host_download_ids.lock().insert(done.id.clone());
                    return Err(BotBrowserError::PermissionDenied(format!(
                        "blocked dangerous download '{}' ({})",
                        done.name, done.mime
                    )));
                }
                if done.path.trim().is_empty() {
                    self.consumed_host_download_ids.lock().insert(done.id.clone());
                    return Err(BotBrowserError::Io(format!(
                        "completed download '{}' has empty file path",
                        done.name
                    )));
                }
                let path_buf = PathBuf::from(&done.path);
                let hash_res = tokio::task::spawn_blocking(move || {
                    hash_regular_file_sha256_streaming(&path_buf)
                })
                .await
                .map_err(|e| BotBrowserError::Io(format!("download hash task failed: {e}")))??;
                let (canonical_path, size_bytes, sha256) = hash_res;
                self.consumed_host_download_ids.lock().insert(done.id.clone());
                let source_origin = done
                    .source_url
                    .as_deref()
                    .and_then(browser_policy::destination_origin)
                    .or_else(|| {
                        self.host
                            .tab(self.tab_id)
                            .and_then(|t| browser_policy::destination_origin(&t.url))
                    });
                let record = SandboxDownloadRecord {
                    file_name: done.name,
                    sandbox_path: canonical_path,
                    size_bytes,
                    sha256,
                    source_origin,
                    downloaded_at_ms: chrono::Utc::now().timestamp_millis(),
                };
                if let Some(facts) = self.host_facts() {
                    facts.record_download(record.clone());
                }
                return Ok(record);
            }

            if Instant::now() >= stall_deadline {
                return Err(BotBrowserError::SidecarTimeout {
                    method: "wait_for_download".to_string(),
                    timeout_ms,
                });
            }
            let wait_until = (Instant::now() + Duration::from_millis(100)).min(stall_deadline);
            let _ = wait_watch_until(&mut state_rx, wait_until).await;
        }
    }

    async fn trigger_browser_download(
        &self,
        url: &str,
        suggested_filename: Option<&str>,
    ) -> Result<(), BotBrowserError> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Err(BotBrowserError::OriginDenied {
                code: "invalid_scheme_or_credentials".to_string(),
                reason: "trigger_browser_download requires a non-empty URL".to_string(),
            });
        }
        if let Some(name) = suggested_filename.map(str::trim).filter(|s| !s.is_empty()) {
            if browser_policy::is_dangerous_download(name, "") {
                return Err(BotBrowserError::PermissionDenied(format!(
                    "trigger_browser_download refused dangerous filename '{name}'"
                )));
            }
        }
        if !browser_policy::download_url_allowed(trimmed) {
            let err = BotBrowserError::OriginDenied {
                code: "invalid_scheme_or_credentials".to_string(),
                reason: "download URL scheme or credentials are not permitted".to_string(),
            };
            self.cdp_delegate.record_blocked_if_facts(trimmed, &err);
            return Err(err);
        }
        if is_unsafe_data_download_url(trimmed) {
            return Err(BotBrowserError::PermissionDenied(
                "trigger_browser_download refused executable/HTML/script data: URL".to_string(),
            ));
        }

        let tab_source_url = self
            .host
            .tab(self.tab_id)
            .map(|t| t.url)
            .filter(|u| {
                let t = u.trim();
                !t.is_empty() && !t.eq_ignore_ascii_case("about:blank")
            });
        let lower = trimmed.to_ascii_lowercase();
        let target_url = if lower.starts_with("blob:") {
            let inner = &trimmed[5..];
            if !inner.to_ascii_lowercase().starts_with("null/") {
                let mut cached_src = tab_source_url.clone().map(Some);
                if let Err(err) = self
                    .cdp_delegate
                    .validate_download_or_fetch_url(inner, &mut cached_src)
                    .await
                {
                    self.cdp_delegate.record_blocked_if_facts(inner, &err);
                    return Err(err);
                }
            }
            trimmed.to_string()
        } else if lower.starts_with("data:") {
            trimmed.to_string()
        } else {
            let mut cached_src = tab_source_url.clone().map(Some);
            let (canon, _) = match self
                .cdp_delegate
                .validate_download_or_fetch_url(trimmed, &mut cached_src)
                .await
            {
                Ok(pair) => pair,
                Err(err) => {
                    self.cdp_delegate.record_blocked_if_facts(trimmed, &err);
                    return Err(err);
                }
            };
            if canon.eq_ignore_ascii_case("about:blank") {
                return Err(BotBrowserError::OriginDenied {
                    code: "invalid_scheme_or_credentials".to_string(),
                    reason: "trigger_browser_download cannot download about:blank".to_string(),
                });
            }
            let policy_opt = self.origin_policy();
            if let Err(err) = validate_navigation_dns_ips_with_offline_opt_in(
                &canon,
                policy_opt.as_ref(),
                self.effective_allow_offline_dns(),
            )
            .await
            {
                self.cdp_delegate.record_blocked_if_facts(&canon, &err);
                return Err(err);
            }
            canon
        };

        self.cdp_delegate.mark_action_started();
        self.host.start_agent_download(
            self.tab_id,
            target_url,
            suggested_filename
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        );
        Ok(())
    }

    async fn wait_for_popup(&self, timeout_ms: u64) -> Result<PopupEvent, BotBrowserError> {
        let baseline_children: HashSet<u64> = self
            .host
            .child_tabs(self.tab_id)
            .into_iter()
            .map(|t| t.id)
            .collect();
        let deadline = tokio::time::Instant::now()
            .checked_add(Duration::from_millis(timeout_ms.max(1)));
        loop {
            let popups = self.take_recent_popups();
            if let Some(mut pop) = popups.into_iter().next() {
                if pop.title.is_empty() {
                    if let Some(tid) = pop
                        .target_id
                        .strip_prefix("cef-tab-")
                        .and_then(|s| s.parse::<u64>().ok())
                        .or_else(|| pop.target_id.parse::<u64>().ok())
                    {
                        if let Some(tab) = self.host.tab(tid) {
                            if !tab.title.is_empty() {
                                pop.title = tab.title;
                            }
                            if (pop.url.is_empty() || pop.url.eq_ignore_ascii_case("about:blank"))
                                && !tab.url.is_empty()
                            {
                                pop.url = tab.url;
                            }
                        }
                    }
                }
                return Ok(pop);
            }
            for child in self.host.child_tabs(self.tab_id) {
                if !baseline_children.contains(&child.id) {
                    return Ok(PopupEvent {
                        target_id: format!("cef-tab-{}", child.id),
                        url: child.url,
                        title: child.title,
                        opener_target_id: Some(format!("cef-tab-{}", self.tab_id)),
                        opener_frame_id: None,
                        opened_at_ms: chrono::Utc::now().timestamp_millis(),
                    });
                }
            }
            if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                return Err(BotBrowserError::SidecarTimeout {
                    method: "wait_for_popup".to_string(),
                    timeout_ms,
                });
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }

    fn active_js_dialog(&self) -> Option<JsDialogState> {
        self.host
            .active_js_dialog(self.tab_id)
            .or_else(|| self.cdp_delegate.active_js_dialog())
    }

    fn take_recent_popups(&self) -> Vec<PopupEvent> {
        let mut popups = self.host.take_recent_popups(self.tab_id);
        let extra = self.cdp_delegate.take_recent_popups();
        for evt in extra {
            if !popups.iter().any(|p| p.target_id == evt.target_id && p.url == evt.url) {
                popups.push(evt);
            }
        }
        popups
    }

    async fn import_local_storage(
        &self,
        storage: &LocalStorageMap,
    ) -> Result<usize, BotBrowserError> {
        self.cdp_delegate.import_local_storage(storage).await
    }

    async fn export_local_storage(&self) -> Result<LocalStorageMap, BotBrowserError> {
        self.cdp_delegate.export_local_storage().await
    }

    async fn drop_sandboxed_files(
        &self,
        locator: &SemanticLocator,
        verified_paths: &[PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .drop_sandboxed_files(locator, verified_paths)
            .await
    }

    async fn drag_locator(
        &self,
        source: &SemanticLocator,
        target: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate.drag_locator(source, target).await
    }

    async fn drag_coords(
        &self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .drag_coords(from_x, from_y, to_x, to_y)
            .await
    }

    async fn scroll_target_into_view_or_container(
        &self,
        locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate
            .scroll_target_into_view_or_container(locator)
            .await
    }

    async fn paste_rich_text(
        &self,
        locator: &SemanticLocator,
        text: &str,
        html: Option<&str>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.cdp_delegate.paste_rich_text(locator, text, html).await
    }

    async fn stop_loading_and_probe(
        &self,
    ) -> Result<crate::types::NavigationRecoveryReport, BotBrowserError> {
        self.host.stop(self.tab_id);
        match self.cdp_delegate.stop_loading_and_probe().await {
            Ok(report) => Ok(report),
            Err(err) => {
                if let Some(tab) = self.host.tab(self.tab_id) {
                    Ok(crate::types::NavigationRecoveryReport {
                        committed: !tab.url.is_empty() && !tab.url.eq_ignore_ascii_case("about:blank"),
                        stopped: true,
                        current_url: tab.url,
                    })
                } else {
                    Err(err)
                }
            }
        }
    }

    async fn intercept_unexpected_file_chooser(
        &self,
        enabled: bool,
    ) -> Result<(), BotBrowserError> {
        self.cdp_delegate
            .intercept_unexpected_file_chooser(enabled)
            .await
    }

    async fn page_fetch(
        &self,
        url: &str,
        method: &str,
        headers: &HashMap<String, String>,
        body: Option<&str>,
    ) -> Result<crate::types::PageFetchResponse, BotBrowserError> {
        self.cdp_delegate
            .page_fetch(url, method, headers, body)
            .await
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
            let dismissed = host
                .dismiss_active_dialog_async(tab_id)
                .await
                .map_err(|e| BotBrowserError::Cdp(format!("CEF dismiss_dialog: {e}")))?;
            if dismissed {
                Ok("Dismissed active JavaScript dialog on browser tab.".to_owned())
            } else {
                Ok("No active JavaScript dialog found on browser tab.".to_owned())
            }
        }
        "reload" | "hard_reload" => {
            let ignore_cache = normalized == "hard_reload";
            let mut state_rx = host.subscribe_state();
            host.reload(tab_id, ignore_cache);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let _ = state_rx.borrow_and_update();
                if host.tab(tab_id).is_none_or(|t| !t.loading) {
                    break;
                }
                if !wait_watch_until(&mut state_rx, deadline).await {
                    break;
                }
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
            let mut state_rx = host.subscribe_state();
            if host.respawn_tab(tab_id, cur_url.as_deref()) {
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    let _ = state_rx.borrow_and_update();
                    if host.tab(tab_id).is_none_or(|t| !t.loading) {
                        break;
                    }
                    if !wait_watch_until(&mut state_rx, deadline).await {
                        break;
                    }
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

/// Production [`SessionTransportFactory`] backed by the Fabushi CEF 156 sidecar engine.
pub struct CefEngineSessionFactory {
    host: Mutex<Option<Arc<CefEngineHost>>>,
    host_pool: Mutex<Option<Arc<CefEngineHostPool>>>,
    profile_manager: Mutex<Option<Arc<FingerprintProfileManager>>>,
    proxy_bridge_manager: Mutex<Option<Arc<ProxyBridgeManager>>>,
    session_tabs: Mutex<HashMap<String, u64>>,
    session_hosts: Mutex<HashMap<String, (Arc<CefEngineHost>, u64, Option<String>)>>,
    session_options: Mutex<HashMap<String, OpenTabOptions>>,
    session_profiles: Mutex<HashMap<String, String>>,
    default_isolated: bool,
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
            host_pool: Mutex::new(None),
            profile_manager: Mutex::new(None),
            proxy_bridge_manager: Mutex::new(None),
            session_tabs: Mutex::new(HashMap::new()),
            session_hosts: Mutex::new(HashMap::new()),
            session_options: Mutex::new(HashMap::new()),
            session_profiles: Mutex::new(HashMap::new()),
            default_isolated: false,
        }
    }

    pub fn with_shared_host(host: Arc<CefEngineHost>) -> Self {
        Self {
            host: Mutex::new(Some(host)),
            host_pool: Mutex::new(None),
            profile_manager: Mutex::new(None),
            proxy_bridge_manager: Mutex::new(None),
            session_tabs: Mutex::new(HashMap::new()),
            session_hosts: Mutex::new(HashMap::new()),
            session_options: Mutex::new(HashMap::new()),
            session_profiles: Mutex::new(HashMap::new()),
            default_isolated: false,
        }
    }


    /// Attaches or replaces the per-profile CEF host pool, fingerprint profile manager, and
    /// proxy bridge manager on an existing factory.
    pub fn set_profile_runtime(
        &self,
        host_pool: Arc<CefEngineHostPool>,
        profile_manager: Arc<FingerprintProfileManager>,
        proxy_bridge_manager: Arc<ProxyBridgeManager>,
    ) {
        *self.host_pool.lock() = Some(host_pool);
        *self.profile_manager.lock() = Some(profile_manager);
        *self.proxy_bridge_manager.lock() = Some(proxy_bridge_manager);
    }

    /// Configures whether newly created agent sessions default to isolated `ContextKind::Private`
    /// tabs so parallel TaskSpaces never share cookies or storage.
    pub fn with_isolated_default(mut self, isolated: bool) -> Self {
        self.default_isolated = isolated;
        self
    }

    /// Registers explicit [`OpenTabOptions`] (isolation/context/space/profile) for `session_id`
    /// prior to [`SessionTransportFactory::create_transport`].
    pub fn configure_session_context(&self, session_id: &str, options: OpenTabOptions) {
        if let Some(ref pid) = options.profile_id {
            self.session_profiles
                .lock()
                .insert(session_id.to_owned(), pid.clone());
        }
        self.session_options
            .lock()
            .insert(session_id.to_owned(), options);
    }

    /// Binds a persistent fingerprint `profile_id` to `session_id`.
    pub fn configure_session_profile(&self, session_id: &str, profile_id: impl Into<String>) {
        let pid = profile_id.into().trim().to_owned();
        if pid.is_empty() {
            self.unbind_session_profile(session_id);
            return;
        }
        self.session_profiles
            .lock()
            .insert(session_id.to_owned(), pid.clone());
        let mut opts_guard = self.session_options.lock();
        let entry = opts_guard
            .entry(session_id.to_owned())
            .or_insert_with(|| OpenTabOptions::default().with_agent_driven(true));
        entry.profile_id = Some(pid);
    }

    /// Removes any profile binding for `session_id`.
    pub fn unbind_session_profile(&self, session_id: &str) -> Option<String> {
        if let Some(opts) = self.session_options.lock().get_mut(session_id) {
            opts.profile_id = None;
        }
        self.session_profiles.lock().remove(session_id)
    }

    /// Returns the active fingerprint `profile_id` bound to `session_id`, if any.
    pub fn active_session_profile(&self, session_id: &str) -> Option<String> {
        self.session_profiles.lock().get(session_id).cloned()
    }

    /// Registers TaskSpace isolation/profile options for `session_id`.
    pub fn configure_isolated_space(
        &self,
        session_id: &str,
        space_id: impl Into<String>,
        profile_id: Option<String>,
        isolated: bool,
    ) {
        let mut opts = OpenTabOptions::default()
            .with_agent_driven(true)
            .with_isolated(isolated)
            .with_space_id(space_id);
        if let Some(pid) = profile_id {
            opts = opts.with_profile_id(pid);
        }
        self.configure_session_context(session_id, opts);
    }

    fn resolve_open_options_for_session(&self, session_id: &str) -> OpenTabOptions {
        let bound_profile = self.session_profiles.lock().get(session_id).cloned();
        if let Some(mut opts) = self.session_options.lock().remove(session_id) {
            opts.agent_driven = true;
            if opts.profile_id.is_none() {
                opts.profile_id = bound_profile;
            }
            if opts.isolated && opts.context.is_default() {
                opts.context = ContextKind::Private;
            }
            return opts;
        }
        let lower = session_id.trim().to_ascii_lowercase();
        let inferred_isolated = self.default_isolated
            || lower.starts_with("isolated:")
            || lower.starts_with("private:")
            || lower.contains(":isolated:");
        let mut opts = OpenTabOptions::default()
            .with_agent_driven(true)
            .with_isolated(inferred_isolated);
        if let Some(pid) = bound_profile {
            opts = opts.with_profile_id(pid);
        }
        opts
    }

    fn resolve_or_create_host(&self, data_dir: &Path) -> Arc<CefEngineHost> {
        let mut guard = self.host.lock();
        if let Some(ref existing) = *guard {
            return Arc::clone(existing);
        }
        let created = CefEngineHost::new(data_dir);
        *guard = Some(Arc::clone(&created));
        created
    }

    pub fn shared_host(&self) -> Option<Arc<CefEngineHost>> {
        self.host.lock().clone()
    }

    pub fn is_available(data_dir: &Path) -> bool {
        locate_installed_engine(data_dir).is_some()
            || std::env::var_os(crate::engine::installer::ENV_ENGINE_SOCKET)
                .filter(|v| !v.is_empty())
                .is_some()
    }

    /// Checks availability using the shared `CefEngineHost` (including global shared engine root)
    /// or `CefEngineHostPool` when configured, falling back to `data_dir` inspection.
    pub fn is_available_for(&self, data_dir: &Path) -> bool {
        {
            let guard = self.host.lock();
            if let Some(ref existing) = *guard {
                if existing.is_installed() {
                    return true;
                }
            }
        }
        {
            let pool_guard = self.host_pool.lock();
            if let Some(ref pool) = *pool_guard {
                if crate::engine::installer::locate_installed_engine_in_root(pool.engine_root())
                    .is_some()
                {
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
        let mut open_opts = self.resolve_open_options_for_session(session_id);
        let pool_opt = self.host_pool.lock().clone();
        let manager_opt = self.profile_manager.lock().clone();
        let proxy_mgr_opt = self.proxy_bridge_manager.lock().clone();

        let (host, resolved_profile_id): (Arc<CefEngineHost>, Option<String>) =
            if let Some(profile_id) = open_opts.profile_id.clone() {
                let Some(pool) = pool_opt else {
                    return Err(BotBrowserError::Unavailable(format!(
                        "fingerprint profile `{profile_id}` requires an active CefEngineHostPool (refusing fail-open fallback to default browser host)"
                    )));
                };
                let Some(profile_mgr) = manager_opt else {
                    return Err(BotBrowserError::Unavailable(format!(
                        "fingerprint profile `{profile_id}` requires an active FingerprintProfileManager (refusing fail-open fallback to default browser host)"
                    )));
                };
                let record = profile_mgr.get_profile(&profile_id)?;
                let mut spec = record.spec;
                let remote_proxy = if spec.proxy.is_proxied() {
                    let Some(proxy_mgr) = proxy_mgr_opt else {
                        return Err(BotBrowserError::Unavailable(format!(
                            "proxied fingerprint profile `{profile_id}` requires an active ProxyBridgeManager"
                        )));
                    };
                    let creds = profile_mgr.resolve_proxy_credentials(&profile_id)?;
                    proxy_mgr
                        .ensure_bridge(&profile_id, &spec.proxy, creds.as_deref())
                        .await?
                } else {
                    None
                };

                let profile_host =
                    pool.get_or_create_host(&profile_id, &spec.locale_geo.locale)?;
                let mut state_rx = profile_host.subscribe_state();
                let host_for_connect = Arc::clone(&profile_host);
                tokio::task::spawn_blocking(move || host_for_connect.ensure_connected())
                    .await
                    .map_err(|e| {
                        BotBrowserError::SidecarStartFailed(format!("connect task join: {e}"))
                    })?
                    .map_err(|f| BotBrowserError::SidecarStartFailed(f.describe(false)))?;
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    let _ = state_rx.borrow_and_update();
                    if profile_host.status().is_ready() {
                        break;
                    }
                    if matches!(
                        profile_host.status(),
                        crate::engine::EngineStatus::Failed(_)
                            | crate::engine::EngineStatus::NotInstalled
                            | crate::engine::EngineStatus::Unsupported
                    ) {
                        break;
                    }
                    if !wait_watch_until(&mut state_rx, deadline).await {
                        break;
                    }
                }
                if !profile_host.status().is_ready() || !profile_host.is_connected() {
                    return Err(BotBrowserError::SidecarStartFailed(format!(
                        "isolated CEF host for fingerprint profile `{profile_id}` failed to become ready (status={:?})",
                        profile_host.status()
                    )));
                }
                let live_major = profile_host.capabilities().chromium_major;
                if (90..=300).contains(&live_major) {
                    profile_mgr.set_runtime_chromium_major(live_major);
                    spec.sync_chromium_major(live_major);
                }
                let _ = profile_mgr.touch_profile_used(&profile_id);

                open_opts.isolated = true;
                open_opts.context = ContextKind::FingerprintProfile {
                    profile_id: profile_id.clone(),
                    proxy: remote_proxy,
                    accept_language: Some(spec.locale_geo.accept_language.clone()),
                };
                open_opts.fingerprint = Some(spec);
                (profile_host, Some(profile_id))
            } else {
                let default_host = self.resolve_or_create_host(data_dir);
                let mut state_rx = default_host.subscribe_state();
                let host_for_connect = Arc::clone(&default_host);
                tokio::task::spawn_blocking(move || host_for_connect.ensure_connected())
                    .await
                    .map_err(|e| {
                        BotBrowserError::SidecarStartFailed(format!("connect task join: {e}"))
                    })?
                    .map_err(|f| BotBrowserError::SidecarStartFailed(f.describe(false)))?;
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    let _ = state_rx.borrow_and_update();
                    if default_host.status().is_ready() {
                        break;
                    }
                    if !wait_watch_until(&mut state_rx, deadline).await {
                        break;
                    }
                }
                (default_host, None)
            };

        let profile_viewport = open_opts
            .fingerprint
            .as_ref()
            .map(|fp| (fp.screen.default_viewport(), fp.screen.device_scale_factor as f32));
        let tab_id = host.open_tab_with_options("about:blank", open_opts);
        // Ensure agent-driven tabs stay awake and render live frames under `LifecycleMode::Explicit`
        // even if the side panel is closed or showing another tab.
        host.set_tab_unthrottled(tab_id, true);
        // Only apply a desktop-width fallback when no live desktop UI pane has reported its
        // viewport yet (e.g. headless background automation). When the split pane is open,
        // `open_tab` already sized the tab to `ui_viewport`, avoiding the "window -> adaptive"
        // flash and preventing `last_viewport` from being poisoned to `1280x800`.
        if host.ui_viewport().is_none() {
            if let Some(((pw, ph), dpr)) = profile_viewport {
                host.resize(tab_id, pw as f32, ph as f32, dpr.max(1.0));
            } else if let Some(tab) = host.tab(tab_id) {
                if tab.viewport_pt.0 < 440.0 || tab.viewport_pt.1 < 300.0 {
                    host.resize(tab_id, 1280.0, 800.0, tab.scale.max(1.0));
                }
            }
        }
        self.session_tabs
            .lock()
            .insert(session_id.to_owned(), tab_id);
        self.session_hosts.lock().insert(
            session_id.to_owned(),
            (Arc::clone(&host), tab_id, resolved_profile_id),
        );
        let transport = Arc::new(CefEngineCdpTransport::new(host, tab_id));
        transport.bump_unthrottled_lease(false);
        Ok(transport)
    }

    async fn close_transport(
        &self,
        session_id: &str,
        _transport: Arc<dyn CdpTransport>,
    ) -> Result<(), BotBrowserError> {
        self.session_options.lock().remove(session_id);
        let removed_tab = self.session_tabs.lock().remove(session_id);
        let removed_host = self.session_hosts.lock().remove(session_id);
        if let Some((h, tab_id, profile_id)) = removed_host {
            h.set_tab_unthrottled(tab_id, false);
            h.close_tab(tab_id);
            if let Some(pid) = profile_id {
                if let Some(pool) = self.host_pool.lock().clone() {
                    pool.schedule_idle_shutdown_if_empty(&pid);
                } else {
                    h.schedule_idle_shutdown_if_empty();
                }
            } else {
                h.schedule_idle_shutdown_if_empty();
            }
        } else if let Some(tab_id) = removed_tab {
            let host = self.host.lock().clone();
            if let Some(h) = host {
                h.set_tab_unthrottled(tab_id, false);
                h.close_tab(tab_id);
                h.schedule_idle_shutdown_if_empty();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod lease_concurrency_tests {
    use super::*;

    #[tokio::test]
    async fn hardening_unthrottled_lease_stays_active_under_boundary_bumps_and_releases_on_idle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = CefEngineHost::new(dir.path().to_path_buf());
        let tab_id = host.open_tab("about:blank", false, true);
        let transport = Arc::new(CefEngineCdpTransport::new(Arc::clone(&host), tab_id));

        // Repeatedly bump the lease right around a short 15ms expiry boundary across 20 cycles;
        // the tab must remain unthrottled throughout active bursts with at most 1 timer active.
        let ttl = Duration::from_millis(20);
        for _ in 0..12 {
            transport.bump_unthrottled_lease_with_ttl(true, ttl);
            assert!(
                host.is_tab_unthrottled(tab_id),
                "active tab must stay unthrottled immediately after bump"
            );
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
        assert!(
            host.is_tab_unthrottled(tab_id),
            "tab must remain unthrottled while bumps keep arriving inside lease window"
        );

        // Once idle past the lease TTL, the coalesced timer must release unthrottled state cleanly.
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            !host.is_tab_unthrottled(tab_id),
            "tab must return to throttled state after idle TTL expires"
        );
        assert!(
            !transport.lease_state.lock().timer_running,
            "lease timer_running flag must reset after idle expiry"
        );

        // A subsequent bump after expiry must re-enable unthrottled state and spawn a fresh timer.
        transport.bump_unthrottled_lease_with_ttl(true, ttl);
        assert!(host.is_tab_unthrottled(tab_id));
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!host.is_tab_unthrottled(tab_id));
    }

    #[tokio::test]
    async fn cef_engine_backend_input_and_scroll_propagate_errors_instead_of_faking_ok() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = CefEngineHost::new(dir.path().to_path_buf());
        let tab_id = host.open_tab("https://search.google.com/", false, true);
        let backend = CefEngineBackend::new(Arc::clone(&host), tab_id);

        // Disconnected engine must propagate errors instead of falling back to fire-and-forget
        // HostMsg::Key/Wheel and fabricating `Ok(ActionOutcome { ok: true })`.
        assert!(
            backend.press_key("Enter").await.is_err(),
            "press_key must not fabricate ok:true when disconnected"
        );
        assert!(
            backend.press_key_with_options("Enter", None, 0).await.is_err(),
            "press_key_with_options must propagate CDP errors"
        );
        assert!(
            backend.scroll(0.0, 240.0).await.is_err(),
            "scroll must route through CDP and propagate errors instead of raw inverted wheel"
        );
        assert!(
            backend
                .dispatch_key_event(KeyInputEvent {
                    kind: crate::backend::KeyEventKind::RawKeyDown,
                    key: "Enter".into(),
                    code: Some("Enter".into()),
                    text: Some("\r".into()),
                    unmodified_text: Some("\r".into()),
                    windows_virtual_key_code: Some(13),
                    native_virtual_key_code: Some(13),
                    modifiers: 0,
                })
                .await
                .is_err(),
            "dispatch_key_event must route through CDP and propagate errors"
        );
        assert!(
            backend
                .dispatch_pointer_event(PointerInputEvent {
                    kind: crate::backend::PointerEventKind::Wheel,
                    x: 200.0,
                    y: 200.0,
                    button: crate::backend::PointerButton::None,
                    click_count: 0,
                    delta_x: 0.0,
                    delta_y: 120.0,
                    modifiers: 0,
                })
                .await
                .is_err(),
            "dispatch_pointer_event must route through CDP and propagate errors"
        );
    }

    #[tokio::test]
    async fn cef_engine_backend_snapshot_dom_with_options_short_circuits_on_agent_dialog() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = CefEngineHost::new(dir.path().to_path_buf());
        let tab_id = host.open_tab("https://search.google.com/", false, true);
        let backend = CefEngineBackend::new(Arc::clone(&host), tab_id);

        host.handle_engine_msg(crate::engine::protocol::EngineMsg::CdpEvent {
            tab_id,
            method: "Page.javascriptDialogOpening".into(),
            params: json!({
                "id": 7,
                "type": "confirm",
                "url": "https://search.google.com/",
                "message": "Continue inspection?",
                "defaultPrompt": ""
            }),
            session_id: None,
        });

        let snap = backend
            .snapshot_dom_with_options(&crate::snapshot_v2::SnapshotCaptureOptions::viewport())
            .await
            .expect("agent dialog must short-circuit snapshot_dom_with_options before CDP");
        assert_eq!(
            snap.active_dialog.as_deref(),
            Some("[confirm] Continue inspection?")
        );
    }

    #[test]
    fn cef_engine_cdp_transport_forwards_observer_events_and_inflight_network() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = CefEngineHost::new(dir.path().to_path_buf());
        let tab_id = host.open_tab("https://search.google.com/", false, true);
        let transport = CefEngineCdpTransport::new(Arc::clone(&host), tab_id);

        host.handle_engine_msg(crate::engine::protocol::EngineMsg::CdpEvent {
            tab_id,
            method: "Network.requestWillBeSent".into(),
            params: json!({ "requestId": "r1", "type": "Fetch" }),
            session_id: None,
        });
        assert_eq!(transport.inflight_network_count(), 1);
        assert!(transport.last_network_activity_ms() > 0);

        host.handle_engine_msg(crate::engine::protocol::EngineMsg::CdpEvent {
            tab_id,
            method: "Log.entryAdded".into(),
            params: json!({ "entry": { "level": "error", "text": "Boom!" } }),
            session_id: None,
        });
        let events = transport.host_observer_events_since(0, 8);
        assert!(events.iter().any(|e| e.kind == "console_error" && e.text.contains("Boom!")));

        host.handle_engine_msg(crate::engine::protocol::EngineMsg::CdpEvent {
            tab_id,
            method: "Network.loadingFinished".into(),
            params: json!({ "requestId": "r1" }),
            session_id: None,
        });
        assert_eq!(transport.inflight_network_count(), 0);
    }

    #[test]
    fn same_document_hash_nav_detects_fragment_only_transitions() {
        assert!(same_document_hash_nav(
            "https://example.com/docs",
            "https://example.com/docs#section-2"
        ));
        assert!(same_document_hash_nav(
            "https://example.com/docs#section-1",
            "https://example.com/docs#section-2"
        ));
        assert!(!same_document_hash_nav(
            "https://example.com/docs",
            "https://example.com/other#section-2"
        ));
        assert!(!same_document_hash_nav(
            "https://example.com/docs",
            "https://example.com/docs"
        ));
        assert!(!same_document_hash_nav("about:blank", "about:blank#x"));
    }

    #[test]
    fn navigation_document_commit_rejects_optimistic_url_when_prev_doc_is_zero() {
        // Brand-new tab (`prev_doc == 0`, `prev_url == "about:blank"`) with host-side optimistic
        // `tab.url` updated before CEF commits must NOT count as committed.
        assert!(!is_navigation_document_committed(
            0,
            "about:blank",
            "https://gemini.google.com/app",
            0,
            "https://gemini.google.com/app",
        ));
        // Blank URL never counts as committed even if document incremented.
        assert!(!is_navigation_document_committed(
            0,
            "about:blank",
            "https://gemini.google.com/app",
            1,
            "about:blank",
        ));
        // Authoritative engine document commit (`tab_doc > prev_doc`) with non-blank URL succeeds.
        assert!(is_navigation_document_committed(
            0,
            "about:blank",
            "https://gemini.google.com/app",
            1,
            "https://gemini.google.com/app",
        ));
        // Same-document hash fragment navigation succeeds without incrementing document.
        assert!(is_navigation_document_committed(
            2,
            "https://example.com/docs",
            "https://example.com/docs#section-2",
            2,
            "https://example.com/docs#section-2",
        ));
    }

    #[test]
    fn session_factory_resolves_per_task_space_isolated_context_options() {
        let factory = CefEngineSessionFactory::new();
        factory.configure_isolated_space("sess-space-1", "space-1", Some("prof-a".into()), true);
        let opts = factory.resolve_open_options_for_session("sess-space-1");
        assert!(opts.agent_driven);
        assert!(opts.isolated);
        assert_eq!(opts.context, ContextKind::Private);
        assert_eq!(opts.space_id.as_deref(), Some("space-1"));
        assert_eq!(opts.profile_id.as_deref(), Some("prof-a"));

        let inferred = factory.resolve_open_options_for_session("isolated:run-9");
        assert!(inferred.isolated);
        assert_eq!(inferred.context, ContextKind::Private);

        let shared = factory.resolve_open_options_for_session("normal-session");
        assert!(!shared.isolated);
        assert_eq!(shared.context, ContextKind::Default);

        let default_iso = CefEngineSessionFactory::new().with_isolated_default(true);
        let opts2 = default_iso.resolve_open_options_for_session("any-session");
        assert!(opts2.isolated);
        assert_eq!(opts2.context, ContextKind::Private);
    }

    #[tokio::test]
    async fn cef_engine_cdp_transport_isolated_world_fails_closed_without_main_world_fallback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = CefEngineHost::new(dir.path().to_path_buf());
        let tab_id = host.open_tab("https://example.com/", false, true);
        let transport = CefEngineCdpTransport::new(Arc::clone(&host), tab_id);

        // When disconnected, host_eval_in_isolated_world must fail closed honestly.
        let err = transport
            .host_eval_in_isolated_world("fabushi_isolated_observer", "1+1")
            .await
            .expect_err("isolated world eval must fail closed when disconnected");
        assert!(err.to_string().contains("Page.getFrameTree"));

        // host_configure_desktop_locale updates host locale cleanly even when offline.
        transport
            .host_configure_desktop_locale(1280, 800, "zh-CN")
            .await
            .expect("host_configure_desktop_locale");
        assert_eq!(
            accept_language_for_locale_cef("zh-CN"),
            "zh-CN,zh;q=0.9,en;q=0.8"
        );
        assert_eq!(
            accept_language_for_locale_cef("en-US"),
            "en-US,en;q=0.9,en;q=0.8"
        );

        // OOPIF sessions & popups & file choosers bridge cleanly through transport accessors.
        host.handle_engine_msg(crate::engine::protocol::EngineMsg::CdpEvent {
            tab_id,
            method: "Target.attachedToTarget".into(),
            params: json!({
                "sessionId": "oopif-s1",
                "targetInfo": { "targetId": "oopif-f1", "type": "iframe", "url": "https://sub.example.com" }
            }),
            session_id: None,
        });
        assert_eq!(
            transport.list_oopif_sessions(),
            vec![("oopif-f1".to_owned(), "oopif-s1".to_owned())]
        );
        host.handle_engine_msg(crate::engine::protocol::EngineMsg::PopupOpen {
            tab_id,
            url: "https://accounts.example.com/oauth".into(),
            background: false,
            adopted_tab_id: Some(99),
        });
        let popups = transport.take_recent_popups();
        assert_eq!(popups.len(), 1);
        assert_eq!(popups[0].url, "https://accounts.example.com/oauth");
    }

    #[test]
    fn cef_timeout_error_classifies_as_sidecar_timeout() {
        assert_eq!(
            parse_cef_timeout_ms("CDP call 'Input.dispatchMouseEvent' timed out after 30000ms"),
            Some(30_000)
        );
        assert_eq!(parse_cef_timeout_ms("some unrelated error"), None);
        let mapped = map_cef_cdp_error(
            "Input.dispatchMouseEvent",
            "CDP call 'Input.dispatchMouseEvent' timed out after 15000ms".to_string(),
            None,
        );
        assert!(matches!(
            mapped,
            BotBrowserError::SidecarTimeout { ref method, timeout_ms: 15_000 }
                if method == "Input.dispatchMouseEvent"
        ));
        let other = map_cef_cdp_error("DOM.querySelector", "node not found".to_string(), None);
        assert!(matches!(other, BotBrowserError::Cdp(_)));
    }

    #[test]
    fn cef_popup_blocked_records_observer_and_popup_event() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = CefEngineHost::new(dir.path().to_path_buf());
        let tab_id = host.open_tab("https://gemini.google.com/app", false, true);
        let transport = CefEngineCdpTransport::new(Arc::clone(&host), tab_id);

        host.handle_engine_msg(crate::engine::protocol::EngineMsg::PopupBlocked {
            tab_id,
            url: "https://contribution.usercontent.google.com/dl/out.zip?token=super_secret_123"
                .into(),
        });

        let events = transport.host_observer_events_since(0, 8);
        assert!(
            events.iter().any(|e| {
                e.kind == "popup_blocked"
                    && e.text.contains("contribution.usercontent.google.com")
                    && !e.text.contains("super_secret_123")
            }),
            "PopupBlocked must be recorded in observer events with sensitive query params redacted: {events:?}"
        );
        let popups = transport.take_recent_popups();
        assert_eq!(popups.len(), 1);
        assert_eq!(popups[0].title, "[popup_blocked]");
        assert!(popups[0].url.contains("contribution.usercontent.google.com"));
    }

    #[tokio::test]
    async fn cef_wait_for_download_catches_sandboxed_unsandboxed_and_preserves_auto_open() {
        use crate::engine::protocol::DownloadFile;

        let dir = tempfile::tempdir().expect("tempdir");
        let user_dl_dir = dir.path().join("user-downloads");
        std::fs::create_dir_all(&user_dl_dir).unwrap();
        let host = CefEngineHost::new(dir.path().join("data"));
        host.set_downloads_dir(user_dl_dir.clone());

        // Part A: Sandboxed tab where CEF already isolated download BEFORE wait_for_download() starts.
        let sb_tab = host.open_tab("https://gemini.google.com/app", false, true);
        let sandbox = Arc::new(SessionSandbox::new(dir.path(), "cef-dl-sb").unwrap());
        let backend_sb = CefEngineBackend::new(Arc::clone(&host), sb_tab)
            .with_sandbox(Arc::clone(&sandbox));
        let staged_mp4 = dir.path().join("staged.mp4");
        std::fs::write(&staged_mp4, b"mp4-video-bytes").unwrap();
        host.handle_engine_msg(crate::engine::protocol::EngineMsg::Download {
            tab_id: sb_tab,
            file: DownloadFile {
                id: "dl_sb_1".into(),
                name: "veo-clip.mp4".into(),
                mime: "video/mp4".into(),
                bytes: 15,
                total_bytes: Some(15),
                state: DownloadState::Completed,
                path: staged_mp4.to_string_lossy().into_owned(),
                error: None,
                source_url: Some("https://contribution.usercontent.google.com/veo.mp4".into()),
                user_save: false,
                auto_open: false,
            },
        });
        let rec = backend_sb
            .wait_for_download(1_000)
            .await
            .expect("sandboxed CEF wait_for_download must catch already-isolated download");
        assert_eq!(rec.file_name, "veo-clip.mp4");
        assert_eq!(rec.size_bytes, 15);
        assert_eq!(rec.sha256, hex::encode(Sha256::digest(b"mp4-video-bytes")));

        // Part B: Human `auto_open: true` video download on a sandboxed tab MUST NOT be hijacked into sandbox!
        let user_video = user_dl_dir.join("human-play.mp4");
        std::fs::write(&user_video, b"human-video").unwrap();
        host.handle_engine_msg(crate::engine::protocol::EngineMsg::Download {
            tab_id: sb_tab,
            file: DownloadFile {
                id: "dl_human_auto_open".into(),
                name: "human-play.mp4".into(),
                mime: "video/mp4".into(),
                bytes: 11,
                total_bytes: Some(11),
                state: DownloadState::Completed,
                path: user_video.to_string_lossy().into_owned(),
                error: None,
                source_url: Some("https://gemini.google.com/v.mp4".into()),
                user_save: true,
                auto_open: true,
            },
        });
        assert!(
            !sandbox
                .downloads()
                .iter()
                .any(|d| d.file_name == "human-play.mp4"),
            "human auto_open video download must never be hijacked into agent sandbox"
        );

        // Part C: Unsandboxed normal Desktop Bot tab monitors tab downloads cleanly!
        let plain_tab = host.open_tab("https://gemini.google.com/app", false, false);
        let backend_plain = CefEngineBackend::new(Arc::clone(&host), plain_tab);
        let zip_file = user_dl_dir.join("duying_source_project.zip");
        std::fs::write(&zip_file, b"PK\x03\x04zip-payload").unwrap();
        host.handle_engine_msg(crate::engine::protocol::EngineMsg::Download {
            tab_id: plain_tab,
            file: DownloadFile {
                id: "dl_plain_zip".into(),
                name: "duying_source_project.zip".into(),
                mime: "application/zip".into(),
                bytes: 15,
                total_bytes: Some(15),
                state: DownloadState::Completed,
                path: zip_file.to_string_lossy().into_owned(),
                error: None,
                source_url: Some("https://contribution.usercontent.google.com/proj.zip".into()),
                user_save: true,
                auto_open: false,
            },
        });
        let plain_rec = backend_plain
            .wait_for_download(1_000)
            .await
            .expect("unsandboxed CEF wait_for_download must succeed via host downloads");
        assert_eq!(plain_rec.file_name, "duying_source_project.zip");
        assert_eq!(
            plain_rec.sha256,
            hex::encode(Sha256::digest(b"PK\x03\x04zip-payload"))
        );

        // Dangerous executable on unsandboxed tab must still be rejected fail-closed!
        let bad_file = user_dl_dir.join("malware.dmg");
        std::fs::write(&bad_file, b"dmg-bytes").unwrap();
        host.handle_engine_msg(crate::engine::protocol::EngineMsg::Download {
            tab_id: plain_tab,
            file: DownloadFile {
                id: "dl_plain_dmg".into(),
                name: "malware.dmg".into(),
                mime: "application/x-apple-diskimage".into(),
                bytes: 9,
                total_bytes: Some(9),
                state: DownloadState::Completed,
                path: bad_file.to_string_lossy().into_owned(),
                error: None,
                source_url: Some("https://example.com/malware.dmg".into()),
                user_save: true,
                auto_open: false,
            },
        });
        let dmg_err = backend_plain
            .wait_for_download(1_000)
            .await
            .expect_err("dangerous download must fail closed on unsandboxed wait_for_download");
        assert!(matches!(dmg_err, BotBrowserError::PermissionDenied(_)));
    }

    #[tokio::test]
    async fn cef_navigate_returns_cleanly_on_attachment_download_without_wiping_uploads() {
        use crate::engine::protocol::DownloadFile;

        let dir = tempfile::tempdir().expect("tempdir");
        let host = CefEngineHost::new(dir.path().join("data"));
        let tab_id = host.open_tab("https://gemini.google.com/app", false, true);
        let sandbox = Arc::new(SessionSandbox::new(dir.path(), "cef-nav-dl").unwrap());
        sandbox.on_origin_changed("https://gemini.google.com").unwrap();
        sandbox.stage_upload_bytes("keep.txt", b"keep-me").unwrap();

        let backend = CefEngineBackend::new(Arc::clone(&host), tab_id)
            .with_offline_dns_resolution(true)
            .with_sandbox(Arc::clone(&sandbox));

        let host_bg = Arc::clone(&host);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            host_bg.handle_engine_msg(crate::engine::protocol::EngineMsg::Download {
                tab_id,
                file: DownloadFile {
                    id: "dl_attach_1".into(),
                    name: "export.zip".into(),
                    mime: "application/zip".into(),
                    bytes: 128,
                    total_bytes: Some(1024),
                    state: DownloadState::Pending,
                    path: String::new(),
                    error: None,
                    source_url: Some("https://gemini.google.com/download/export.zip".into()),
                    user_save: false,
                    auto_open: false,
                },
            });
        });

        let nav = backend
            .navigate("https://gemini.google.com/download/export.zip")
            .await
            .expect("attachment download navigation must return Ok cleanly instead of timing out");
        assert_eq!(nav.url, "https://gemini.google.com/app");
        assert_eq!(
            sandbox.list_uploads().unwrap().len(),
            1,
            "attachment download navigation must not wipe staged uploads"
        );
    }

    #[tokio::test]
    async fn cef_unsupported_video_propagates_dirty_editable_and_snapshot_info() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = CefEngineHost::new(dir.path().to_path_buf());
        let tab_id = host.open_tab("https://gemini.google.com/app", false, true);
        let backend = CefEngineBackend::new(Arc::clone(&host), tab_id);

        host.handle_engine_msg(crate::engine::protocol::EngineMsg::UnsupportedVideo {
            tab_id,
            src: "https://contribution.usercontent.google.com/clip.mp4".into(),
            filename: "clip.mp4".into(),
            mime: "video/mp4".into(),
            page_url: "https://gemini.google.com/app".into(),
            has_dirty_editable: true,
        });
        host.handle_engine_msg(crate::engine::protocol::EngineMsg::CdpEvent {
            tab_id,
            method: "Page.javascriptDialogOpening".into(),
            params: json!({
                "id": 9,
                "type": "alert",
                "url": "https://gemini.google.com/app",
                "message": "Video info",
                "defaultPrompt": ""
            }),
            session_id: None,
        });

        let tab_uv = host.tab(tab_id).and_then(|t| t.unsupported_video).unwrap();
        assert!(tab_uv.has_dirty_editable);

        let snap = backend.snapshot_dom().await.unwrap();
        let snap_uv = snap
            .unsupported_video
            .expect("snapshot must expose unsupported_video from CefEngineHost");
        assert_eq!(
            snap_uv.src,
            "https://contribution.usercontent.google.com/clip.mp4"
        );
        assert_eq!(snap_uv.codec_hint, "video/mp4");
    }
}
