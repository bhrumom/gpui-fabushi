use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use futures::{SinkExt, StreamExt};
use image::{GenericImageView, ImageFormat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, RwLock};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use zeroize::Zeroizing;

use crate::sandbox::SessionSandbox;
use crate::types::{
    BotBrowserError, BrowserBackendKind, BrowserCookie, BrowserMediaElementInfo, BrowserSnapshot,
    BrowserTransientEvent, CdpDownloadEvent, ClickOptions, DecryptedSecret, DomNodeSnapshot,
    ElementRect, FileChooserEvent, JsDialogState, NormalizedClickPoint, NormalizedOrigin,
    PageProtectionSignals, PointerButton, PopupEvent, ViewportMetrics,
};

const DEFAULT_CDP_COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CDP_DISCOVERY_BYTES: usize = 1024 * 1024;
const MAX_CDP_WS_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_CDP_WS_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONSECUTIVE_MALFORMED_CDP_FRAMES: usize = 8;
const MAX_SCREENSHOT_BASE64_BYTES: usize = 48 * 1024 * 1024;
pub(crate) const MAX_DECODED_IMAGE_DIM: u32 = 16_384;
pub(crate) const MAX_DECODED_IMAGE_PIXELS: u64 = 64_000_000;

/// Secret-free focused input/editor reset piercing open Shadow DOM and same-origin iframes.
/// Uses the owning window's native prototype value setters (or Selection/Range deletion for
/// `contenteditable`) so React/Vue/Angular/Google Wiz/ElementUI controlled inputs clear cleanly
/// before `Input.insertText` runs, without emitting a premature `change` event that collapses
/// comboboxes before typing.
pub(crate) const CLEAR_FOCUSED_INPUT_JS: &str = r#"(() => {
  function deepActiveElement(rootDoc) {
    let el = rootDoc && rootDoc.activeElement;
    let guard = 0;
    while (el && guard < 16) {
      guard++;
      if (el.shadowRoot && el.shadowRoot.activeElement) {
        el = el.shadowRoot.activeElement;
        continue;
      }
      if (String(el.tagName || "").toLowerCase() === "iframe") {
        try {
          const inner = el.contentDocument && el.contentDocument.activeElement;
          if (inner && inner !== el) {
            el = inner;
            continue;
          }
        } catch (_) {}
      }
      break;
    }
    return el;
  }

  let el = deepActiveElement(document);
  const activeTag = el ? String(el.tagName || "").toLowerCase() : "";
  if ((!el || activeTag === "body" || activeTag === "html") && window.__fabushiLastResolved && window.__fabushiLastResolved.isConnected) {
    el = window.__fabushiLastResolved;
    try { if (typeof el.focus === "function") el.focus(); } catch (_) {}
  }
  if (!el || !el.isConnected) return true;
  if (el.disabled || el.readOnly || (el.getAttribute && (el.getAttribute("aria-disabled") === "true" || el.getAttribute("aria-readonly") === "true"))) {
    return true;
  }

  const tag = String(el.tagName || "").toLowerCase();
  const doc = el.ownerDocument || document;
  const win = doc.defaultView || window;

  if ((tag === "input" || tag === "textarea") && typeof el.value === "string") {
    if (el.value.length > 0) {
      let proto = null;
      if (tag === "input" && win.HTMLInputElement) proto = win.HTMLInputElement.prototype;
      else if (tag === "textarea" && win.HTMLTextAreaElement) proto = win.HTMLTextAreaElement.prototype;
      const desc = proto ? Object.getOwnPropertyDescriptor(proto, "value") : null;
      if (desc && typeof desc.set === "function") {
        try { desc.set.call(el, ""); } catch (_) { el.value = ""; }
      } else {
        el.value = "";
      }
      try {
        if (typeof win.InputEvent === "function") {
          el.dispatchEvent(new win.InputEvent("input", { bubbles: true, composed: true, inputType: "deleteContentBackward", data: null }));
        } else {
          el.dispatchEvent(new win.Event("input", { bubbles: true, composed: true }));
        }
      } catch (_) {
        try { el.dispatchEvent(new Event("input", { bubbles: true, composed: true })); } catch (__) {}
      }
    }
    try { if (typeof el.setSelectionRange === "function") el.setSelectionRange(0, 0); } catch (_) {}
    return true;
  }

  if (el.isContentEditable) {
    const hasVisibleText = (s) => String(s || "").replace(/[\u200B\uFEFF\u00A0\s]/g, "").length > 0;
    const existing = String(el.textContent || "");
    if (hasVisibleText(existing)) {
      try {
        const sel = win.getSelection && win.getSelection();
        if (sel && doc.createRange) {
          const range = doc.createRange();
          range.selectNodeContents(el);
          sel.removeAllRanges();
          sel.addRange(range);
          if (typeof doc.execCommand === "function") {
            doc.execCommand("delete", false);
          } else {
            range.deleteContents();
          }
        } else {
          el.textContent = "";
        }
      } catch (_) {
        try { el.textContent = ""; } catch (__) {}
      }
      if (hasVisibleText(el.textContent)) {
        try { el.textContent = ""; } catch (_) {}
      }
      try {
        if (typeof win.InputEvent === "function") {
          el.dispatchEvent(new win.InputEvent("input", { bubbles: true, composed: true, inputType: "deleteContentBackward", data: null }));
        } else {
          el.dispatchEvent(new win.Event("input", { bubbles: true, composed: true }));
        }
      } catch (_) {}
    }
  }
  return true;
})()"#;

fn accept_language_for_locale(locale: &str) -> &'static str {
    if locale.to_ascii_lowercase().starts_with("zh") {
        "zh-CN,zh;q=0.9,en;q=0.8"
    } else {
        "en-US,en;q=0.9,zh-CN;q=0.8"
    }
}

fn cdp_ws_config() -> WebSocketConfig {
    let mut cfg = WebSocketConfig::default();
    cfg.max_message_size = Some(MAX_CDP_WS_MESSAGE_BYTES);
    cfg.max_frame_size = Some(MAX_CDP_WS_FRAME_BYTES);
    cfg
}

pub(crate) fn validate_png_dimensions(png_bytes: &[u8], op_name: &str) -> Result<(u32, u32), BotBrowserError> {
    let (w, h) = image::ImageReader::with_format(Cursor::new(png_bytes), ImageFormat::Png)
        .into_dimensions()
        .map_err(|e| BotBrowserError::Cdp(format!("{op_name}: invalid PNG header: {e}")))?;
    let pixels = u64::from(w).saturating_mul(u64::from(h));
    if w == 0 || h == 0 || w > MAX_DECODED_IMAGE_DIM || h > MAX_DECODED_IMAGE_DIM || pixels > MAX_DECODED_IMAGE_PIXELS {
        return Err(BotBrowserError::Cdp(format!(
            "{op_name}: PNG dimensions {w}x{h} ({pixels} px) exceed safe limits (1..={MAX_DECODED_IMAGE_DIM} per axis, <= {MAX_DECODED_IMAGE_PIXELS} px)"
        )));
    }
    Ok((w, h))
}

fn validate_finite_coords(x: f64, y: f64, op_name: &str) -> Result<(), BotBrowserError> {
    if !x.is_finite() || !y.is_finite() {
        return Err(BotBrowserError::Cdp(format!(
            "{op_name} requires finite pixel coordinates, got x={x}, y={y}"
        )));
    }
    Ok(())
}

fn validate_non_empty_selector<'a>(selector: &'a str, op_name: &str) -> Result<&'a str, BotBrowserError> {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return Err(BotBrowserError::LocatorNotFound(format!(
            "{op_name} requires a non-empty CSS selector (e.g. '#submit' or 'input[type=\"file\"]')"
        )));
    }
    Ok(trimmed)
}

const SENSITIVE_FIELD_MARKERS: &[&str] = &[
    "password",
    "passwd",
    "passcode",
    "pwd",
    "one-time-code",
    "totp",
    "secret",
    "api_key",
    "apikey",
    "auth_token",
    "access_token",
    "ct0",
];

/// Strictly enforces `browser_policy::check_cdp(method, params, true)` (the canonical 28-method
/// DevTools allow-list) across all raw/guarded CDP entrypoints (`WsCdpTransport::send_command`,
/// `CefEngineCdpTransport::send_command`, `CdpBridge::send_cdp_raw`, `CdpBridge::send_guarded_command`).
///
/// Unconditionally blocks:
/// - `DOM.setFileInputFiles` (only reachable through the sandbox-bound upload channel)
/// - Browser extension origins in any URL/origin parameter
/// - Any method outside `browser_policy::check_cdp`'s 28-method allow-list (including
///   `Network.getCookies`, `Storage.getCookies`, `Network.setCookies`, `Network.setExtraHTTPHeaders`,
///   `Page.navigate`, `Page.reload`, `Browser.close`, `Browser.setDownloadBehavior`, `Debugger.*`, etc.)
/// - `pierce: true`, `userGesture: true`, explicit execution contexts, middle-click paste, and
///   clipboard/context-menu keyboard shortcuts.
pub fn validate_cdp_command(method: &str, params: &Value) -> Result<(), BotBrowserError> {
    let trimmed_method = method.trim();
    if trimmed_method.is_empty() {
        return Err(BotBrowserError::PermissionDenied(
            "DevTools method cannot be empty; expected 'Domain.method' (e.g. 'Page.getFrameTree')."
                .to_string(),
        ));
    }
    if trimmed_method == "DOM.setFileInputFiles" {
        return Err(BotBrowserError::PermissionDenied(
            "DevTools method 'DOM.setFileInputFiles' is restricted to the sandboxed upload channel."
                .to_string(),
        ));
    }

    if let Some(obj) = params.as_object() {
        for key in ["url", "origin", "frameUrl"] {
            if let Some(raw_url) = obj.get(key).and_then(Value::as_str) {
                if browser_policy::extension_origin(raw_url) {
                    return Err(BotBrowserError::PermissionDenied(
                        browser_policy::extension_page_refusal(raw_url),
                    ));
                }
            }
        }
    }

    browser_policy::check_cdp(trimmed_method, params, true)
        .map_err(BotBrowserError::PermissionDenied)
}

/// Builds the host-only CDP override sequence and early-document V8 stealth bootstrap script
/// for `spec` via Layer 0 `browser-policy` so Chrome CDP fallback sessions match CEF tabs.
pub fn build_cdp_fingerprint_bundle(
    spec: &browser_policy::FingerprintProfileSpec,
) -> (Vec<browser_policy::CdpOverrideCommand>, String) {
    (
        browser_policy::build_fingerprint_cdp_commands(spec),
        browser_policy::build_fingerprint_stealth_js(spec),
    )
}

pub(crate) fn verify_sandboxed_upload_paths(
    sandbox: &SessionSandbox,
    verified_paths: &[PathBuf],
) -> Result<Vec<PathBuf>, BotBrowserError> {
    if verified_paths.is_empty() {
        return Err(BotBrowserError::Sandbox(
            "upload file list cannot be empty".to_string(),
        ));
    }
    browser_policy::validate_upload_batch_count(verified_paths.len())?;

    let mut canonical_paths = Vec::with_capacity(verified_paths.len());
    let mut total_bytes = 0u64;
    for path in verified_paths {
        let canonical = sandbox.verify_upload_path_contained(path)?;
        let meta = std::fs::symlink_metadata(&canonical)?;
        total_bytes = total_bytes.saturating_add(meta.len());
        browser_policy::validate_browser_disk_upload_total_size(total_bytes)?;
        canonical_paths.push(canonical);
    }
    Ok(canonical_paths)
}

#[async_trait]
pub trait CdpTransport: Send + Sync {
    async fn send_command(&self, method: &str, params: Value) -> Result<Value, BotBrowserError>;
    async fn current_endpoint(&self) -> Result<String, BotBrowserError>;

    /// Returns `true` for real browser transports (`WsCdpTransport`, `CefEngineCdpTransport`)
    /// where browser-process authority (`Page.getFrameTree` / `CefTabState`) must be enforced
    /// strictly Fail-Closed without falling back to webpage Main-World JS.
    fn is_real_browser_transport(&self) -> bool {
        false
    }

    /// Infers the concrete [`BrowserBackendKind`] for this transport (`CefEngine`, `ChromeCdp`,
    /// or `MockCdp`).
    fn backend_kind_hint(&self) -> BrowserBackendKind {
        if self.cef_surface_target().is_some() {
            BrowserBackendKind::CefEngine
        } else if self.is_real_browser_transport() {
            BrowserBackendKind::ChromeCdp
        } else {
            BrowserBackendKind::MockCdp
        }
    }

    /// Host-controlled navigation channel (never exposed through `send_cdp_raw`).
    async fn host_navigate(&self, url: &str) -> Result<Value, BotBrowserError> {
        self.send_command("Page.navigate", json!({ "url": url })).await
    }

    /// Host-controlled reload channel (never exposed through `send_cdp_raw`).
    async fn host_reload(&self, ignore_cache: bool) -> Result<Value, BotBrowserError> {
        self.send_command("Page.reload", json!({ "ignoreCache": ignore_cache }))
            .await
    }

    /// Host-controlled navigation history query (never exposed through `send_cdp_raw`).
    async fn host_get_navigation_history(&self) -> Result<Value, BotBrowserError> {
        self.send_command("Page.getNavigationHistory", json!({})).await
    }

    /// Host-controlled history entry navigation (never exposed through `send_cdp_raw`).
    async fn host_navigate_to_history_entry(&self, entry_id: i64) -> Result<Value, BotBrowserError> {
        self.send_command("Page.navigateToHistoryEntry", json!({ "entryId": entry_id }))
            .await
    }

    /// Host-controlled viewport resize channel (never exposed through `send_cdp_raw`).
    async fn host_set_viewport(
        &self,
        width: u32,
        height: u32,
        device_scale_factor: f64,
    ) -> Result<(), BotBrowserError> {
        self.send_command(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": width,
                "height": height,
                "deviceScaleFactor": device_scale_factor,
                "mobile": false
            }),
        )
        .await
        .map(|_| ())
    }

    /// Host-controlled desktop viewport, locale, Accept-Language, and observer boot setup
    /// (never exposes UA/webdriver spoofing or arbitrary new-document scripts).
    async fn host_configure_desktop_locale(
        &self,
        width: u32,
        height: u32,
        locale: &str,
    ) -> Result<(), BotBrowserError> {
        let _ = self.send_command("Page.enable", json!({})).await;
        let _ = self
            .send_command(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": width.max(320),
                    "height": height.max(240),
                    "deviceScaleFactor": 1,
                    "mobile": false
                }),
            )
            .await;

        let accept_lang = accept_language_for_locale(locale);
        let _ = self
            .send_command("Emulation.setLocaleOverride", json!({ "locale": locale }))
            .await;
        let _ = self
            .send_command(
                "Network.setExtraHTTPHeaders",
                json!({ "headers": { "Accept-Language": accept_lang } }),
            )
            .await;
        let _ = self
            .send_command(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({
                    "source": crate::observer::FABUSHI_OBSERVER_BOOT_JS,
                    "worldName": crate::observer::FABUSHI_OBSERVER_ISOLATED_WORLD_NAME
                }),
            )
            .await;
        Ok(())
    }

    /// Host-controlled fingerprint profile application (internal CDP overrides + early-document
    /// V8 stealth bootstrap from `browser_policy::build_fingerprint_cdp_commands` /
    /// `build_fingerprint_stealth_js`). Never exposed through `send_cdp_raw`.
    async fn host_apply_fingerprint_profile(
        &self,
        spec: &browser_policy::FingerprintProfileSpec,
    ) -> Result<(), BotBrowserError> {
        let (commands, stealth_js) = build_cdp_fingerprint_bundle(spec);
        let _ = self.send_command("Page.enable", json!({})).await;
        for cmd in commands {
            let _ = self.send_command(cmd.method, cmd.params).await;
        }
        let _ = self
            .send_command(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": stealth_js }),
            )
            .await;
        Ok(())
    }

    /// Host-controlled evaluation inside a dedicated V8 Isolated World (`worldName`) so webpage
    /// main-world scripts cannot tamper with or spoof observer APIs or JS built-ins.
    async fn host_eval_in_isolated_world(
        &self,
        _world_name: &str,
        expression: &str,
    ) -> Result<Value, BotBrowserError> {
        self.send_command(
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true }),
        )
        .await
    }

    /// Returns host-collected CDP `Network.*` / `Log.*` / `Runtime.exceptionThrown` transient
    /// events with `seq > since_seq` (immune to webpage main-world spoofing).
    fn host_observer_events_since(
        &self,
        _since_seq: u64,
        _limit: usize,
    ) -> Vec<BrowserTransientEvent> {
        Vec::new()
    }

    /// Host-controlled cookie export channel (never exposed through `send_cdp_raw`).
    async fn host_get_cookies(&self) -> Result<Vec<Value>, BotBrowserError> {
        let res = match self.send_command("Network.getCookies", json!({})).await {
            Ok(v) => v,
            Err(BotBrowserError::Cdp(_)) => {
                self.send_command("Storage.getCookies", json!({})).await?
            }
            Err(e) => return Err(e),
        };
        Ok(res
            .get("cookies")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default())
    }

    /// Host-controlled cookie import channel (never exposed through `send_cdp_raw`).
    async fn host_set_cookies(&self, cookies: &[Value]) -> Result<usize, BotBrowserError> {
        if cookies.is_empty() {
            return Ok(0);
        }
        match self
            .send_command("Network.setCookies", json!({ "cookies": cookies }))
            .await
        {
            Ok(_) => Ok(cookies.len()),
            Err(BotBrowserError::Cdp(_)) => {
                if self
                    .send_command("Storage.setCookies", json!({ "cookies": cookies }))
                    .await
                    .is_ok()
                {
                    return Ok(cookies.len());
                }
                let mut count = 0usize;
                for cookie in cookies {
                    let res = self.send_command("Network.setCookie", cookie.clone()).await?;
                    if res.get("success").and_then(|v| v.as_bool()) == Some(false) {
                        return Err(BotBrowserError::Cdp(
                            "Network.setCookie rejected cookie".to_string(),
                        ));
                    }
                    count += 1;
                }
                Ok(count)
            }
            Err(e) => Err(e),
        }
    }

    /// Host-controlled browser/tab close channel (never exposed through `send_cdp_raw`).
    async fn host_close(&self) -> Result<(), BotBrowserError> {
        let _ = self.send_command("Browser.close", json!({})).await;
        Ok(())
    }

    /// Private/controlled file upload channel bound to pre-verified sandbox paths.
    /// Never exposes arbitrary `DOM.setFileInputFiles` through generic `send_command`.
    async fn set_file_input_files_sandboxed(
        &self,
        _backend_node_id: i64,
        _verified_paths: &[PathBuf],
    ) -> Result<Value, BotBrowserError> {
        Err(BotBrowserError::Unsupported(
            "sandboxed file upload is not supported by this CDP transport".to_string(),
        ))
    }

    /// Private/controlled file upload channel targeting an optional OOPIF `session_id`.
    async fn set_file_input_files_sandboxed_in_session(
        &self,
        backend_node_id: i64,
        verified_paths: &[PathBuf],
        session_id: Option<&str>,
    ) -> Result<Value, BotBrowserError> {
        match session_id.map(str::trim).filter(|s| !s.is_empty()) {
            None => {
                self.set_file_input_files_sandboxed(backend_node_id, verified_paths)
                    .await
            }
            Some(sid) => Err(BotBrowserError::Unsupported(format!(
                "sandboxed file upload in child session '{sid}' is not supported by this CDP transport"
            ))),
        }
    }

    /// Host-controlled sandboxed drag-and-drop file channel targeting CSS viewport coordinates `(x, y)`.
    async fn host_drop_files_sandboxed(
        &self,
        _x: f64,
        _y: f64,
        _verified_paths: &[PathBuf],
    ) -> Result<(), BotBrowserError> {
        Err(BotBrowserError::Unsupported(
            "sandboxed drag-drop file upload is not supported by this CDP transport".to_string(),
        ))
    }

    /// Sends a policy-validated CDP command targeting an optional flattened OOPIF `session_id`.
    async fn send_command_in_session(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, BotBrowserError> {
        match session_id.map(str::trim).filter(|s| !s.is_empty()) {
            None => self.send_command(method, params).await,
            Some(sid) => Err(BotBrowserError::Unsupported(format!(
                "CDP transport does not support cross-session routing (session_id={sid}, method={method})"
            ))),
        }
    }

    /// Returns currently attached web OOPIF iframe sessions as `(frame_id, session_id)` pairs.
    /// Browser extension targets (`chrome-extension://`) are strictly excluded.
    fn list_oopif_sessions(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Returns the currently open page-authored JavaScript dialog, if any.
    fn active_js_dialog(&self) -> Option<JsDialogState> {
        None
    }

    /// Drains and returns recently observed popup / child-page target events.
    fn take_recent_popups(&self) -> Vec<PopupEvent> {
        Vec::new()
    }

    /// Drains and returns recently intercepted `Page.fileChooserOpened` events.
    fn take_recent_file_choosers(&self) -> Vec<FileChooserEvent> {
        Vec::new()
    }

    /// Returns recently observed CDP download lifecycle events (`downloadWillBegin` / `downloadProgress`).
    fn recent_download_events(&self) -> Vec<CdpDownloadEvent> {
        Vec::new()
    }

    /// Configures the transport's download destination to an isolated session sandbox directory
    /// so agent downloads do not write to global user `~/Downloads`.
    async fn configure_sandbox_download_dir(
        &self,
        _downloads_dir: &Path,
    ) -> Result<(), BotBrowserError> {
        Ok(())
    }

    /// If backed by a live out-of-process `CefEngineHost` tab, exposes `(host, tab_id)` so UI
    /// viewports can attach `CefEngineSurface` directly for native zero-PNG rendering.
    fn cef_surface_target(&self) -> Option<(Arc<crate::engine::CefEngineHost>, u64)> {
        None
    }

    /// Returns `true` when this transport is backed by a tab that is still attached to the user's
    /// desktop browser workspace, currently visible/focused, or recently interacted with by a
    /// human within `idle_ttl` — preventing background idle reapers from destroying live tabs.
    fn is_pinned_or_user_active(&self, _idle_ttl: Duration) -> bool {
        false
    }

    /// Returns the number of currently in-flight network requests tracked from host CDP events
    /// (excluding WebSocket/EventSource/Media/Ping/Prefetch and stale >10s requests).
    fn inflight_network_count(&self) -> usize {
        0
    }

    /// Returns the epoch-ms timestamp of the latest host-observed network activity (`0` if none).
    fn last_network_activity_ms(&self) -> i64 {
        0
    }
}

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct PendingCdpRequest {
    method: String,
    tx: tokio::sync::oneshot::Sender<Result<Value, BotBrowserError>>,
}

struct WsConnHandle {
    outbound_tx: tokio::sync::mpsc::Sender<Message>,
    pending: Arc<parking_lot::Mutex<HashMap<u64, PendingCdpRequest>>>,
    session_id: Arc<parking_lot::Mutex<Option<String>>>,
    alive: Arc<AtomicBool>,
    reader_task: tokio::task::JoinHandle<()>,
    writer_task: tokio::task::JoinHandle<()>,
}

impl Drop for WsConnHandle {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        self.reader_task.abort();
        self.writer_task.abort();
    }
}

#[derive(Clone)]
struct SavedDesktopSetup {
    width: u32,
    height: u32,
    locale: String,
}

struct ResolvedWsTarget {
    ws_url: String,
    needs_target_attach: bool,
}

const MAX_HOST_OBSERVER_EVENTS: usize = 64;
const MAX_POPUP_EVENTS: usize = 32;
const MAX_FILE_CHOOSER_EVENTS: usize = 16;
const MAX_DOWNLOAD_EVENTS: usize = 32;
const STALE_INFLIGHT_REQUEST_MS: i64 = 10_000;

/// Returns `true` when `method` requires the renderer main thread and would hang if a blocking
/// JavaScript dialog (`alert`/`confirm`/`prompt`/`beforeunload`) is currently open.
fn is_renderer_blocking_cdp_method(method: &str) -> bool {
    if method == "Page.handleJavaScriptDialog"
        || method == "Page.getFrameTree"
        || method == "Page.stopLoading"
        || method == "Page.enable"
        || method == "Page.setInterceptFileChooserDialog"
        || method == "Page.addScriptToEvaluateOnNewDocument"
    {
        return false;
    }
    method.starts_with("Runtime.")
        || method.starts_with("DOM.")
        || method.starts_with("Accessibility.")
        || method.starts_with("Input.")
        || method.starts_with("Page.")
}

/// Returns `true` for long-lived or background resource types excluded from in-flight network
/// settlement counts (`WebSocket`, `EventSource`, `Media`, `Ping`, `Prefetch`).
pub fn is_excluded_inflight_resource_type(resource_type: Option<&str>) -> bool {
    let Some(raw) = resource_type.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    matches!(
        raw.to_ascii_lowercase().as_str(),
        "websocket" | "eventsource" | "media" | "ping" | "prefetch"
    )
}

/// Host-side CDP network in-flight tracker (`Network.requestWillBeSent` / `loadingFinished` /
/// `loadingFailed`), excluding long-lived streaming/media/prefetch requests and auto-pruning
/// entries older than 10 seconds so stuck analytics beacons never block idle detection.
#[derive(Debug, Clone, Default)]
pub struct NetworkInflightTracker {
    inflight: HashMap<String, i64>,
    last_activity_ms: i64,
}

impl NetworkInflightTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ingest_cdp_event_at(&mut self, method: &str, params: &Value, now_ms: i64) {
        let request_id = params
            .get("requestId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match method {
            "Network.requestWillBeSent" => {
                let resource_type = params.get("type").and_then(Value::as_str);
                if let Some(req_id) = request_id {
                    if !is_excluded_inflight_resource_type(resource_type) {
                        self.prune_stale_at(now_ms);
                        self.inflight.insert(req_id.to_string(), now_ms);
                        self.last_activity_ms = self.last_activity_ms.max(now_ms);
                    }
                }
            }
            "Network.loadingFinished" | "Network.loadingFailed" => {
                if let Some(req_id) = request_id {
                    self.inflight.remove(req_id);
                }
                self.prune_stale_at(now_ms);
                self.last_activity_ms = self.last_activity_ms.max(now_ms);
            }
            _ => {}
        }
    }

    pub fn prune_stale_at(&mut self, now_ms: i64) {
        self.inflight
            .retain(|_, started_ms| now_ms.saturating_sub(*started_ms) <= STALE_INFLIGHT_REQUEST_MS);
    }

    pub fn inflight_count_at(&mut self, now_ms: i64) -> usize {
        self.prune_stale_at(now_ms);
        self.inflight.len()
    }

    pub fn inflight_count(&mut self) -> usize {
        self.inflight_count_at(chrono::Utc::now().timestamp_millis())
    }

    pub fn last_activity_ms(&self) -> i64 {
        self.last_activity_ms
    }
}

struct HostCdpObserverBuffer {
    next_seq: u64,
    events: VecDeque<BrowserTransientEvent>,
    network_inflight: NetworkInflightTracker,
    active_dialog: Option<JsDialogState>,
    oopif_sessions: HashMap<String, String>,
    popups: VecDeque<PopupEvent>,
    file_choosers: VecDeque<FileChooserEvent>,
    downloads: HashMap<String, CdpDownloadEvent>,
    download_order: VecDeque<String>,
}

impl HostCdpObserverBuffer {
    fn new() -> Self {
        Self {
            next_seq: 0,
            events: VecDeque::new(),
            network_inflight: NetworkInflightTracker::new(),
            active_dialog: None,
            oopif_sessions: HashMap::new(),
            popups: VecDeque::new(),
            file_choosers: VecDeque::new(),
            downloads: HashMap::new(),
            download_order: VecDeque::new(),
        }
    }

    fn inflight_network_count(&mut self) -> usize {
        self.network_inflight.inflight_count()
    }

    fn last_network_activity_ms(&self) -> i64 {
        self.network_inflight.last_activity_ms()
    }

    fn push(&mut self, kind: &str, level: &str, raw_text: &str, source: &str) {
        let cleaned = sanitize_host_observer_text(raw_text);
        if cleaned.len() < 2 {
            return;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        if let Some(last) = self.events.back() {
            if last.kind == kind && last.text == cleaned && now_ms.saturating_sub(last.ts_ms) < 1500
            {
                return;
            }
        }
        self.next_seq = self.next_seq.saturating_add(1);
        self.events.push_back(BrowserTransientEvent {
            seq: self.next_seq,
            ts_ms: now_ms,
            age_ms: 0,
            kind: kind.to_string(),
            level: level.to_string(),
            text: cleaned,
            source: Some(source.chars().take(80).collect()),
        });
        while self.events.len() > MAX_HOST_OBSERVER_EVENTS {
            self.events.pop_front();
        }
    }

    fn record_popup(&mut self, popup: PopupEvent) {
        if let Some(existing) = self.popups.iter_mut().find(|p| p.target_id == popup.target_id) {
            if !popup.url.is_empty() {
                existing.url = popup.url;
            }
            if !popup.title.is_empty() {
                existing.title = popup.title;
            }
            if popup.opener_target_id.is_some() {
                existing.opener_target_id = popup.opener_target_id;
            }
            if popup.opener_frame_id.is_some() {
                existing.opener_frame_id = popup.opener_frame_id;
            }
            return;
        }
        self.popups.push_back(popup);
        while self.popups.len() > MAX_POPUP_EVENTS {
            self.popups.pop_front();
        }
    }

    fn record_download(&mut self, ev: CdpDownloadEvent) {
        let guid = ev.guid.clone();
        if !self.downloads.contains_key(&guid) {
            self.download_order.push_back(guid.clone());
            while self.download_order.len() > MAX_DOWNLOAD_EVENTS {
                if let Some(old_guid) = self.download_order.pop_front() {
                    self.downloads.remove(&old_guid);
                }
            }
        }
        self.downloads.insert(guid, ev);
    }

    /// Ingests one CDP event JSON message. Returns `true` when cached isolated-world execution
    /// contexts should be evicted (e.g. main-frame navigation or execution-context destruction).
    fn ingest_cdp_event(&mut self, msg: &Value) -> bool {
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            return false;
        };
        let params = msg.get("params").unwrap_or(&Value::Null);
        let envelope_session_id = msg
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.network_inflight
            .ingest_cdp_event_at(method, params, now_ms);

        let mut invalidate_isolated_worlds = false;
        match method {
            "Network.loadingFailed" => {
                if params.get("canceled").and_then(Value::as_bool) == Some(true) {
                    return false;
                }
                let err_text = params
                    .get("errorText")
                    .and_then(Value::as_str)
                    .unwrap_or("request failed");
                if err_text.to_ascii_lowercase().contains("aborted") {
                    return false;
                }
                self.push(
                    "network_error",
                    "error",
                    &format!("Network loading failed: {err_text}"),
                    "cdp:Network.loadingFailed",
                );
            }
            "Network.responseReceived" => {
                let Some(resp) = params.get("response") else {
                    return false;
                };
                let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0);
                if status >= 400 {
                    let raw_url = resp.get("url").and_then(Value::as_str).unwrap_or("");
                    let redacted = crate::host_facts::redact_sensitive_url(raw_url);
                    let short = url::Url::parse(&redacted)
                        .map(|u| u.path().to_string())
                        .unwrap_or(redacted);
                    self.push(
                        "network_error",
                        "error",
                        &format!("HTTP {status} ({short})"),
                        "cdp:Network.responseReceived",
                    );
                }
            }
            "Log.entryAdded" => {
                let Some(entry) = params.get("entry") else {
                    return false;
                };
                let level = entry.get("level").and_then(Value::as_str).unwrap_or("");
                if matches!(level, "error" | "warning") {
                    let text = entry.get("text").and_then(Value::as_str).unwrap_or("");
                    self.push("console_error", level, text, "cdp:Log.entryAdded");
                }
            }
            "Runtime.exceptionThrown" => {
                let details = params.get("exceptionDetails");
                let text = details
                    .and_then(|d| {
                        d.get("exception")
                            .and_then(|e| e.get("description").or_else(|| e.get("value")))
                            .and_then(Value::as_str)
                            .or_else(|| d.get("text").and_then(Value::as_str))
                    })
                    .unwrap_or("");
                if !text.to_ascii_lowercase().contains("resizeobserver") {
                    self.push(
                        "console_error",
                        "error",
                        text,
                        "cdp:Runtime.exceptionThrown",
                    );
                }
            }
            "Page.javascriptDialogOpening" => {
                let dialog_type = params
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("alert")
                    .trim()
                    .to_string();
                let message = params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .take(512)
                    .collect::<String>();
                let url = params
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(crate::host_facts::redact_sensitive_url);
                let default_prompt = params
                    .get("defaultPrompt")
                    .and_then(Value::as_str)
                    .map(|s| s.chars().take(256).collect());
                let has_browser_handler = params
                    .get("hasBrowserHandler")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let state = JsDialogState {
                    dialog_type: dialog_type.clone(),
                    message: message.clone(),
                    url,
                    default_prompt,
                    has_browser_handler,
                    opened_at_ms: now_ms,
                };
                self.push(
                    "dialog",
                    "warning",
                    &state.summary(),
                    "cdp:Page.javascriptDialogOpening",
                );
                self.active_dialog = Some(state);
            }
            "Page.javascriptDialogClosed" => {
                self.active_dialog = None;
            }
            "Page.fileChooserOpened" => {
                let frame_id = params
                    .get("frameId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mode = params
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or("selectSingle")
                    .trim()
                    .to_string();
                let backend_node_id = params
                    .get("backendNodeId")
                    .and_then(Value::as_i64)
                    .filter(|&id| id > 0);
                self.file_choosers.push_back(FileChooserEvent {
                    frame_id,
                    mode,
                    backend_node_id,
                    session_id: envelope_session_id,
                    opened_at_ms: now_ms,
                });
                while self.file_choosers.len() > MAX_FILE_CHOOSER_EVENTS {
                    self.file_choosers.pop_front();
                }
            }
            "Page.downloadWillBegin" | "Browser.downloadWillBegin" => {
                if let Some(guid) = params
                    .get("guid")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let url = params
                        .get("url")
                        .and_then(Value::as_str)
                        .map(crate::host_facts::redact_sensitive_url)
                        .unwrap_or_default();
                    let suggested_filename = params
                        .get("suggestedFilename")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    self.record_download(CdpDownloadEvent {
                        guid: guid.to_string(),
                        url,
                        suggested_filename,
                        state: "inProgress".to_string(),
                        total_bytes: 0,
                        received_bytes: 0,
                        updated_at_ms: now_ms,
                    });
                }
            }
            "Page.downloadProgress" | "Browser.downloadProgress" => {
                if let Some(guid) = params
                    .get("guid")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let state = params
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or("inProgress")
                        .trim()
                        .to_string();
                    let total_bytes = params
                        .get("totalBytes")
                        .and_then(Value::as_f64)
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .map(|v| v as u64)
                        .unwrap_or(0);
                    let received_bytes = params
                        .get("receivedBytes")
                        .and_then(Value::as_f64)
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .map(|v| v as u64)
                        .unwrap_or(0);
                    let existing = self.downloads.get(guid).cloned();
                    self.record_download(CdpDownloadEvent {
                        guid: guid.to_string(),
                        url: existing.as_ref().map(|e| e.url.clone()).unwrap_or_default(),
                        suggested_filename: existing
                            .as_ref()
                            .map(|e| e.suggested_filename.clone())
                            .unwrap_or_default(),
                        state,
                        total_bytes,
                        received_bytes,
                        updated_at_ms: now_ms,
                    });
                }
            }
            "Target.attachedToTarget" => {
                let sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(info) = params.get("targetInfo") {
                    let target_type = info
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let target_id = info
                        .get("targetId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let raw_url = info
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    // Strictly exclude browser extension targets from OOPIF/popup tracking.
                    if !raw_url.is_empty() && browser_policy::extension_origin(raw_url) {
                        return false;
                    }
                    if target_type == "iframe" {
                        if let (Some(session_id), false) = (sid, target_id.is_empty()) {
                            self.oopif_sessions
                                .insert(target_id.to_string(), session_id.to_string());
                        }
                    } else if target_type == "page" && !target_id.is_empty() {
                        let opener_target_id = info
                            .get("openerId")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let opener_frame_id = info
                            .get("openerFrameId")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        if opener_target_id.is_some() || opener_frame_id.is_some() {
                            let title = info
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            self.record_popup(PopupEvent {
                                target_id: target_id.to_string(),
                                url: crate::host_facts::redact_sensitive_url(raw_url),
                                title,
                                opener_target_id,
                                opener_frame_id,
                                opened_at_ms: now_ms,
                            });
                        }
                    }
                }
            }
            "Target.detachedFromTarget" => {
                if let Some(sid) = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.oopif_sessions.retain(|_, v| v != sid);
                }
                if let Some(tid) = params
                    .get("targetId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.oopif_sessions.remove(tid);
                }
            }
            "Target.targetCreated" | "Target.targetInfoChanged" => {
                if let Some(info) = params.get("targetInfo") {
                    let target_type = info
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let target_id = info
                        .get("targetId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let raw_url = info
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if !raw_url.is_empty() && browser_policy::extension_origin(raw_url) {
                        if !target_id.is_empty() {
                            self.oopif_sessions.remove(target_id);
                        }
                        return false;
                    }
                    if target_type == "page" && !target_id.is_empty() {
                        let opener_target_id = info
                            .get("openerId")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let opener_frame_id = info
                            .get("openerFrameId")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        if opener_target_id.is_some() || opener_frame_id.is_some() {
                            let title = info
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            self.record_popup(PopupEvent {
                                target_id: target_id.to_string(),
                                url: crate::host_facts::redact_sensitive_url(raw_url),
                                title,
                                opener_target_id,
                                opener_frame_id,
                                opened_at_ms: now_ms,
                            });
                        }
                    }
                }
            }
            "Page.frameNavigated" => {
                // Evict cached isolated-world context IDs on main-frame navigation.
                if params
                    .get("frame")
                    .and_then(|f| f.get("parentId"))
                    .is_none()
                {
                    invalidate_isolated_worlds = true;
                }
            }
            "Runtime.executionContextsCleared" | "Runtime.executionContextDestroyed" => {
                invalidate_isolated_worlds = true;
            }
            _ => {}
        }
        invalidate_isolated_worlds
    }

    fn events_since(&self, since_seq: u64, limit: usize) -> Vec<BrowserTransientEvent> {
        if limit == 0 || self.events.is_empty() {
            return Vec::new();
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        // `self.events` is strictly ordered by monotonically increasing `seq`.
        let start = self.events.partition_point(|e| e.seq <= since_seq);
        let available = self.events.len().saturating_sub(start);
        let slice_start = if available > limit {
            self.events.len() - limit
        } else {
            start
        };
        let mut matched = Vec::with_capacity(self.events.len().saturating_sub(slice_start));
        for e in self.events.iter().skip(slice_start) {
            let mut cloned = e.clone();
            cloned.age_ms = now_ms.saturating_sub(cloned.ts_ms).max(0) as u64;
            matched.push(cloned);
        }
        matched
    }
}

async fn read_bounded_json_response(
    mut resp: reqwest::Response,
    max_bytes: usize,
    url: &str,
) -> Result<Value, BotBrowserError> {
    if resp
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(BotBrowserError::Io(format!(
            "CDP discovery response at {url} exceeded {max_bytes} byte limit"
        )));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        BotBrowserError::Io(format!("failed reading CDP discovery response at {url}: {e}"))
    })? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(BotBrowserError::Io(format!(
                "CDP discovery response at {url} exceeded {max_bytes} byte limit"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|e| {
        BotBrowserError::Io(format!("failed to parse CDP discovery JSON from {url}: {e}"))
    })
}

fn sanitize_host_observer_text(raw: &str) -> String {
    let collapsed: String = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("bearer ")
        || lower.contains("sk-")
        || lower.contains("ghp_")
        || lower.contains("gho_")
        || lower.contains("access_token=")
    {
        return "[REDACTED]".to_string();
    }
    trimmed.chars().take(280).collect()
}

pub struct WsCdpTransport {
    endpoint: String,
    http_client: reqwest::Client,
    command_timeout: Duration,
    next_id: AtomicU64,
    ws_conn: Mutex<Option<Arc<WsConnHandle>>>,
    observer_events: Arc<parking_lot::Mutex<HostCdpObserverBuffer>>,
    isolated_world_contexts: Arc<parking_lot::Mutex<HashMap<(String, String), i64>>>,
    saved_desktop_setup: parking_lot::Mutex<Option<SavedDesktopSetup>>,
    saved_fingerprint_profile: parking_lot::Mutex<Option<browser_policy::FingerprintProfileSpec>>,
    saved_download_dir: parking_lot::Mutex<Option<String>>,
}

impl WsCdpTransport {
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self::with_timeout(endpoint, DEFAULT_CDP_COMMAND_TIMEOUT)
    }

    pub fn with_timeout(endpoint: impl Into<String>, command_timeout: Duration) -> Self {
        let http_client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self::with_client(endpoint, http_client, command_timeout)
    }

    pub fn with_client(
        endpoint: impl Into<String>,
        http_client: reqwest::Client,
        command_timeout: Duration,
    ) -> Self {
        Self {
            endpoint: endpoint.into().trim().trim_end_matches('/').to_string(),
            http_client,
            command_timeout: command_timeout.max(Duration::from_millis(1)),
            next_id: AtomicU64::new(1),
            ws_conn: Mutex::new(None),
            observer_events: Arc::new(parking_lot::Mutex::new(HostCdpObserverBuffer::new())),
            isolated_world_contexts: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            saved_desktop_setup: parking_lot::Mutex::new(None),
            saved_fingerprint_profile: parking_lot::Mutex::new(None),
            saved_download_dir: parking_lot::Mutex::new(None),
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    async fn resolve_ws_target(&self) -> Result<ResolvedWsTarget, BotBrowserError> {
        if self.endpoint.is_empty() {
            return Err(BotBrowserError::Cdp(
                "CDP endpoint cannot be empty; expected 'http://host:port', 'https://...', 'ws://...', or 'wss://...'".to_string(),
            ));
        }
        if self.endpoint.starts_with("ws://") || self.endpoint.starts_with("wss://") {
            let needs_target_attach = self.endpoint.contains("/devtools/browser");
            return Ok(ResolvedWsTarget {
                ws_url: self.endpoint.clone(),
                needs_target_attach,
            });
        }
        if !self.endpoint.starts_with("http://") && !self.endpoint.starts_with("https://") {
            return Err(BotBrowserError::Cdp(format!(
                "invalid CDP endpoint '{}'; expected scheme http://, https://, ws://, or wss://",
                crate::host_facts::redact_sensitive_url(&self.endpoint)
            )));
        }

        let discovery_timeout = self.command_timeout.min(Duration::from_secs(3));
        let version_url = format!("{}/json/version", self.endpoint);
        if let Ok(version_resp) = self
            .http_client
            .get(&version_url)
            .timeout(discovery_timeout)
            .send()
            .await
        {
            if version_resp.status().is_success() {
                match read_bounded_json_response(
                    version_resp,
                    MAX_CDP_DISCOVERY_BYTES,
                    &version_url,
                )
                .await
                {
                    Ok(body) => {
                        if let Some(ws_url) = body
                            .as_object()
                            .and_then(|obj| obj.get("webSocketDebuggerUrl"))
                            .and_then(|v| v.as_str())
                            .filter(|s| s.starts_with("ws://") || s.starts_with("wss://"))
                        {
                            return Ok(ResolvedWsTarget {
                                ws_url: ws_url.to_string(),
                                needs_target_attach: ws_url.contains("/devtools/browser"),
                            });
                        }
                    }
                    Err(err) => {
                        tracing::debug!(
                            phase = "cdp_discovery_version",
                            error = %err,
                            "CDP /json/version discovery fell back to /json/list"
                        );
                    }
                }
            }
        }

        let list_url = format!("{}/json/list", self.endpoint);
        let list_resp = self
            .http_client
            .get(&list_url)
            .timeout(discovery_timeout)
            .send()
            .await
            .map_err(|e| {
                BotBrowserError::Io(format!("CDP discovery request failed at {list_url}: {e}"))
            })?;

        if list_resp.status().is_success() {
            let targets =
                read_bounded_json_response(list_resp, MAX_CDP_DISCOVERY_BYTES, &list_url).await?;
            if let Some(ws_url) = extract_ws_url_from_list(&targets) {
                if ws_url.starts_with("ws://") || ws_url.starts_with("wss://") {
                    return Ok(ResolvedWsTarget {
                        ws_url,
                        needs_target_attach: false,
                    });
                }
            }
        }

        Err(BotBrowserError::Cdp(format!(
            "no page target with valid ws(s):// webSocketDebuggerUrl found at {}",
            crate::host_facts::redact_sensitive_url(&self.endpoint)
        )))
    }

    fn spawn_conn_handle(&self, stream: WsStream) -> Arc<WsConnHandle> {
        let (mut ws_sink, mut ws_read) = stream.split();
        let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel::<Message>(256);
        let pending: Arc<parking_lot::Mutex<HashMap<u64, PendingCdpRequest>>> =
            Arc::new(parking_lot::Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));

        let alive_writer = Arc::clone(&alive);
        let pending_writer = Arc::clone(&pending);
        let writer_task = tokio::spawn(async move {
            while let Some(msg) = outbound_rx.recv().await {
                if let Err(err) = ws_sink.send(msg).await {
                    alive_writer.store(false, Ordering::Release);
                    fail_all_pending_requests(
                        &pending_writer,
                        format!("CDP WebSocket send error: {err}"),
                    );
                    break;
                }
            }
            let _ = ws_sink.close().await;
        });

        let outbound_pong = outbound_tx.clone();
        let pending_reader = Arc::clone(&pending);
        let alive_reader = Arc::clone(&alive);
        let observer_ref = Arc::clone(&self.observer_events);
        let iso_ref = Arc::clone(&self.isolated_world_contexts);
        let reader_task = tokio::spawn(async move {
            let mut consecutive_malformed: usize = 0;
            let close_reason = loop {
                match ws_read.next().await {
                    Some(Ok(Message::Text(txt))) => {
                        match dispatch_incoming_cdp_frame(
                            txt.as_bytes(),
                            &pending_reader,
                            &observer_ref,
                            &iso_ref,
                        ) {
                            Ok(()) => consecutive_malformed = 0,
                            Err(reason) => {
                                consecutive_malformed += 1;
                                tracing::warn!(
                                    frame_bytes = txt.len(),
                                    consecutive_malformed,
                                    reason = %reason,
                                    "received malformed CDP text frame in background reader"
                                );
                                if consecutive_malformed >= MAX_CONSECUTIVE_MALFORMED_CDP_FRAMES {
                                    break format!(
                                        "CDP peer sent {consecutive_malformed} consecutive malformed frames: {reason}"
                                    );
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        match dispatch_incoming_cdp_frame(
                            &bytes,
                            &pending_reader,
                            &observer_ref,
                            &iso_ref,
                        ) {
                            Ok(()) => consecutive_malformed = 0,
                            Err(reason) => {
                                consecutive_malformed += 1;
                                tracing::warn!(
                                    frame_bytes = bytes.len(),
                                    consecutive_malformed,
                                    reason = %reason,
                                    "received malformed CDP binary frame in background reader"
                                );
                                if consecutive_malformed >= MAX_CONSECUTIVE_MALFORMED_CDP_FRAMES {
                                    break format!(
                                        "CDP peer sent {consecutive_malformed} consecutive malformed frames: {reason}"
                                    );
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        let _ = outbound_pong.try_send(Message::Pong(data));
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Frame(_))) => {}
                    Some(Ok(Message::Close(_))) => {
                        break "CDP WebSocket closed by peer".to_string();
                    }
                    Some(Err(err)) => {
                        break format!("CDP WebSocket read error: {err}");
                    }
                    None => {
                        break "CDP WebSocket EOF".to_string();
                    }
                }
            };
            alive_reader.store(false, Ordering::Release);
            fail_all_pending_requests(&pending_reader, close_reason);
        });

        Arc::new(WsConnHandle {
            outbound_tx,
            pending,
            session_id: Arc::new(parking_lot::Mutex::new(None)),
            alive,
            reader_task,
            writer_task,
        })
    }

    async fn send_on_handle(
        &self,
        handle: &WsConnHandle,
        method: &str,
        params: Value,
        explicit_session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, BotBrowserError> {
        if !handle.alive.load(Ordering::Acquire) {
            return Err(BotBrowserError::Io(format!(
                "CDP WebSocket connection is closed before sending '{method}'"
            )));
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut payload_obj = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        let effective_sid = explicit_session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                if !method.starts_with("Target.") && !method.starts_with("Browser.") {
                    handle.session_id.lock().clone()
                } else {
                    None
                }
            });
        if let (Some(sid), Some(map)) = (effective_sid, payload_obj.as_object_mut()) {
            map.insert("sessionId".to_string(), Value::String(sid));
        }

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.pending.lock().insert(
            id,
            PendingCdpRequest {
                method: method.to_string(),
                tx,
            },
        );

        let timeout_ms = timeout.as_millis() as u64;
        let deadline = tokio::time::Instant::now() + timeout;
        let send_res = tokio::time::timeout_at(
            deadline,
            handle.outbound_tx.send(Message::Text(payload_obj.to_string())),
        )
        .await;
        match send_res {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                handle.pending.lock().remove(&id);
                return Err(BotBrowserError::Io(format!(
                    "CDP WebSocket outbound queue closed while sending '{method}'"
                )));
            }
            Err(_) => {
                handle.pending.lock().remove(&id);
                return Err(BotBrowserError::SidecarTimeout {
                    method: method.to_string(),
                    timeout_ms,
                });
            }
        }

        match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(res)) => {
                if res.is_ok() && method == "Page.handleJavaScriptDialog" {
                    self.observer_events.lock().active_dialog = None;
                }
                res
            }
            Ok(Err(_)) => Err(BotBrowserError::Io(format!(
                "CDP WebSocket closed while waiting for '{method}'"
            ))),
            Err(_) => {
                handle.pending.lock().remove(&id);
                Err(BotBrowserError::SidecarTimeout {
                    method: method.to_string(),
                    timeout_ms,
                })
            }
        }
    }

    async fn attach_or_create_page_session_on_handle(
        &self,
        handle: &WsConnHandle,
    ) -> Result<String, BotBrowserError> {
        let targets = self
            .send_on_handle(handle, "Target.getTargets", json!({}), None, self.command_timeout)
            .await?;

        let existing_target_id = targets
            .get("targetInfos")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|t| t.get("type").and_then(|v| v.as_str()) == Some("page"))
                    .or_else(|| arr.first())
            })
            .and_then(|t| t.get("targetId"))
            .and_then(|v| v.as_str())
            .map(ToString::to_string);

        let target_id = match existing_target_id {
            Some(id) if !id.is_empty() => id,
            _ => {
                let created = self
                    .send_on_handle(
                        handle,
                        "Target.createTarget",
                        json!({ "url": "about:blank" }),
                        None,
                        self.command_timeout,
                    )
                    .await?;
                created
                    .get("targetId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .ok_or_else(|| {
                        BotBrowserError::Cdp("Target.createTarget missing targetId".to_string())
                    })?
            }
        };

        let attached = self
            .send_on_handle(
                handle,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                None,
                self.command_timeout,
            )
            .await?;

        attached
            .get("sessionId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .ok_or_else(|| {
                BotBrowserError::Cdp("Target.attachToTarget missing sessionId".to_string())
            })
    }

    async fn enable_session_domains_on_handle(&self, handle: &WsConnHandle) {
        let init_timeout = self.command_timeout.min(Duration::from_millis(1500));
        let _ = self
            .send_on_handle(handle, "Page.enable", json!({}), None, init_timeout)
            .await;
        let _ = self
            .send_on_handle(handle, "Network.enable", json!({}), None, init_timeout)
            .await;
        let _ = self
            .send_on_handle(handle, "Log.enable", json!({}), None, init_timeout)
            .await;
        let page_sid = handle.session_id.lock().clone();
        let _ = self
            .send_on_handle(
                handle,
                "Target.setAutoAttach",
                json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": false,
                    "flatten": true
                }),
                page_sid.as_deref(),
                init_timeout,
            )
            .await;
        let _ = self
            .send_on_handle(
                handle,
                "Target.setDiscoverTargets",
                json!({ "discover": true }),
                None,
                init_timeout,
            )
            .await;

        let saved_setup = self.saved_desktop_setup.lock().clone();
        if let Some(setup) = saved_setup {
            let _ = self
                .apply_desktop_setup_on_handle(handle, &setup, init_timeout)
                .await;
        }
        let saved_fp = self.saved_fingerprint_profile.lock().clone();
        if let Some(spec) = saved_fp {
            self.apply_fingerprint_profile_on_handle(handle, &spec, init_timeout)
                .await;
        }
        let saved_dl = self.saved_download_dir.lock().clone();
        if let Some(dl_path) = saved_dl {
            let _ = self
                .send_on_handle(
                    handle,
                    "Browser.setDownloadBehavior",
                    json!({
                        "behavior": "allowAndName",
                        "downloadPath": dl_path,
                        "eventsEnabled": true
                    }),
                    None,
                    init_timeout,
                )
                .await;
        }
    }

    async fn apply_fingerprint_profile_on_handle(
        &self,
        handle: &WsConnHandle,
        spec: &browser_policy::FingerprintProfileSpec,
        timeout: Duration,
    ) {
        let (commands, stealth_js) = build_cdp_fingerprint_bundle(spec);
        let _ = self
            .send_on_handle(handle, "Page.enable", json!({}), None, timeout)
            .await;
        for cmd in commands {
            let _ = self
                .send_on_handle(handle, cmd.method, cmd.params, None, timeout)
                .await;
        }
        let _ = self
            .send_on_handle(
                handle,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": stealth_js }),
                None,
                timeout,
            )
            .await;
    }

    async fn apply_desktop_setup_on_handle(
        &self,
        handle: &WsConnHandle,
        setup: &SavedDesktopSetup,
        timeout: Duration,
    ) {
        let _ = self
            .send_on_handle(
                handle,
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": setup.width.max(320),
                    "height": setup.height.max(240),
                    "deviceScaleFactor": 1,
                    "mobile": false
                }),
                None,
                timeout,
            )
            .await;
        let accept_lang = accept_language_for_locale(&setup.locale);
        let _ = self
            .send_on_handle(
                handle,
                "Emulation.setLocaleOverride",
                json!({ "locale": setup.locale }),
                None,
                timeout,
            )
            .await;
        let _ = self
            .send_on_handle(
                handle,
                "Network.setExtraHTTPHeaders",
                json!({ "headers": { "Accept-Language": accept_lang } }),
                None,
                timeout,
            )
            .await;
        let _ = self
            .send_on_handle(
                handle,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({
                    "source": crate::observer::FABUSHI_OBSERVER_BOOT_JS,
                    "worldName": crate::observer::FABUSHI_OBSERVER_ISOLATED_WORLD_NAME
                }),
                None,
                timeout,
            )
            .await;
    }

    async fn connect_ws(&self) -> Result<Arc<WsConnHandle>, BotBrowserError> {
        let started = Instant::now();
        let resolved = self.resolve_ws_target().await?;
        let (stream, _) = tokio::time::timeout(
            self.command_timeout,
            connect_async_with_config(&resolved.ws_url, Some(cdp_ws_config()), false),
        )
        .await
        .map_err(|_| {
            tracing::warn!(
                phase = "cdp_ws_connect",
                elapsed_ms = started.elapsed().as_millis() as u64,
                timeout_ms = self.command_timeout.as_millis() as u64,
                endpoint = %crate::host_facts::redact_sensitive_url(&resolved.ws_url),
                "CDP WebSocket connect timed out"
            );
            BotBrowserError::SidecarTimeout {
                method: "ws_connect".to_string(),
                timeout_ms: self.command_timeout.as_millis() as u64,
            }
        })?
        .map_err(|e| {
            tracing::warn!(
                phase = "cdp_ws_connect",
                elapsed_ms = started.elapsed().as_millis() as u64,
                endpoint = %crate::host_facts::redact_sensitive_url(&resolved.ws_url),
                error = %e,
                "CDP WebSocket connect failed"
            );
            BotBrowserError::Io(format!(
                "CDP WebSocket connect failed at {}: {e}",
                crate::host_facts::redact_sensitive_url(&resolved.ws_url)
            ))
        })?;

        let handle = self.spawn_conn_handle(stream);
        if resolved.needs_target_attach {
            let sid = self.attach_or_create_page_session_on_handle(&handle).await?;
            *handle.session_id.lock() = Some(sid);
        }

        // Reset stale per-connection state before enabling domains on the fresh connection.
        {
            let mut obs = self.observer_events.lock();
            obs.oopif_sessions.clear();
            obs.active_dialog = None;
        }
        self.isolated_world_contexts.lock().clear();
        self.enable_session_domains_on_handle(&handle).await;

        tracing::debug!(
            phase = "cdp_ws_connect",
            elapsed_ms = started.elapsed().as_millis() as u64,
            has_session_id = handle.session_id.lock().is_some(),
            "CDP WebSocket connected with event-driven reader"
        );
        Ok(handle)
    }

    async fn get_or_connect_handle(&self) -> Result<Arc<WsConnHandle>, BotBrowserError> {
        let mut guard = self.ws_conn.lock().await;
        if let Some(existing) = guard.as_ref() {
            if existing.alive.load(Ordering::Acquire) {
                return Ok(Arc::clone(existing));
            }
        }
        let fresh = self.connect_ws().await?;
        *guard = Some(Arc::clone(&fresh));
        Ok(fresh)
    }

    async fn drop_handle_if_current(&self, stale: &Arc<WsConnHandle>) {
        let mut guard = self.ws_conn.lock().await;
        if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, stale)) {
            *guard = None;
            self.isolated_world_contexts.lock().clear();
        }
    }

    async fn send_raw_internal(&self, method: &str, params: Value) -> Result<Value, BotBrowserError> {
        self.send_raw_in_session_internal(method, params, None).await
    }

    async fn send_raw_in_session_internal(
        &self,
        method: &str,
        params: Value,
        explicit_session_id: Option<&str>,
    ) -> Result<Value, BotBrowserError> {
        // Fast-fail immediately when a blocking JS dialog is active rather than hanging 15s on
        // renderer-bound CDP calls.
        if is_renderer_blocking_cdp_method(method) {
            if let Some(dialog) = self.observer_events.lock().active_dialog.clone() {
                return Err(BotBrowserError::DialogBlocked {
                    dialog_type: dialog.dialog_type,
                    message: dialog.message,
                });
            }
        }

        let started = Instant::now();
        for attempt in 0..2 {
            let handle = self.get_or_connect_handle().await?;
            let res = self
                .send_on_handle(
                    &handle,
                    method,
                    params.clone(),
                    explicit_session_id,
                    self.command_timeout,
                )
                .await;

            match res {
                Ok(val) => return Ok(val),
                Err(BotBrowserError::Cdp(msg))
                    if attempt == 0
                        && explicit_session_id.is_none()
                        && handle.session_id.lock().is_none()
                        && msg.contains("No page") =>
                {
                    tracing::debug!(
                        cdp_method = method,
                        phase = "cdp_lazy_attach",
                        "CDP target reported no active page; attaching or creating page session"
                    );
                    match self.attach_or_create_page_session_on_handle(&handle).await {
                        Ok(sid) => {
                            *handle.session_id.lock() = Some(sid);
                            self.enable_session_domains_on_handle(&handle).await;
                        }
                        Err(attach_err) => {
                            if matches!(
                                attach_err,
                                BotBrowserError::Io(_) | BotBrowserError::SidecarTimeout { .. }
                            ) {
                                self.drop_handle_if_current(&handle).await;
                            }
                            return Err(attach_err);
                        }
                    }
                }
                Err(err @ BotBrowserError::Io(_))
                | Err(err @ BotBrowserError::SidecarTimeout { .. }) => {
                    let is_timeout = matches!(err, BotBrowserError::SidecarTimeout { .. });
                    // If a dialog opened while the command was in flight, surface DialogBlocked!
                    if is_timeout && is_renderer_blocking_cdp_method(method) {
                        if let Some(dialog) = self.observer_events.lock().active_dialog.clone() {
                            return Err(BotBrowserError::DialogBlocked {
                                dialog_type: dialog.dialog_type,
                                message: dialog.message,
                            });
                        }
                    }
                    self.drop_handle_if_current(&handle).await;
                    tracing::warn!(
                        cdp_method = method,
                        attempt = attempt + 1,
                        is_timeout,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        "CDP WebSocket command failed; dropping pooled connection"
                    );
                    if attempt == 1 || is_timeout || explicit_session_id.is_some() {
                        return Err(err);
                    }
                }
                Err(err) => return Err(err),
            }
        }

        Err(BotBrowserError::Io(format!(
            "CDP WebSocket send failed after reconnect for '{method}'"
        )))
    }
}

fn fail_all_pending_requests(
    pending: &parking_lot::Mutex<HashMap<u64, PendingCdpRequest>>,
    reason: String,
) {
    let drained: Vec<PendingCdpRequest> = pending.lock().drain().map(|(_, req)| req).collect();
    for req in drained {
        let _ = req.tx.send(Err(BotBrowserError::Io(format!(
            "{reason} (method '{}')",
            req.method
        ))));
    }
}

fn dispatch_incoming_cdp_frame(
    raw: &[u8],
    pending: &parking_lot::Mutex<HashMap<u64, PendingCdpRequest>>,
    observer_events: &parking_lot::Mutex<HostCdpObserverBuffer>,
    isolated_world_contexts: &parking_lot::Mutex<HashMap<(String, String), i64>>,
) -> Result<(), String> {
    if raw.len() > MAX_CDP_WS_MESSAGE_BYTES {
        return Err(format!(
            "CDP frame exceeded {MAX_CDP_WS_MESSAGE_BYTES} byte limit ({} bytes)",
            raw.len()
        ));
    }
    let msg = serde_json::from_slice::<Value>(raw).map_err(|e| e.to_string())?;
    if !msg.is_object() {
        return Err("expected JSON object CDP message".to_string());
    }
    if let Some(id) = msg.get("id").and_then(Value::as_u64) {
        if let Some(req) = pending.lock().remove(&id) {
            if let Some(err) = msg.get("error").filter(|v| !v.is_null()) {
                let _ = req.tx.send(Err(BotBrowserError::Cdp(format!(
                    "CDP error in '{}': {err}",
                    req.method
                ))));
            } else {
                let _ = req
                    .tx
                    .send(Ok(msg.get("result").cloned().unwrap_or_else(|| json!({}))));
            }
        }
        return Ok(());
    }
    if msg.get("method").is_some() {
        let should_evict_iso = observer_events.lock().ingest_cdp_event(&msg);
        if should_evict_iso {
            isolated_world_contexts.lock().clear();
        }
    }
    Ok(())
}

fn extract_ws_url_from_list(targets: &Value) -> Option<String> {
    let arr = targets.as_array()?;
    let preferred = arr
        .iter()
        .find(|t| t.get("type").and_then(|v| v.as_str()) == Some("page"))
        .or_else(|| arr.first())?;
    preferred
        .get("webSocketDebuggerUrl")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
}

fn is_stale_isolated_context_error(err: &BotBrowserError) -> bool {
    let BotBrowserError::Cdp(msg) = err else {
        return false;
    };
    let lower = msg.to_ascii_lowercase();
    lower.contains("cannot find context")
        || lower.contains("execution context was destroyed")
        || lower.contains("unique context")
        || lower.contains("context with specified id")
}

fn verify_physical_upload_files(verified_paths: &[PathBuf]) -> Result<Vec<String>, BotBrowserError> {
    if verified_paths.is_empty() {
        return Err(BotBrowserError::Sandbox(
            "upload file list cannot be empty".to_string(),
        ));
    }
    browser_policy::validate_upload_batch_count(verified_paths.len())?;
    let mut file_strings = Vec::with_capacity(verified_paths.len());
    for path in verified_paths {
        let path_str = path.to_str().ok_or_else(|| {
            BotBrowserError::Sandbox("upload path contains invalid UTF-8".to_string())
        })?;
        let verified = browser_policy::verify_local_path(path_str).map_err(|err| {
            BotBrowserError::Sandbox(format!(
                "upload file '{}' failed physical path verification: {err:?}",
                path.display()
            ))
        })?;
        if !verified.is_file {
            return Err(BotBrowserError::Sandbox(format!(
                "upload path '{}' is not a regular file",
                path.display()
            )));
        }
        let meta = std::fs::symlink_metadata(&verified.path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(BotBrowserError::Sandbox(
                "upload path must be a regular non-symlink file".to_string(),
            ));
        }
        browser_policy::validate_upload_file_size(meta.len())?;
        file_strings.push(verified.path);
    }
    Ok(file_strings)
}

#[async_trait]
impl CdpTransport for WsCdpTransport {
    async fn send_command(&self, method: &str, params: Value) -> Result<Value, BotBrowserError> {
        validate_cdp_command(method, &params)?;
        self.send_raw_internal(method, params).await
    }

    async fn send_command_in_session(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, BotBrowserError> {
        validate_cdp_command(method, &params)?;
        self.send_raw_in_session_internal(method, params, session_id)
            .await
    }

    async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
        Ok(self.endpoint.clone())
    }

    fn is_real_browser_transport(&self) -> bool {
        true
    }

    fn list_oopif_sessions(&self) -> Vec<(String, String)> {
        self.observer_events
            .lock()
            .oopif_sessions
            .iter()
            .map(|(fid, sid)| (fid.clone(), sid.clone()))
            .collect()
    }

    fn active_js_dialog(&self) -> Option<JsDialogState> {
        self.observer_events.lock().active_dialog.clone()
    }

    fn take_recent_popups(&self) -> Vec<PopupEvent> {
        self.observer_events.lock().popups.drain(..).collect()
    }

    fn take_recent_file_choosers(&self) -> Vec<FileChooserEvent> {
        self.observer_events
            .lock()
            .file_choosers
            .drain(..)
            .collect()
    }

    fn recent_download_events(&self) -> Vec<CdpDownloadEvent> {
        let obs = self.observer_events.lock();
        obs.download_order
            .iter()
            .filter_map(|guid| obs.downloads.get(guid).cloned())
            .collect()
    }

    async fn host_navigate(&self, url: &str) -> Result<Value, BotBrowserError> {
        self.isolated_world_contexts.lock().clear();
        self.send_raw_internal("Page.navigate", json!({ "url": url }))
            .await
    }

    async fn host_reload(&self, ignore_cache: bool) -> Result<Value, BotBrowserError> {
        self.isolated_world_contexts.lock().clear();
        self.send_raw_internal("Page.reload", json!({ "ignoreCache": ignore_cache }))
            .await
    }

    async fn host_get_navigation_history(&self) -> Result<Value, BotBrowserError> {
        self.send_raw_internal("Page.getNavigationHistory", json!({}))
            .await
    }

    async fn host_navigate_to_history_entry(&self, entry_id: i64) -> Result<Value, BotBrowserError> {
        self.isolated_world_contexts.lock().clear();
        self.send_raw_internal("Page.navigateToHistoryEntry", json!({ "entryId": entry_id }))
            .await
    }

    async fn host_set_viewport(
        &self,
        width: u32,
        height: u32,
        device_scale_factor: f64,
    ) -> Result<(), BotBrowserError> {
        self.send_raw_internal(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": width,
                "height": height,
                "deviceScaleFactor": device_scale_factor,
                "mobile": false
            }),
        )
        .await
        .map(|_| ())
    }

    async fn host_configure_desktop_locale(
        &self,
        width: u32,
        height: u32,
        locale: &str,
    ) -> Result<(), BotBrowserError> {
        let setup = SavedDesktopSetup {
            width,
            height,
            locale: locale.to_string(),
        };
        *self.saved_desktop_setup.lock() = Some(setup.clone());
        let handle = self.get_or_connect_handle().await?;
        let timeout = self.command_timeout;
        self.apply_desktop_setup_on_handle(&handle, &setup, timeout)
            .await;
        Ok(())
    }

    async fn host_apply_fingerprint_profile(
        &self,
        spec: &browser_policy::FingerprintProfileSpec,
    ) -> Result<(), BotBrowserError> {
        *self.saved_fingerprint_profile.lock() = Some(spec.clone());
        let handle = self.get_or_connect_handle().await?;
        let timeout = self.command_timeout;
        self.apply_fingerprint_profile_on_handle(&handle, spec, timeout)
            .await;
        Ok(())
    }

    async fn host_eval_in_isolated_world(
        &self,
        world_name: &str,
        expression: &str,
    ) -> Result<Value, BotBrowserError> {
        if let Some(dialog) = self.observer_events.lock().active_dialog.clone() {
            return Err(BotBrowserError::DialogBlocked {
                dialog_type: dialog.dialog_type,
                message: dialog.message,
            });
        }
        let frame_tree = self.send_raw_internal("Page.getFrameTree", json!({})).await?;
        let frame_id = frame_tree
            .get("frameTree")
            .and_then(|ft| ft.get("frame"))
            .and_then(|f| f.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                BotBrowserError::Cdp(
                    "Page.getFrameTree missing main frame.id for isolated observer world"
                        .to_string(),
                )
            })?
            .to_string();

        let cache_key = (frame_id.clone(), world_name.to_string());
        let cached_ctx = self.isolated_world_contexts.lock().get(&cache_key).copied();
        if let Some(ctx_id) = cached_ctx {
            match self
                .send_raw_internal(
                    "Runtime.evaluate",
                    json!({
                        "expression": expression,
                        "contextId": ctx_id,
                        "returnByValue": true
                    }),
                )
                .await
            {
                Ok(val) => return Ok(val),
                Err(err) if is_stale_isolated_context_error(&err) => {
                    self.isolated_world_contexts.lock().remove(&cache_key);
                }
                Err(err) => return Err(err),
            }
        }

        let created = self
            .send_raw_internal(
                "Page.createIsolatedWorld",
                json!({
                    "frameId": frame_id,
                    "worldName": world_name,
                    "grantUniveralAccess": false
                }),
            )
            .await?;
        let context_id = created
            .get("executionContextId")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                BotBrowserError::Cdp(
                    "Page.createIsolatedWorld missing executionContextId".to_string(),
                )
            })?;
        self.isolated_world_contexts
            .lock()
            .insert(cache_key.clone(), context_id);
        let res = self
            .send_raw_internal(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "contextId": context_id,
                    "returnByValue": true
                }),
            )
            .await;
        if let Err(ref err) = res {
            if is_stale_isolated_context_error(err) {
                self.isolated_world_contexts.lock().remove(&cache_key);
            }
        }
        res
    }

    fn host_observer_events_since(
        &self,
        since_seq: u64,
        limit: usize,
    ) -> Vec<BrowserTransientEvent> {
        self.observer_events.lock().events_since(since_seq, limit)
    }

    fn inflight_network_count(&self) -> usize {
        self.observer_events.lock().inflight_network_count()
    }

    fn last_network_activity_ms(&self) -> i64 {
        self.observer_events.lock().last_network_activity_ms()
    }

    async fn host_get_cookies(&self) -> Result<Vec<Value>, BotBrowserError> {
        let res = match self.send_raw_internal("Network.getCookies", json!({})).await {
            Ok(v) => v,
            Err(BotBrowserError::Cdp(_)) => {
                self.send_raw_internal("Storage.getCookies", json!({}))
                    .await?
            }
            Err(e) => return Err(e),
        };
        Ok(res
            .get("cookies")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default())
    }

    async fn host_set_cookies(&self, cookies: &[Value]) -> Result<usize, BotBrowserError> {
        if cookies.is_empty() {
            return Ok(0);
        }
        match self
            .send_raw_internal("Network.setCookies", json!({ "cookies": cookies }))
            .await
        {
            Ok(_) => Ok(cookies.len()),
            Err(BotBrowserError::Cdp(_)) => {
                if self
                    .send_raw_internal("Storage.setCookies", json!({ "cookies": cookies }))
                    .await
                    .is_ok()
                {
                    return Ok(cookies.len());
                }
                let mut count = 0usize;
                for cookie in cookies {
                    let res = self
                        .send_raw_internal("Network.setCookie", cookie.clone())
                        .await?;
                    if res.get("success").and_then(|v| v.as_bool()) == Some(false) {
                        return Err(BotBrowserError::Cdp(
                            "Network.setCookie rejected cookie".to_string(),
                        ));
                    }
                    count += 1;
                }
                Ok(count)
            }
            Err(e) => Err(e),
        }
    }

    async fn host_close(&self) -> Result<(), BotBrowserError> {
        let _ = self.send_raw_internal("Browser.close", json!({})).await;
        *self.ws_conn.lock().await = None;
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
        let file_strings = verify_physical_upload_files(verified_paths)?;
        self.send_raw_in_session_internal(
            "DOM.setFileInputFiles",
            json!({
                "backendNodeId": backend_node_id,
                "files": file_strings,
            }),
            session_id,
        )
        .await
    }

    async fn host_drop_files_sandboxed(
        &self,
        x: f64,
        y: f64,
        verified_paths: &[PathBuf],
    ) -> Result<(), BotBrowserError> {
        validate_finite_coords(x, y, "host_drop_files_sandboxed")?;
        let file_strings = verify_physical_upload_files(verified_paths)?;
        let drag_data = json!({
            "items": [],
            "files": file_strings,
            "dragOperationsMask": 1
        });
        for drag_type in ["dragEnter", "dragOver", "drop"] {
            self.send_raw_internal(
                "Input.dispatchDragEvent",
                json!({
                    "type": drag_type,
                    "x": x,
                    "y": y,
                    "data": drag_data
                }),
            )
            .await?;
        }
        Ok(())
    }

    async fn configure_sandbox_download_dir(
        &self,
        downloads_dir: &Path,
    ) -> Result<(), BotBrowserError> {
        let dir_str = downloads_dir.to_str().ok_or_else(|| {
            BotBrowserError::Sandbox("sandbox downloads_dir contains invalid UTF-8".to_string())
        })?;
        let verified = browser_policy::verify_local_path(dir_str).map_err(|err| {
            BotBrowserError::Sandbox(format!(
                "sandbox downloads_dir '{}' failed verification: {err:?}",
                downloads_dir.display()
            ))
        })?;
        if !verified.is_dir {
            return Err(BotBrowserError::Sandbox(format!(
                "sandbox downloads_dir '{}' is not a directory",
                downloads_dir.display()
            )));
        }
        *self.saved_download_dir.lock() = Some(verified.path.clone());
        let _ = self
            .send_raw_internal(
                "Browser.setDownloadBehavior",
                json!({
                    "behavior": "allowAndName",
                    "downloadPath": verified.path,
                    "eventsEnabled": true
                }),
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
enum CdpFrameParse {
    Matched(Value),
    EventOrOther,
    Malformed(String),
}

#[cfg(test)]
fn parse_cdp_response_frame(
    raw: &[u8],
    expected_id: u64,
    method: &str,
    observer_events: Option<&parking_lot::Mutex<HostCdpObserverBuffer>>,
) -> Result<CdpFrameParse, BotBrowserError> {
    if raw.len() > MAX_CDP_WS_MESSAGE_BYTES {
        return Err(BotBrowserError::Cdp(format!(
            "CDP response frame for '{method}' exceeded {MAX_CDP_WS_MESSAGE_BYTES} byte limit ({} bytes)",
            raw.len()
        )));
    }
    let msg = match serde_json::from_slice::<Value>(raw) {
        Ok(val) => val,
        Err(err) => return Ok(CdpFrameParse::Malformed(err.to_string())),
    };
    if !msg.is_object() {
        return Ok(CdpFrameParse::Malformed(
            "expected JSON object CDP message".to_string(),
        ));
    }
    if msg.get("id").and_then(|v| v.as_u64()) != Some(expected_id) {
        if msg.get("id").is_none() && msg.get("method").is_some() {
            if let Some(buf) = observer_events {
                let _ = buf.lock().ingest_cdp_event(&msg);
            }
        }
        return Ok(CdpFrameParse::EventOrOther);
    }
    if let Some(err) = msg.get("error").filter(|v| !v.is_null()) {
        return Err(BotBrowserError::Cdp(format!(
            "CDP error in '{method}': {err}"
        )));
    }
    Ok(CdpFrameParse::Matched(
        msg.get("result").cloned().unwrap_or_else(|| json!({})),
    ))
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LoginFormSelectors {
    pub username_selector: String,
    pub password_selector: String,
    pub totp_selector: Option<String>,
    pub submit_selector: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FillSubmitResult {
    pub origin: String,
    pub submitted: bool,
    pub used_totp: bool,
}

struct AtomicFillGuard<'a> {
    flag: &'a AtomicBool,
}

impl<'a> AtomicFillGuard<'a> {
    fn new(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self { flag }
    }
}

impl Drop for AtomicFillGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

pub struct CdpBridge {
    transport: Arc<dyn CdpTransport>,
    secret_fill_lock: Arc<RwLock<()>>,
    atomic_fill_active: Arc<AtomicBool>,
    last_activity_ms: std::sync::atomic::AtomicI64,
    last_frame_documents: parking_lot::Mutex<HashMap<String, String>>,
    allow_offline_dns: AtomicBool,
}

impl CdpBridge {
    pub fn new(transport: Arc<dyn CdpTransport>) -> Self {
        Self {
            transport,
            secret_fill_lock: Arc::new(RwLock::new(())),
            atomic_fill_active: Arc::new(AtomicBool::new(false)),
            last_activity_ms: std::sync::atomic::AtomicI64::new(
                chrono::Utc::now().timestamp_millis(),
            ),
            last_frame_documents: parking_lot::Mutex::new(HashMap::new()),
            allow_offline_dns: AtomicBool::new(false),
        }
    }

    /// Per-instance offline DNS bypass for local mock WebSocket tests (production defaults to `false`).
    pub fn set_allow_offline_dns(&self, allow: bool) {
        self.allow_offline_dns.store(allow, Ordering::Release);
    }

    pub fn allow_offline_dns(&self) -> bool {
        self.allow_offline_dns.load(Ordering::Acquire)
            || crate::backend::is_allow_offline_dns_resolution()
    }

    pub fn transport(&self) -> &Arc<dyn CdpTransport> {
        &self.transport
    }

    /// Returns the most recent `frame_id -> document_id` (`loader:<loaderId>|<url>`) map
    /// extracted from browser-process `Page.getFrameTree` for `PageRefRegistry` invalidation.
    pub fn last_frame_documents(&self) -> HashMap<String, String> {
        self.last_frame_documents.lock().clone()
    }

    /// Returns the currently active blocking JavaScript dialog, if any.
    pub fn active_js_dialog(&self) -> Option<JsDialogState> {
        self.transport.active_js_dialog()
    }

    /// Drains and returns recently observed popup / newly opened child page target events.
    pub fn take_recent_popups(&self) -> Vec<PopupEvent> {
        self.transport.take_recent_popups()
    }

    /// Drains and returns recently intercepted `Page.fileChooserOpened` events.
    pub fn take_recent_file_choosers(&self) -> Vec<FileChooserEvent> {
        self.transport.take_recent_file_choosers()
    }

    /// Returns recently observed CDP download lifecycle events.
    pub fn recent_download_events(&self) -> Vec<CdpDownloadEvent> {
        self.transport.recent_download_events()
    }

    /// Returns attached web OOPIF iframe sessions as `(frame_id, session_id)` pairs.
    pub fn list_oopif_sessions(&self) -> Vec<(String, String)> {
        self.transport.list_oopif_sessions()
    }

    pub fn touch_activity(&self) {
        self.last_activity_ms
            .store(chrono::Utc::now().timestamp_millis(), Ordering::Release);
    }

    pub fn last_activity_ms(&self) -> i64 {
        self.last_activity_ms.load(Ordering::Acquire)
    }

    pub fn is_atomic_fill_active(&self) -> bool {
        self.atomic_fill_active.load(Ordering::Acquire)
    }

    fn acquire_public_guard(
        &self,
    ) -> Result<tokio::sync::RwLockReadGuard<'_, ()>, BotBrowserError> {
        self.touch_activity();
        if self.atomic_fill_active.load(Ordering::Acquire) {
            return Err(BotBrowserError::SessionLockedForSecretFill);
        }
        self.secret_fill_lock
            .try_read()
            .map_err(|_| BotBrowserError::SessionLockedForSecretFill)
    }

    /// Navigates via the host-controlled navigation channel after enforcing
    /// [`crate::backend::validate_and_canonicalize_navigation_url`] (blocking SSRF, private/IMDS,
    /// loopback, obfuscated/fullwidth hosts, extensions, and embedded credentials) and post-redirect
    /// authoritative main-frame URL verification, transmitting only the canonicalized ASCII URL.
    pub async fn navigate(&self, url: &str) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.navigate_and_verify_policy(url, None, &[]).await
    }

    /// Navigates via the host-controlled navigation channel under an explicit
    /// [`browser_policy::OriginPolicyConfig`] and session allowlist, enforcing both pre-navigation
    /// policy/DNS checks and post-redirect authoritative main-frame URL verification.
    pub async fn navigate_with_policy(
        &self,
        url: &str,
        policy: &browser_policy::OriginPolicyConfig,
        session_allows: &[String],
    ) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.navigate_and_verify_policy(url, Some(policy), session_allows)
            .await
    }

    async fn navigate_and_verify_policy(
        &self,
        url: &str,
        policy: Option<&browser_policy::OriginPolicyConfig>,
        session_allows: &[String],
    ) -> Result<Value, BotBrowserError> {
        let (canonical_url, _) =
            crate::backend::validate_and_canonicalize_navigation_url(url, policy, session_allows)?;
        let is_real = self.transport.is_real_browser_transport();
        if is_real && !canonical_url.eq_ignore_ascii_case("about:blank") {
            crate::backend::validate_navigation_dns_ips_with_offline_opt_in(
                &canonical_url,
                policy,
                self.allow_offline_dns(),
            )
            .await?;
        }

        let res = self.navigate_canonical_unchecked(&canonical_url).await?;
        if canonical_url.eq_ignore_ascii_case("about:blank") {
            return Ok(res);
        }

        // Re-verify the post-redirect authoritative main-frame URL directly at `CdpBridge` so
        // callers invoking `CdpBridge::navigate` / `navigate_with_policy` directly cannot bypass
        // open-redirect or DNS-rebinding guards.
        let final_url_opt = match self.authoritative_main_frame_url_internal().await {
            Ok(final_url) => Some(final_url),
            Err(origin_err) => {
                if is_real {
                    let _ = self.navigate_canonical_unchecked("about:blank").await;
                    return Err(BotBrowserError::OriginDenied {
                        code: "authoritative_origin_unavailable".to_string(),
                        reason: format!(
                            "unable to verify authoritative main-frame URL after navigation: {origin_err}"
                        ),
                    });
                }
                res.get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            }
        };

        if let Some(final_url) = final_url_opt {
            let trimmed = final_url.trim();
            if trimmed.starts_with("chrome-error://") {
                return Err(BotBrowserError::Cdp(format!(
                    "navigation failed: landed on browser error page ({trimmed})"
                )));
            }
            if !trimmed.eq_ignore_ascii_case("about:blank") {
                let post_check: Result<(), BotBrowserError> = match crate::backend::validate_and_canonicalize_navigation_url(
                    trimmed,
                    policy,
                    session_allows,
                ) {
                    Ok((final_canon, _)) => {
                        if is_real {
                            crate::backend::validate_navigation_dns_ips_with_offline_opt_in(
                                &final_canon,
                                policy,
                                self.allow_offline_dns(),
                            )
                            .await
                        } else {
                            Ok(())
                        }
                    }
                    Err(err) => Err(err),
                };
                if let Err(err) = post_check {
                    let _ = self.navigate_canonical_unchecked("about:blank").await;
                    return Err(err);
                }
            }
        }

        Ok(res)
    }

    /// Safely resets the tab to `about:blank` (used on Fail-Closed redirect/policy blocks).
    pub async fn navigate_about_blank(&self) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.navigate_canonical_unchecked("about:blank").await
    }

    async fn navigate_canonical_unchecked(&self, canonical_url: &str) -> Result<Value, BotBrowserError> {
        let res = self.transport.host_navigate(canonical_url).await?;
        if let Some(err_text) = res
            .get("errorText")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let is_download = res
                .get("isDownload")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !(is_download && err_text == "net::ERR_ABORTED") {
                return Err(BotBrowserError::Cdp(format!(
                    "Page.navigate failed: {err_text}"
                )));
            }
        }
        Ok(res)
    }

    pub async fn reload_page(&self, ignore_cache: bool) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.transport.host_reload(ignore_cache).await
    }

    pub async fn get_navigation_history(&self) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.transport.host_get_navigation_history().await
    }

    pub async fn navigate_to_history_entry(&self, entry_id: i64) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.transport.host_navigate_to_history_entry(entry_id).await
    }

    pub async fn close_transport(&self) -> Result<(), BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.transport.host_close().await
    }

    /// Queries the browser-process authoritative main-frame URL via allowlisted `Page.getFrameTree`
    /// (never spoofable by webpage Main-World JS such as overriding `JSON.stringify`).
    ///
    /// - On real browser transports (`WsCdpTransport`, `CefEngineCdpTransport`), this is strictly
    ///   Fail-Closed: if neither `Page.getFrameTree` nor CEF host tab state supplies a non-empty
    ///   URL, an error is returned without falling back to webpage Main-World JS.
    /// - On lightweight in-memory test mock transports that do not implement `Page.getFrameTree`,
    ///   falls back to direct primitive evaluation (`String(window.location.href || "")`, without
    ///   `JSON.stringify`) and fails closed if no valid URL is returned.
    pub async fn authoritative_main_frame_url(&self) -> Result<String, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.authoritative_main_frame_url_internal().await
    }

    async fn authoritative_main_frame_url_internal(&self) -> Result<String, BotBrowserError> {
        if let Ok(frame_tree) = self
            .transport
            .send_command("Page.getFrameTree", json!({}))
            .await
        {
            if let Some(url) = extract_frame_tree_url(&frame_tree) {
                return Ok(url);
            }
        }

        if let Some((host, tab_id)) = self.transport.cef_surface_target() {
            if let Some(tab) = host.tab(tab_id) {
                let u = tab.url.trim();
                if !u.is_empty() {
                    return Ok(u.to_string());
                }
            }
        }

        if self.transport.is_real_browser_transport() {
            return Err(BotBrowserError::Cdp(
                "failed to obtain authoritative main-frame URL from browser process (Page.getFrameTree)"
                    .to_string(),
            ));
        }

        // In-memory test mocks that do not implement `Page.getFrameTree`: query primitive
        // `window.location.href` directly (avoiding spoofable `JSON.stringify`), then fallback
        // to legacy mock `page_origin/frame_origin` handler if needed; Fail-Closed on failure.
        if let Ok(res) = self
            .transport
            .send_command(
                "Runtime.evaluate",
                json!({
                    "expression": "String(window.location.href || '')",
                    "returnByValue": true
                }),
            )
            .await
        {
            if check_eval_exception(&res, "authoritative_main_frame_url").is_ok() {
                if let Some(raw_val) = extract_eval_value(&res).and_then(Value::as_str) {
                    if let Some(extracted) = extract_url_from_primitive_or_mock_json(raw_val) {
                        return Ok(extracted);
                    }
                }
            }
        }

        if let Ok(res) = self
            .transport
            .send_command(
                "Runtime.evaluate",
                json!({
                    "expression": "(() => ({ page_origin: String(window.location.origin || ''), frame_origin: null, href: String(window.location.href || '') }))()",
                    "returnByValue": true
                }),
            )
            .await
        {
            if let Ok(payload) = parse_eval_json::<InspectOriginPayload>(&res, "authoritative_origin_fallback") {
                let candidate = if !payload.href.trim().is_empty() {
                    payload.href.trim()
                } else {
                    payload.page_origin.trim()
                };
                if is_plausible_browser_url(candidate) {
                    return Ok(candidate.to_string());
                }
            }
        }

        Err(BotBrowserError::Cdp(
            "failed to obtain authoritative main-frame URL after navigation".to_string(),
        ))
    }

    pub async fn click_selector(&self, selector: &str) -> Result<Value, BotBrowserError> {
        let selector = validate_non_empty_selector(selector, "click_selector")?;
        let _guard = self.acquire_public_guard()?;
        self.click_selector_internal(selector).await
    }

    pub async fn click_coords(&self, x: f64, y: f64) -> Result<Value, BotBrowserError> {
        validate_finite_coords(x, y, "click_coords")?;
        let _guard = self.acquire_public_guard()?;
        self.dispatch_mouse_click(x, y).await
    }

    pub async fn hover_coords(&self, x: f64, y: f64) -> Result<Value, BotBrowserError> {
        validate_finite_coords(x, y, "hover_coords")?;
        let _guard = self.acquire_public_guard()?;
        self.transport
            .send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": x, "y": y, "button": "none" }),
            )
            .await
    }

    pub async fn insert_text(&self, text: &str) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.transport
            .send_command("Input.insertText", json!({ "text": text }))
            .await
    }

    pub async fn evaluate_script(&self, expression: &str) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.transport
            .send_command(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true }),
            )
            .await
    }

    /// Evaluates an observer snippet inside the dedicated isolated V8 world
    /// (`fabushi_isolated_observer`) so webpage main-world scripts cannot tamper with or spoof
    /// observer state.
    pub async fn evaluate_in_observer_world(
        &self,
        expression: &str,
    ) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.transport
            .host_eval_in_isolated_world(
                crate::observer::FABUSHI_OBSERVER_ISOLATED_WORLD_NAME,
                expression,
            )
            .await
    }

    /// Returns host-collected CDP `Network.*` / `Log.*` / `Runtime.exceptionThrown` transient
    /// events newer than `since_seq`.
    pub fn host_observer_events_since(
        &self,
        since_seq: u64,
        limit: usize,
    ) -> Vec<BrowserTransientEvent> {
        self.transport.host_observer_events_since(since_seq, limit)
    }

    /// Returns the number of currently in-flight network requests tracked by the host transport.
    pub fn inflight_network_count(&self) -> usize {
        self.transport.inflight_network_count()
    }

    /// Returns the Unix epoch millisecond timestamp of the latest host-tracked network event.
    pub fn last_network_activity_ms(&self) -> i64 {
        self.transport.last_network_activity_ms()
    }

    /// Accepts or dismisses a page-authored JavaScript dialog (`alert`, `confirm`, `prompt`) via
    /// allowlisted `Page.handleJavaScriptDialog`.
    pub async fn handle_js_dialog(
        &self,
        accept: bool,
        prompt_text: Option<&str>,
    ) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        let mut params = json!({ "accept": accept });
        if let (Some(text), Some(map)) = (prompt_text, params.as_object_mut()) {
            map.insert("promptText".to_string(), Value::String(text.to_string()));
        }
        self.transport
            .send_command("Page.handleJavaScriptDialog", params)
            .await
    }

    /// Dispatches a smooth multi-step mouse drag from `(from_x, from_y)` to `(to_x, to_y)` using
    /// allowlisted `Input.dispatchMouseEvent` calls.
    pub async fn drag_coords(
        &self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
    ) -> Result<(), BotBrowserError> {
        validate_finite_coords(from_x, from_y, "drag_coords.from")?;
        validate_finite_coords(to_x, to_y, "drag_coords.to")?;
        let _guard = self.acquire_public_guard()?;
        self.transport
            .send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": from_x, "y": from_y, "button": "none", "buttons": 0 }),
            )
            .await?;
        self.transport
            .send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mousePressed", "x": from_x, "y": from_y, "button": "left", "buttons": 1, "clickCount": 1 }),
            )
            .await?;
        let steps: usize = 6;
        for step in 1..=steps {
            let t = (step as f64) / (steps as f64);
            let x = from_x + (to_x - from_x) * t;
            let y = from_y + (to_y - from_y) * t;
            self.transport
                .send_command(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseMoved", "x": x, "y": y, "button": "left", "buttons": 1 }),
                )
                .await?;
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
        self.transport
            .send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseReleased", "x": to_x, "y": to_y, "button": "left", "buttons": 0, "clickCount": 1 }),
            )
            .await?;
        Ok(())
    }

    /// Sends `Page.stopLoading` and immediately probes `Page.getFrameTree` to distinguish a
    /// stopped pending navigation from an unresponsive renderer.
    pub async fn stop_loading_and_probe(
        &self,
        previous_url: Option<&str>,
    ) -> Result<crate::types::NavigationRecoveryReport, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        let stopped = tokio::time::timeout(
            Duration::from_secs(1),
            self.transport.send_command("Page.stopLoading", json!({})),
        )
        .await
        .is_ok_and(|res| res.is_ok());

        let probe_res = tokio::time::timeout(
            Duration::from_millis(500),
            self.transport.send_command("Page.getFrameTree", json!({})),
        )
        .await;
        let current_url = match probe_res {
            Ok(Ok(ft)) => extract_frame_tree_url(&ft).unwrap_or_default(),
            Ok(Err(_)) | Err(_) => {
                if self.transport.is_real_browser_transport() {
                    return Err(BotBrowserError::Cdp(
                        "Page remained unresponsive to Page.getFrameTree after Page.stopLoading"
                            .to_string(),
                    ));
                }
                self.authoritative_main_frame_url_internal()
                    .await
                    .unwrap_or_default()
            }
        };
        let committed = match previous_url.map(str::trim).filter(|s| !s.is_empty()) {
            Some(prev) => !current_url.is_empty() && current_url != prev,
            None => !current_url.is_empty() && !current_url.eq_ignore_ascii_case("about:blank"),
        };
        Ok(crate::types::NavigationRecoveryReport {
            committed,
            stopped,
            current_url,
        })
    }

    /// Safety guard enabling/disabling `Page.setInterceptFileChooserDialog` (`{ enabled: bool }`)
    /// so unexpected native OS file dialogs never stall autonomous tabs.
    pub async fn intercept_unexpected_file_chooser(
        &self,
        enabled: bool,
    ) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.transport
            .send_command(
                "Page.setInterceptFileChooserDialog",
                json!({ "enabled": enabled }),
            )
            .await
    }

    pub async fn send_cdp_raw(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        validate_cdp_command(method, &params)?;
        self.transport.send_command(method, params).await
    }

    pub async fn send_guarded_command(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, BotBrowserError> {
        self.send_cdp_raw(method, params).await
    }

    /// Sends a policy-validated CDP command targeting an optional flattened OOPIF `session_id`.
    pub async fn send_guarded_command_in_session(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        validate_cdp_command(method, &params)?;
        self.transport
            .send_command_in_session(method, params, session_id)
            .await
    }

    /// Dispatches one or more mouse clicks at `(x, y)` honoring [`ClickOptions`] (left/right
    /// button, `click_count` up to 3, optional hold delay; strictly bans middle-click paste).
    pub async fn click_coords_with_options(
        &self,
        x: f64,
        y: f64,
        options: &ClickOptions,
    ) -> Result<Value, BotBrowserError> {
        validate_finite_coords(x, y, "click_coords_with_options")?;
        if options.button == PointerButton::Middle {
            return Err(BotBrowserError::PermissionDenied(
                "DevTools method 'Input.dispatchMouseEvent' does not permit middle-click paste."
                    .to_string(),
            ));
        }
        let _guard = self.acquire_public_guard()?;
        let btn = match options.button {
            PointerButton::Right => PointerButton::Right,
            _ => PointerButton::Left,
        };
        let clicks = options.click_count.clamp(1, 3);
        let delay = Duration::from_millis(if options.delay_ms > 0 {
            options.delay_ms.min(5_000)
        } else {
            25
        });

        self.transport
            .send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": x, "y": y, "button": "none", "buttons": 0 }),
            )
            .await?;

        let mut last_res = json!({});
        for count in 1..=clicks {
            self.transport
                .send_command(
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": "mousePressed",
                        "x": x,
                        "y": y,
                        "button": btn.as_cdp_str(),
                        "buttons": btn.as_cdp_buttons_mask(),
                        "clickCount": count
                    }),
                )
                .await?;
            tokio::time::sleep(delay).await;
            last_res = self
                .transport
                .send_command(
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": "mouseReleased",
                        "x": x,
                        "y": y,
                        "button": btn.as_cdp_str(),
                        "buttons": 0,
                        "clickCount": count
                    }),
                )
                .await?;
        }
        Ok(last_res)
    }

    /// Private/controlled file upload directly targeting a known `backendNodeId` (and optional
    /// OOPIF `session_id`), validating that the node is an `<input type="file">` and enforcing
    /// physical containment inside `sandbox.uploads_dir()` without ever using `pierce: true`.
    pub async fn upload_sandboxed_files_by_backend_node(
        &self,
        sandbox: &SessionSandbox,
        backend_node_id: i64,
        verified_paths: &[PathBuf],
        session_id: Option<&str>,
    ) -> Result<Value, BotBrowserError> {
        if backend_node_id <= 0 {
            return Err(BotBrowserError::Cdp(format!(
                "invalid backend_node_id ({backend_node_id}) for sandboxed file upload"
            )));
        }
        let _guard = self.acquire_public_guard()?;
        let canonical_paths = verify_sandboxed_upload_paths(sandbox, verified_paths)?;

        if let Ok(described) = self
            .transport
            .send_command_in_session(
                "DOM.describeNode",
                json!({ "backendNodeId": backend_node_id }),
                session_id,
            )
            .await
        {
            let node_obj = described.get("node").unwrap_or(&described);
            if let Some(node_name) = node_obj.get("nodeName").and_then(Value::as_str) {
                if !node_name.eq_ignore_ascii_case("INPUT") {
                    return Err(BotBrowserError::PermissionDenied(format!(
                        "upload target backendNodeId={backend_node_id} is <{node_name}>, expected <input type=\"file\">"
                    )));
                }
            }
            if let Some(typ) = extract_dom_attribute(node_obj, "type") {
                if !typ.eq_ignore_ascii_case("file") {
                    return Err(BotBrowserError::PermissionDenied(format!(
                        "upload target backendNodeId={backend_node_id} has input type '{typ}', expected 'file'"
                    )));
                }
            }
        }

        self.transport
            .set_file_input_files_sandboxed_in_session(
                backend_node_id,
                &canonical_paths,
                session_id,
            )
            .await
    }

    /// Host-controlled sandboxed drag-and-drop file upload to `(x, y)` enforcing physical
    /// containment inside `sandbox.uploads_dir()`.
    pub async fn host_drop_files_sandboxed(
        &self,
        sandbox: &SessionSandbox,
        x: f64,
        y: f64,
        verified_paths: &[PathBuf],
    ) -> Result<(), BotBrowserError> {
        validate_finite_coords(x, y, "host_drop_files_sandboxed")?;
        let _guard = self.acquire_public_guard()?;
        let canonical_paths = verify_sandboxed_upload_paths(sandbox, verified_paths)?;
        self.transport
            .host_drop_files_sandboxed(x, y, &canonical_paths)
            .await
    }

    /// Private/controlled file upload channel that strictly enforces physical containment inside
    /// `sandbox.uploads_dir()` (Fail-Closed) and resolves the target `<input type="file">` via
    /// allowlisted `DOM` calls.
    pub async fn upload_sandboxed_files(
        &self,
        sandbox: &SessionSandbox,
        css_selector: &str,
        verified_paths: &[PathBuf],
    ) -> Result<Value, BotBrowserError> {
        let css_selector = validate_non_empty_selector(css_selector, "upload_sandboxed_files")?;
        let _guard = self.acquire_public_guard()?;
        let canonical_paths = verify_sandboxed_upload_paths(sandbox, verified_paths)?;

        let doc = self
            .transport
            .send_command("DOM.getDocument", json!({ "depth": 1 }))
            .await?;
        let root_node_id = doc
            .get("root")
            .and_then(|r| r.get("nodeId"))
            .and_then(Value::as_i64)
            .filter(|&id| id >= 0)
            .ok_or_else(|| {
                BotBrowserError::Cdp("DOM.getDocument missing root.nodeId for upload".to_string())
            })?;

        let queried = self
            .transport
            .send_command(
                "DOM.querySelector",
                json!({ "nodeId": root_node_id, "selector": css_selector }),
            )
            .await?;
        let node_id = queried
            .get("nodeId")
            .and_then(Value::as_i64)
            .filter(|&id| id > 0)
            .ok_or_else(|| {
                BotBrowserError::LocatorNotFound(format!(
                    "file input selector not found: '{css_selector}'"
                ))
            })?;

        let described = self
            .transport
            .send_command("DOM.describeNode", json!({ "nodeId": node_id }))
            .await?;
        let node_obj = described.get("node").unwrap_or(&described);
        if let Some(node_name) = node_obj.get("nodeName").and_then(Value::as_str) {
            if !node_name.eq_ignore_ascii_case("INPUT") {
                tracing::warn!(
                    phase = "sandboxed_upload",
                    node_name,
                    "refused sandboxed file upload onto non-INPUT element"
                );
                return Err(BotBrowserError::PermissionDenied(format!(
                    "upload target '{css_selector}' is <{node_name}>, expected <input type=\"file\">"
                )));
            }
        }
        if let Some(typ) = extract_dom_attribute(node_obj, "type") {
            if !typ.eq_ignore_ascii_case("file") {
                tracing::warn!(
                    phase = "sandboxed_upload",
                    input_type = typ,
                    "refused sandboxed file upload onto non-file input element"
                );
                return Err(BotBrowserError::PermissionDenied(format!(
                    "upload target '{css_selector}' has input type '{typ}', expected 'file'"
                )));
            }
        }
        let backend_node_id = node_obj
            .get("backendNodeId")
            .and_then(Value::as_i64)
            .filter(|&id| id > 0)
            .ok_or_else(|| {
                BotBrowserError::Cdp(format!(
                    "DOM.describeNode missing backendNodeId for upload selector '{css_selector}'"
                ))
            })?;

        self.transport
            .set_file_input_files_sandboxed(backend_node_id, &canonical_paths)
            .await
    }

    /// Inspects live page DOM & iframe signals used by [`browser_policy::classify_protected_page`].
    ///
    /// Returns a native JS object via `returnByValue: true` (never relying on spoofable
    /// `window.JSON.stringify`) and overlays the browser-process authoritative URL/origin from
    /// `Page.getFrameTree` so a malicious page cannot hide its host/path from protection rules.
    pub async fn inspect_page_protection_signals(
        &self,
    ) -> Result<PageProtectionSignals, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        let auth_url_opt = self.authoritative_main_frame_url_internal().await.ok();
        let script = r####"(() => {
  const url = String(window.location.href || "");
  const origin = String(window.location.origin || "");
  const title = String(document.title || "");
  let hasPassword = false;
  let hasOtp = false;
  let hasCard = false;
  const iframeOrigins = [];
  const seenIframes = new Set();

  function isInputVisible(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.hidden || el.disabled) return false;
    if (typeof el.getAttribute === "function") {
      if (el.getAttribute("aria-hidden") === "true" || el.hasAttribute("inert")) return false;
    }
    if (typeof el.closest === "function") {
      try {
        if (el.closest('[hidden], [inert], [aria-hidden="true"]')) return false;
      } catch (_) {}
    }
    let isZeroOpacity = false;
    try {
      const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
      if (win && typeof win.getComputedStyle === "function") {
        const style = win.getComputedStyle(el);
        if (style) {
          if (style.display === "none" || style.visibility === "hidden" || style.visibility === "collapse") {
            return false;
          }
          if (style.opacity === "0") {
            isZeroOpacity = true;
          }
        }
      }
    } catch (_) {}
    if (isZeroOpacity && typeof el.tabIndex === "number" && el.tabIndex < 0) {
      return false;
    }
    try {
      if (typeof el.getBoundingClientRect === "function") {
        const rect = el.getBoundingClientRect();
        if (rect && rect.width <= 1 && rect.height <= 1) return false;
        const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
        const scrollX = (win && typeof win.scrollX === "number") ? win.scrollX : 0;
        if (rect && scrollX === 0 && rect.right < -500) return false;
      }
    } catch (_) {}
    return true;
  }

  function inspectDoc(doc, depth) {
    if (!doc || depth > 3) return;
    let inputs = [];
    try { inputs = Array.from(doc.querySelectorAll("input, textarea")); } catch (_) {}
    for (const el of inputs) {
      const t = String((typeof el.getAttribute === "function" ? el.getAttribute("type") : "") || el.type || "").toLowerCase();
      if (t === "hidden") continue;
      if (!isInputVisible(el)) continue;
      const ac = String((typeof el.getAttribute === "function" ? el.getAttribute("autocomplete") : "") || "").toLowerCase();
      const nm = String((typeof el.getAttribute === "function" ? el.getAttribute("name") : "") || "").toLowerCase();
      const id = String((typeof el.getAttribute === "function" ? el.getAttribute("id") : "") || "").toLowerCase();
      const aria = String((typeof el.getAttribute === "function" ? el.getAttribute("aria-label") : "") || "").toLowerCase();
      const ph = String((typeof el.getAttribute === "function" ? el.getAttribute("placeholder") : "") || "").toLowerCase();
      const hay = [ac, nm, id, aria, ph].join(" ");
      if (t === "password" || ac.includes("password") || /\b(password|passwd|passcode)\b/.test(hay)) {
        hasPassword = true;
      }
      if (ac === "one-time-code" || hay.includes("one-time-code") || hay.includes("totp") || hay.includes("2fa") || hay.includes("mfa") || /(?:^|[^a-z0-9])otp(?:[^a-z0-9]|$)/.test(hay)) {
        hasOtp = true;
      }
      if (
        ac.includes("cc-number") || ac.includes("cc-csc") || ac.includes("cc-exp") ||
        hay.includes("cardnumber") || hay.includes("card-number") || hay.includes("card_number") ||
        hay.includes("credit-card") || hay.includes("credit_card") || hay.includes("creditcard") ||
        /(?:^|[^a-z0-9])(cvv|cvc)(?:[^a-z0-9]|$)/.test(hay)
      ) {
        hasCard = true;
      }
    }
    let frames = [];
    try { frames = Array.from(doc.querySelectorAll("iframe")); } catch (_) {}
    for (const f of frames) {
      const rawSrc = String((typeof f.getAttribute === "function" ? f.getAttribute("src") : "") || f.src || "").trim();
      if (rawSrc && !rawSrc.startsWith("about:") && !rawSrc.startsWith("javascript:")) {
        try {
          const resolved = new URL(rawSrc, url);
          const tag = resolved.href.toLowerCase().includes("/recaptcha") ? resolved.href : resolved.origin;
          if (tag && tag !== "null" && !seenIframes.has(tag)) {
            seenIframes.add(tag);
            iframeOrigins.push(tag);
          }
        } catch (_) {}
      }
      try {
        if (f.contentDocument) inspectDoc(f.contentDocument, depth + 1);
      } catch (_) {}
    }
  }

  inspectDoc(document, 0);
  const body = document.body || document.documentElement;
  const visibleText = body ? String(body.innerText || body.textContent || "").replace(/\s+/g, " ").trim().slice(0, 4000) : "";
  return {
    url,
    origin,
    title,
    visible_text_excerpt: visibleText,
    has_password_input: hasPassword,
    has_otp_input: hasOtp,
    has_card_input: hasCard,
    iframe_origins: iframeOrigins
  };
})()"####;

        let res = self
            .transport
            .send_command(
                "Runtime.evaluate",
                json!({ "expression": script, "returnByValue": true }),
            )
            .await?;
        let mut signals: PageProtectionSignals =
            parse_eval_json(&res, "inspect_page_protection_signals")?;
        if let Some(auth_url) = auth_url_opt.filter(|u| !u.trim().is_empty()) {
            signals.url = auth_url.clone();
            if let Ok(norm) = NormalizedOrigin::parse(&auth_url) {
                signals.origin = norm.as_str().to_string();
            }
        } else if signals.origin.trim().is_empty() {
            if let Ok(norm) = NormalizedOrigin::parse(&signals.url) {
                signals.origin = norm.as_str().to_string();
            }
        }
        Ok(signals)
    }

    /// Dynamically resizes the active browser viewport via the host-controlled viewport channel
    /// so embedded panes reflow natively edge-to-edge without letterboxing.
    pub async fn set_viewport(
        &self,
        width: u32,
        height: u32,
        device_scale_factor: f64,
    ) -> Result<(), BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        let w = width.clamp(240, 4096);
        let h = height.clamp(200, 4096);
        let dpr = if device_scale_factor.is_finite() {
            device_scale_factor.clamp(1.0, 2.0)
        } else {
            1.0
        };
        self.transport.host_set_viewport(w, h, dpr).await
    }

    /// Best-effort desktop viewport, locale, Accept-Language, and observer setup.
    /// Safe against lightweight CDP servers (like mock transports) that ignore optional domains.
    pub async fn configure_desktop_viewport_and_locale(
        &self,
        width: u32,
        height: u32,
        locale: &str,
    ) {
        let _guard = match self.acquire_public_guard() {
            Ok(g) => g,
            Err(_) => return,
        };
        let _ = self
            .transport
            .host_configure_desktop_locale(width, height, locale)
            .await;
    }

    /// Applies a canonical [`browser_policy::FingerprintProfileSpec`] over the host-only CDP
    /// channel (internal CDP overrides + early-document V8 stealth JS on Chrome CDP fallback, or
    /// native `HostMsg::UpdateTabFingerprint` on CEF 156 tabs).
    pub async fn apply_fingerprint_profile(
        &self,
        spec: &browser_policy::FingerprintProfileSpec,
    ) -> Result<(), BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.transport.host_apply_fingerprint_profile(spec).await
    }

    /// Briefly waits for the current document to reach interactive/complete state and paint pending images.
    pub async fn wait_for_page_settled(&self, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            let state = {
                let Ok(_guard) = self.acquire_public_guard() else {
                    return;
                };
                self.transport
                    .send_command(
                        "Runtime.evaluate",
                        json!({
                            "expression": "(() => { const rs = document.readyState || ''; const imgs = Array.from(document.images || []); const pending = imgs.filter(i => i.src && !i.complete).length; return JSON.stringify({ rs, pending }); })()",
                            "returnByValue": true
                        }),
                    )
                    .await
            };
            if let Ok(val) = state {
                if let Some(raw) = val
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(|v| v.as_str())
                {
                    if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
                        let rs = parsed.get("rs").and_then(|v| v.as_str()).unwrap_or("");
                        let pending = parsed.get("pending").and_then(|v| v.as_u64()).unwrap_or(0);
                        if rs == "complete" && pending == 0 {
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            return;
                        }
                    }
                } else {
                    // Mock or minimal transport returned a non-JSON value; don't stall tests.
                    return;
                }
            } else {
                return;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    }

    pub async fn capture_screenshot_png(&self, full_page: bool) -> Result<Vec<u8>, BotBrowserError> {
        self.capture_screenshot_png_with_scale(full_page, true)
            .await
    }

    /// Captures a PNG screenshot, automatically scaling to 1:1 CSS pixels (`clip.scale = 1 / dpr`)
    /// on HiDPI real browser transports when `css_pixel_scale` is `true` so Vision LLMs get
    /// coordinates directly matching CSS pixels (with safe fallback if metrics evaluation fails
    /// or on mock transports).
    pub async fn capture_screenshot_png_with_scale(
        &self,
        full_page: bool,
        css_pixel_scale: bool,
    ) -> Result<Vec<u8>, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        let mut params = json!({
            "format": "png",
            "fromSurface": true,
            "captureBeyondViewport": full_page
        });

        if css_pixel_scale && self.transport.is_real_browser_transport() {
            let metrics_expr = "(() => ({ dpr: Number(window.devicePixelRatio || 1), width: Number(window.innerWidth || 0), height: Number(window.innerHeight || 0), scroll_x: Number(window.scrollX || window.pageXOffset || 0), scroll_y: Number(window.scrollY || window.pageYOffset || 0), page_width: Number((document.documentElement && document.documentElement.scrollWidth) || 0), page_height: Number((document.documentElement && document.documentElement.scrollHeight) || 0) }))()";
            if let Ok(Ok(eval_res)) = tokio::time::timeout(
                Duration::from_millis(800),
                self.transport.send_command(
                    "Runtime.evaluate",
                    json!({ "expression": metrics_expr, "returnByValue": true }),
                ),
            )
            .await
            {
                if let Ok(metrics) =
                    parse_eval_json::<ScreenshotViewportMetrics>(&eval_res, "screenshot_metrics")
                {
                    if let Some(clip) = compute_css_pixel_screenshot_clip(&metrics, full_page) {
                        if let Some(map) = params.as_object_mut() {
                            map.insert("clip".to_string(), clip);
                        }
                    }
                }
            }
        }

        let res = self
            .transport
            .send_command("Page.captureScreenshot", params)
            .await?;
        decode_screenshot_png(&res)
    }

    pub async fn inspect_true_origin(
        &self,
        target_selector: Option<&str>,
    ) -> Result<(NormalizedOrigin, Option<NormalizedOrigin>, String), BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.inspect_true_origin_internal(target_selector).await
    }

    pub async fn capture_redacted_snapshot(
        &self,
        root_selector: Option<&str>,
    ) -> Result<BrowserSnapshot, BotBrowserError> {
        let opts = crate::snapshot_v2::SnapshotCaptureOptions {
            scope: crate::types::SnapshotScope::Viewport,
            root_selector: root_selector.map(ToString::to_string),
            include_stable_locators: true,
            include_compact_tree: true,
            include_ax_tree: self.transport.is_real_browser_transport(),
        };
        self.capture_redacted_snapshot_with_options(&opts).await
    }

    /// Captures a Snapshot v2 combining DOM extraction, isolated-world transient events,
    /// browser-process authoritative URL/origin, optional Hybrid `Accessibility.getFullAXTree`
    /// fusion (capturing cross-origin OOPIF & closed shadow nodes while preserving strict
    /// sensitive-field redaction), validated unique `stable_locator` hints, compacted semantic
    /// tree, and trailing viewport overflow fold hints.
    pub async fn capture_redacted_snapshot_with_options(
        &self,
        opts: &crate::snapshot_v2::SnapshotCaptureOptions,
    ) -> Result<BrowserSnapshot, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        let root_ref = match &opts.scope {
            crate::types::SnapshotScope::Subtree { root_ref } => Some(root_ref.as_str()),
            _ => None,
        };
        let viewport_only = matches!(opts.scope, crate::types::SnapshotScope::Viewport);
        let script = build_capture_snapshot_js_with_options(
            opts.root_selector.as_deref(),
            root_ref,
            viewport_only,
        )?;

        let res = self
            .transport
            .send_command(
                "Runtime.evaluate",
                json!({ "expression": script, "returnByValue": true }),
            )
            .await?;

        let mut raw: RawBrowserSnapshot = parse_eval_json(&res, "capture_redacted_snapshot")?;

        // Pull transient observer state from the dedicated isolated world (never webpage main
        // world) and merge host-collected CDP Network/Log/Exception events before redaction.
        let mut seen_events: HashSet<(String, String)> = raw
            .transient_events
            .iter()
            .map(|e| (e.kind.clone(), e.text.clone()))
            .collect();
        let mut seen_errors: HashSet<String> = raw.inline_errors.iter().cloned().collect();

        let obs_script = crate::observer::build_read_observer_snapshot_js(20_000, 12);
        if let Ok(obs_res) = self
            .transport
            .host_eval_in_isolated_world(
                crate::observer::FABUSHI_OBSERVER_ISOLATED_WORLD_NAME,
                &obs_script,
            )
            .await
        {
            if let Ok(obs_payload) =
                parse_eval_json::<IsolatedObserverSnapshotPayload>(&obs_res, "isolated_observer")
            {
                raw.observer_seq = raw.observer_seq.max(obs_payload.observer_seq);
                for ev in obs_payload.transient_events {
                    if seen_events.insert((ev.kind.clone(), ev.text.clone())) {
                        raw.transient_events.push(ev);
                    }
                }
                for err in obs_payload.inline_errors {
                    if seen_errors.insert(err.clone()) {
                        raw.inline_errors.push(err);
                    }
                }
            }
        }
        for host_ev in self.transport.host_observer_events_since(0, 12) {
            raw.observer_seq = raw.observer_seq.max(host_ev.seq);
            if seen_events.insert((host_ev.kind.clone(), host_ev.text.clone())) {
                raw.transient_events.push(host_ev);
            }
        }

        // Overlay browser-process authoritative main-frame URL/origin and capture main frame_id
        // plus real CDP `loaderId`-keyed document identities for stale-ref invalidation.
        let mut default_frame_id: Option<String> = None;
        let mut child_frame_ids: Vec<String> = Vec::new();
        if let Ok(frame_tree) = self
            .transport
            .send_command("Page.getFrameTree", json!({}))
            .await
        {
            if let Some(idx) = extract_frame_tree_index(&frame_tree) {
                let frame_docs = idx.frame_documents();
                if !frame_docs.is_empty() {
                    *self.last_frame_documents.lock() = frame_docs;
                }
                if !idx.main_frame_id.is_empty() {
                    default_frame_id = Some(idx.main_frame_id.clone());
                }
                for child in idx.child_frames() {
                    let curl = child.url.trim();
                    let is_ext_or_devtools = (!curl.is_empty()
                        && (browser_policy::extension_origin(curl)
                            || curl.starts_with("devtools://")))
                        || child.security_origin.as_deref().is_some_and(|so| {
                            browser_policy::extension_origin(so) || so.starts_with("devtools://")
                        });
                    if !is_ext_or_devtools && !child.id.is_empty() {
                        child_frame_ids.push(child.id.clone());
                    }
                }
                let trimmed = idx.main_frame_url.trim();
                if !trimmed.is_empty() {
                    raw.url = trimmed.to_string();
                    if trimmed.eq_ignore_ascii_case("about:blank") {
                        raw.origin = "about:blank".to_string();
                    } else if let Ok(norm) = NormalizedOrigin::parse(trimmed) {
                        raw.origin = norm.as_str().to_string();
                    }
                }
            }
        } else if let Ok(auth_url) = self.authoritative_main_frame_url_internal().await {
            let trimmed = auth_url.trim();
            if !trimmed.is_empty() {
                raw.url = trimmed.to_string();
                if trimmed.eq_ignore_ascii_case("about:blank") {
                    raw.origin = "about:blank".to_string();
                } else if let Ok(norm) = NormalizedOrigin::parse(trimmed) {
                    raw.origin = norm.as_str().to_string();
                }
            }
        }

        let scroll_metrics = crate::snapshot_v2::ViewportScrollMetrics {
            viewport_height: raw
                .viewport
                .as_ref()
                .map_or(0.0, |v| v.height),
            scroll_y: raw.scroll_y,
            page_height: raw.page_height,
        };

        let mut snapshot = sanitize_snapshot(raw);
        if snapshot.active_dialog.is_none() {
            snapshot.active_dialog = self.transport.active_js_dialog().map(|d| d.summary());
        }
        snapshot.scope = opts.scope.clone();
        if snapshot.snapshot_rev == 0 {
            snapshot.snapshot_rev = 1;
        }
        if matches!(opts.scope, crate::types::SnapshotScope::Viewport) {
            snapshot.viewport_overflow_hint =
                crate::snapshot_v2::format_viewport_overflow_hint(&scroll_metrics);
        }

        let ax_nodes = if opts.include_ax_tree {
            let mut all_ax = match tokio::time::timeout(
                Duration::from_secs(2),
                self.transport
                    .send_command("Accessibility.getFullAXTree", json!({})),
            )
            .await
            {
                Ok(Ok(ax_res)) => crate::snapshot_v2::parse_cdp_ax_tree_for_session(
                    &ax_res,
                    default_frame_id.as_deref(),
                    None,
                ),
                _ => Vec::new(),
            };
            let mut fetched_frame_ids: HashSet<String> = HashSet::new();
            // Fetch Accessibility trees across all attached web OOPIF iframe sessions
            // (extension targets are already excluded by `list_oopif_sessions`).
            for (oopif_frame_id, oopif_session_id) in self.transport.list_oopif_sessions() {
                if let Ok(Ok(oopif_ax_res)) = tokio::time::timeout(
                    Duration::from_secs(2),
                    self.transport.send_command_in_session(
                        "Accessibility.getFullAXTree",
                        json!({}),
                        Some(&oopif_session_id),
                    ),
                )
                .await
                {
                    let oopif_nodes = crate::snapshot_v2::parse_cdp_ax_tree_for_session(
                        &oopif_ax_res,
                        Some(&oopif_frame_id),
                        Some(&oopif_session_id),
                    );
                    if !oopif_nodes.is_empty() {
                        fetched_frame_ids.insert(oopif_frame_id);
                        all_ax.extend(oopif_nodes);
                    }
                }
            }
            // Also fetch Accessibility trees for non-extension in-process child iframes reported
            // by `Page.getFrameTree` that were not already fetched via an attached OOPIF session.
            for child_fid in child_frame_ids {
                if fetched_frame_ids.contains(&child_fid) {
                    continue;
                }
                if let Ok(Ok(child_ax_res)) = tokio::time::timeout(
                    Duration::from_secs(2),
                    self.transport.send_command(
                        "Accessibility.getFullAXTree",
                        json!({ "frameId": child_fid }),
                    ),
                )
                .await
                {
                    let child_nodes = crate::snapshot_v2::parse_cdp_ax_tree_for_session(
                        &child_ax_res,
                        Some(&child_fid),
                        None,
                    );
                    if !child_nodes.is_empty() {
                        fetched_frame_ids.insert(child_fid);
                        all_ax.extend(child_nodes);
                    }
                }
            }
            all_ax
        } else {
            Vec::new()
        };

        crate::snapshot_v2::fuse_ax_tree_with_snapshot(
            &mut snapshot,
            &ax_nodes,
            default_frame_id.as_deref(),
            opts.include_stable_locators,
            opts.include_compact_tree,
        );

        Ok(snapshot)
    }

    pub async fn atomic_fill_and_submit(
        &self,
        expected_origin: &NormalizedOrigin,
        secret: &DecryptedSecret,
        totp_code: Option<&Zeroizing<String>>,
        selectors: &LoginFormSelectors,
    ) -> Result<FillSubmitResult, BotBrowserError> {
        let username_sel =
            validate_non_empty_selector(&selectors.username_selector, "atomic_fill_and_submit.username")?;
        let password_sel =
            validate_non_empty_selector(&selectors.password_selector, "atomic_fill_and_submit.password")?;

        let _write_guard = self.secret_fill_lock.write().await;
        let _active_guard = AtomicFillGuard::new(&self.atomic_fill_active);

        let (actual_page_origin, actual_frame_origin, _href) = self
            .inspect_true_origin_internal(Some(password_sel))
            .await?;

        if actual_page_origin != *expected_origin {
            tracing::warn!(
                phase = "atomic_fill_origin_check",
                expected_origin = %expected_origin.as_str(),
                actual_origin = %actual_page_origin.as_str(),
                "blocked atomic credential fill due to page origin mismatch"
            );
            return Err(BotBrowserError::OriginMismatch {
                expected: expected_origin.as_str().to_string(),
                actual: actual_page_origin.as_str().to_string(),
            });
        }

        if let Some(frame_origin) = actual_frame_origin {
            if frame_origin != *expected_origin {
                tracing::warn!(
                    phase = "atomic_fill_frame_origin_check",
                    expected_origin = %expected_origin.as_str(),
                    actual_frame_origin = %frame_origin.as_str(),
                    "blocked atomic credential fill due to cross-origin iframe mismatch"
                );
                return Err(BotBrowserError::FrameOriginMismatch {
                    expected: expected_origin.as_str().to_string(),
                    actual: frame_origin.as_str().to_string(),
                });
            }
        }

        self.fill_input_via_cdp(username_sel, secret.username.as_str())
            .await?;
        self.fill_input_via_cdp(password_sel, secret.password.as_str())
            .await?;

        let mut used_totp = false;
        if let (Some(totp), Some(totp_selector)) = (totp_code, selectors.totp_selector.as_deref()) {
            self.fill_input_via_cdp(totp_selector, totp.as_str())
                .await?;
            used_totp = true;
        }

        if let Some(submit_selector) = selectors.submit_selector.as_deref() {
            self.click_selector_internal(submit_selector).await?;
        } else {
            self.dispatch_enter_key().await?;
        }

        Ok(FillSubmitResult {
            origin: actual_page_origin.as_str().to_string(),
            submitted: true,
            used_totp,
        })
    }

    pub async fn capture_element_png(
        &self,
        selector: &str,
    ) -> Result<(Vec<u8>, ElementRect), BotBrowserError> {
        let selector = validate_non_empty_selector(selector, "capture_element_png")?;
        let _guard = self.acquire_public_guard()?;

        let sel_json = serde_json::to_string(selector)
            .map_err(|e| BotBrowserError::Cdp(format!("invalid selector: {e}")))?;
        let script = format!(
            r#"(() => {{
  function findInDoc(doc, ox, oy) {{
    let el = null;
    try {{ el = doc.querySelector({sel_json}); }} catch (_) {{}}
    if (el) {{
      const r0 = el.getBoundingClientRect();
      const vw = Number(window.innerWidth || 0);
      const vh = Number(window.innerHeight || 0);
      const outOfView = (r0.top < 0 || r0.bottom > vh || r0.left < 0 || r0.right > vw);
      if (outOfView && typeof el.scrollIntoView === "function") {{
        try {{ el.scrollIntoView({{ block: "nearest", inline: "nearest" }}); }} catch (_) {{}}
      }}
      const r = el.getBoundingClientRect();
      let imgReady = true;
      const imgs = el.tagName === "IMG" ? [el] : Array.from(el.querySelectorAll ? el.querySelectorAll("img") : []);
      for (const im of imgs) {{
        const src = String(im.getAttribute("src") || im.currentSrc || "").trim();
        if (src && (!im.complete || Number(im.naturalWidth || 0) === 0)) {{
          imgReady = false;
          break;
        }}
      }}
      return {{
        found: true,
        x: Number(r.x || 0) + ox,
        y: Number(r.y || 0) + oy,
        width: Number(r.width || 0),
        height: Number(r.height || 0),
        scroll_x: Number(window.scrollX || window.pageXOffset || 0),
        scroll_y: Number(window.scrollY || window.pageYOffset || 0),
        image_ready: imgReady,
        device_pixel_ratio: Number(window.devicePixelRatio || 1),
        viewport_width: Number(window.innerWidth || 0),
        viewport_height: Number(window.innerHeight || 0)
      }};
    }}
    const frames = Array.from(doc.querySelectorAll ? doc.querySelectorAll("iframe") : []);
    for (const f of frames) {{
      try {{
        const fdoc = f.contentDocument;
        if (!fdoc) continue;
        const fr = f.getBoundingClientRect();
        const nested = findInDoc(fdoc, ox + Number(fr.x || 0), oy + Number(fr.y || 0));
        if (nested && nested.found) return nested;
      }} catch (_) {{}}
    }}
    return {{ found: false }};
  }}
  return JSON.stringify(findInDoc(document, 0, 0));
}})()"#
        );

        let mut info = ElementBoundsPayload {
            found: false,
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            image_ready: true,
            device_pixel_ratio: 1.0,
            viewport_width: 0.0,
            viewport_height: 0.0,
        };
        for attempt in 0..6 {
            let eval_res = self
                .transport
                .send_command(
                    "Runtime.evaluate",
                    json!({ "expression": script, "returnByValue": true }),
                )
                .await?;
            info = parse_eval_json(&eval_res, "capture_element_png")?;
            if !info.found || info.width <= 0.0 || info.height <= 0.0 {
                return Err(BotBrowserError::Cdp(format!(
                    "element '{selector}' not found or has zero bounds"
                )));
            }
            if info.image_ready || attempt == 5 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        let dpr = if info.device_pixel_ratio.is_finite() && info.device_pixel_ratio > 0.0 {
            info.device_pixel_ratio
        } else {
            1.0
        };
        let rect = ElementRect {
            x: info.x,
            y: info.y,
            width: info.width,
            height: info.height,
            device_pixel_ratio: dpr,
        };
        let clip_x = (rect.x + info.scroll_x).max(0.0);
        let clip_y = (rect.y + info.scroll_y).max(0.0);

        let shot = self
            .transport
            .send_command(
                "Page.captureScreenshot",
                json!({
                    "format": "png",
                    "fromSurface": true,
                    "clip": {
                        "x": clip_x,
                        "y": clip_y,
                        "width": rect.width.max(1.0),
                        "height": rect.height.max(1.0),
                        "scale": 1
                    }
                }),
            )
            .await?;

        let raw_png = decode_screenshot_png(&shot)?;
        let cropped_png = crop_element_png_if_needed(
            raw_png,
            &rect,
            info.viewport_width,
            info.viewport_height,
        )?;
        Ok((cropped_png, rect))
    }

    pub async fn dispatch_element_relative_click(
        &self,
        rect: &ElementRect,
        point: NormalizedClickPoint,
    ) -> Result<(f64, f64), BotBrowserError> {
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
            || rect.width <= 0.0
            || rect.height <= 0.0
        {
            return Err(BotBrowserError::Cdp(format!(
                "dispatch_element_relative_click requires finite positive ElementRect bounds, got x={}, y={}, w={}, h={}",
                rect.x, rect.y, rect.width, rect.height
            )));
        }
        if !point.norm_x.is_finite() || !point.norm_y.is_finite() {
            return Err(BotBrowserError::Cdp(format!(
                "dispatch_element_relative_click requires finite normalized click coordinates in [0.0, 1.0], got ({}, {})",
                point.norm_x, point.norm_y
            )));
        }
        let _guard = self.acquire_public_guard()?;
        let clamped = point.clamped();
        let page_x = rect.x + rect.width * clamped.norm_x;
        let page_y = rect.y + rect.height * clamped.norm_y;
        self.dispatch_mouse_click(page_x, page_y).await?;
        Ok((page_x, page_y))
    }

    pub async fn get_cookies(&self) -> Result<Vec<Value>, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.transport.host_get_cookies().await
    }

    pub async fn set_cookies(&self, cookies: &[Value]) -> Result<usize, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.transport.host_set_cookies(cookies).await
    }

    pub async fn get_browser_cookies(
        &self,
        domain_filter: Option<&str>,
    ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        let raw = self.get_cookies().await?;
        let normalized_filter = domain_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|filter| {
                let norm = filter.trim_start_matches('.').to_ascii_lowercase();
                let dot = format!(".{norm}");
                (norm, dot)
            });
        let mut out = Vec::with_capacity(raw.len());
        for mut item in raw {
            let explicit_host_only = item
                .get("hostOnly")
                .or_else(|| item.get("host_only"))
                .and_then(Value::as_bool);
            let mut derived_from_url = false;
            if let Some(map) = item.as_object_mut() {
                let missing_domain = map
                    .get("domain")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_none_or(str::is_empty);
                if missing_domain {
                    if let Some(host) = map
                        .get("url")
                        .and_then(Value::as_str)
                        .and_then(|u| url::Url::parse(u).ok())
                        .and_then(|u| u.host_str().map(str::to_owned))
                    {
                        map.insert("domain".to_string(), Value::String(host));
                        derived_from_url = true;
                    }
                }
            }
            let Ok(mut cookie) = serde_json::from_value::<BrowserCookie>(item) else {
                continue;
            };
            // CDP `Network.Cookie` omits `hostOnly` and encodes host-only vs domain cookies
            // solely via the absence vs presence of a leading `.` in `domain`.
            if explicit_host_only.is_none() {
                cookie.host_only = derived_from_url
                    || !cookie.domain.trim().starts_with('.')
                    || cookie.name.starts_with("__Host-");
            }
            if cookie.name.starts_with("__Host-") {
                cookie.host_only = true;
            }
            if cookie.host_only {
                cookie.domain = cookie.domain.trim().trim_start_matches('.').to_string();
            }
            if let Some((ref norm_filter, ref dot_filter)) = normalized_filter {
                let norm_domain = cookie
                    .domain
                    .trim()
                    .trim_start_matches('.')
                    .to_ascii_lowercase();
                if norm_domain != *norm_filter && !norm_domain.ends_with(dot_filter.as_str()) {
                    continue;
                }
            }
            out.push(cookie);
        }
        Ok(out)
    }

    pub async fn set_browser_cookies(
        &self,
        cookies: &[BrowserCookie],
    ) -> Result<usize, BotBrowserError> {
        let params: Vec<Value> = cookies.iter().map(|c| c.to_cdp_cookie_param()).collect();
        self.set_cookies(&params).await
    }

    async fn inspect_true_origin_internal(
        &self,
        target_selector: Option<&str>,
    ) -> Result<(NormalizedOrigin, Option<NormalizedOrigin>, String), BotBrowserError> {
        let is_real = self.transport.is_real_browser_transport();

        // First query the browser-process authoritative frame tree (`Page.getFrameTree` / CEF tab
        // state) so webpage Main-World JS can never forge `page_origin`, `frame_origin`, or `href`.
        let frame_tree_index = self
            .transport
            .send_command("Page.getFrameTree", json!({}))
            .await
            .ok()
            .and_then(|v| extract_frame_tree_index(&v));

        let auth_frame_url = frame_tree_index
            .as_ref()
            .map(|idx| idx.main_frame_url.clone())
            .or_else(|| {
                self.transport
                    .cef_surface_target()
                    .and_then(|(host, tab_id)| host.tab(tab_id))
                    .map(|t| t.url)
                    .filter(|u| !u.trim().is_empty())
            });

        if target_selector.is_none() {
            if let Some(ref auth_url) = auth_frame_url {
                let page_origin = NormalizedOrigin::parse(auth_url)?;
                return Ok((page_origin, None, auth_url.clone()));
            }
            if is_real {
                return Err(BotBrowserError::Cdp(
                    "failed to obtain authoritative main-frame origin from browser process (Page.getFrameTree)"
                        .to_string(),
                ));
            }
        }

        if let Some(sel) = target_selector {
            if let Some(ref auth_url) = auth_frame_url {
                let page_origin = NormalizedOrigin::parse(auth_url)?;
                match self
                    .verify_selector_frame_origin_via_protocol(
                        sel,
                        &page_origin,
                        auth_url,
                        frame_tree_index.as_ref(),
                    )
                    .await
                {
                    Ok(frame_origin) => return Ok((page_origin, frame_origin, auth_url.clone())),
                    Err(err @ BotBrowserError::FrameOriginMismatch { .. })
                    | Err(err @ BotBrowserError::OriginMismatch { .. }) => return Err(err),
                    Err(proto_err) => {
                        if is_real {
                            return Err(BotBrowserError::Cdp(format!(
                                "protocol-layer frame origin verification failed for selector '{sel}': {proto_err}"
                            )));
                        }
                    }
                }
            } else if is_real {
                return Err(BotBrowserError::Cdp(
                    "failed to obtain authoritative main-frame origin from browser process (Page.getFrameTree)"
                        .to_string(),
                ));
            }
        }

        // In-memory test mock fallback ONLY (`!self.transport.is_real_browser_transport()`).
        let sel_json = match target_selector {
            Some(sel) => serde_json::to_string(sel)
                .map_err(|e| BotBrowserError::Cdp(format!("invalid selector: {e}")))?,
            None => "null".to_string(),
        };

        // Return a native object via `returnByValue: true` without invoking spoofable `JSON.stringify`.
        let script = format!(
            r#"(() => {{
  const pageOrigin = String(window.location.origin || "");
  const href = String(window.location.href || "");
  const sel = {sel_json};
  let frameOrigin = null;
  if (sel !== null) {{
    const el = document.querySelector(sel);
    if (el) {{
      if (el.tagName && el.tagName.toLowerCase() === "iframe") {{
        try {{
          frameOrigin = el.contentWindow.location.origin;
        }} catch (_) {{
          try {{ frameOrigin = new URL(el.src, href).origin; }} catch (__) {{ frameOrigin = "null"; }}
        }}
      }} else {{
        frameOrigin = (el.ownerDocument && el.ownerDocument.location && el.ownerDocument.location.origin) || pageOrigin;
      }}
    }} else {{
      const frames = document.querySelectorAll("iframe");
      for (const f of frames) {{
        try {{
          const doc = f.contentDocument;
          if (doc && doc.querySelector(sel)) {{
            frameOrigin = (doc.location && doc.location.origin) || new URL(f.src, href).origin;
            break;
          }}
        }} catch (_) {{
          try {{ frameOrigin = new URL(f.src, href).origin; }} catch (__) {{}}
        }}
      }}
    }}
  }}
  return {{ page_origin: pageOrigin, frame_origin: frameOrigin, href }};
}})()"#
        );

        let res = self
            .transport
            .send_command(
                "Runtime.evaluate",
                json!({ "expression": script, "returnByValue": true }),
            )
            .await?;

        let payload: InspectOriginPayload = parse_eval_json(&res, "inspect_true_origin")?;
        let page_origin_src = if let Some(ref auth_url) = auth_frame_url {
            auth_url.as_str()
        } else if !payload.page_origin.trim().is_empty() {
            payload.page_origin.as_str()
        } else {
            payload.href.as_str()
        };
        let page_origin = NormalizedOrigin::parse(page_origin_src)?;

        let frame_origin = match payload.frame_origin {
            Some(raw_frame) if !raw_frame.trim().is_empty() => {
                if raw_frame.trim() == "null" {
                    return Err(BotBrowserError::FrameOriginMismatch {
                        expected: page_origin.as_str().to_string(),
                        actual: "null".to_string(),
                    });
                }
                Some(NormalizedOrigin::parse(&raw_frame)?)
            }
            _ => None,
        };

        let href = if let Some(auth_url) = auth_frame_url {
            auth_url
        } else if payload.href.is_empty() {
            page_origin.as_str().to_string()
        } else {
            payload.href
        };
        Ok((page_origin, frame_origin, href))
    }

    /// Verifies the owning frame origin of `selector` purely through browser-process CDP protocol
    /// calls (`DOM.getDocument`, `DOM.querySelector`, `DOM.describeNode`, `DOM.getFrameOwner`, and
    /// `Page.getFrameTree`) without executing any webpage main-world JavaScript.
    async fn verify_selector_frame_origin_via_protocol(
        &self,
        selector: &str,
        page_origin: &NormalizedOrigin,
        main_frame_url: &str,
        frame_tree: Option<&FrameTreeIndex>,
    ) -> Result<Option<NormalizedOrigin>, BotBrowserError> {
        let doc = self
            .transport
            .send_command("DOM.getDocument", json!({ "depth": 1 }))
            .await?;
        let root_node_id = doc
            .get("root")
            .and_then(|r| r.get("nodeId"))
            .and_then(Value::as_i64)
            .filter(|&id| id >= 0)
            .ok_or_else(|| {
                BotBrowserError::Cdp("DOM.getDocument missing root.nodeId".to_string())
            })?;

        let queried = self
            .transport
            .send_command(
                "DOM.querySelector",
                json!({ "nodeId": root_node_id, "selector": selector }),
            )
            .await?;
        let node_id = queried
            .get("nodeId")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                BotBrowserError::Cdp("DOM.querySelector missing nodeId".to_string())
            })?;

        if node_id > 0 {
            let described = self
                .transport
                .send_command("DOM.describeNode", json!({ "nodeId": node_id }))
                .await?;
            let node_obj = described.get("node").unwrap_or(&described);
            let node_name = node_obj
                .get("nodeName")
                .and_then(Value::as_str)
                .unwrap_or("");
            let node_frame_id = node_obj
                .get("frameId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            if node_name.eq_ignore_ascii_case("IFRAME") || node_name.eq_ignore_ascii_case("FRAME")
            {
                if let Some(fid) = node_frame_id {
                    if let Some(frame_info) = frame_tree.and_then(|idx| idx.frames_by_id.get(fid))
                    {
                        let origin = resolve_frame_info_origin(frame_info, page_origin)?;
                        return Ok(Some(origin));
                    }
                }
                if let Some(doc_url) = node_obj
                    .get("contentDocument")
                    .and_then(|d| d.get("documentURL"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let origin = resolve_raw_frame_origin(doc_url, main_frame_url, page_origin)?;
                    return Ok(Some(origin));
                }
                if let Some(src) = extract_dom_attribute(node_obj, "src") {
                    let origin = resolve_raw_frame_origin(src, main_frame_url, page_origin)?;
                    return Ok(Some(origin));
                }
                return Err(BotBrowserError::FrameOriginMismatch {
                    expected: page_origin.as_str().to_string(),
                    actual: "null".to_string(),
                });
            }

            if let Some(fid) = node_frame_id {
                if let Some(frame_info) = frame_tree.and_then(|idx| idx.frames_by_id.get(fid)) {
                    let origin = resolve_frame_info_origin(frame_info, page_origin)?;
                    return Ok(Some(origin));
                }
            }
            return Ok(Some(page_origin.clone()));
        }

        // Element was not directly in the main document: inspect child frames from the
        // browser-process `Page.getFrameTree` without piercing via untrusted JS.
        if let Some(idx) = frame_tree {
            let mut cross_origin_child: Option<String> = None;
            for child in idx.child_frames() {
                let child_origin_res = resolve_frame_info_origin(child, page_origin);
                if let Ok(owner) = self
                    .transport
                    .send_command("DOM.getFrameOwner", json!({ "frameId": child.id }))
                    .await
                {
                    if let Some(backend_node_id) = owner
                        .get("backendNodeId")
                        .and_then(Value::as_i64)
                        .filter(|&id| id > 0)
                    {
                        if let Ok(desc) = self
                            .transport
                            .send_command(
                                "DOM.describeNode",
                                json!({ "backendNodeId": backend_node_id, "depth": 1 }),
                            )
                            .await
                        {
                            if let Some(doc_node_id) = desc
                                .get("node")
                                .unwrap_or(&desc)
                                .get("contentDocument")
                                .and_then(|d| d.get("nodeId"))
                                .and_then(Value::as_i64)
                                .filter(|&id| id > 0)
                            {
                                if let Ok(child_q) = self
                                    .transport
                                    .send_command(
                                        "DOM.querySelector",
                                        json!({ "nodeId": doc_node_id, "selector": selector }),
                                    )
                                    .await
                                {
                                    if child_q
                                        .get("nodeId")
                                        .and_then(Value::as_i64)
                                        .is_some_and(|id| id > 0)
                                    {
                                        let child_origin = child_origin_res?;
                                        return Ok(Some(child_origin));
                                    }
                                }
                            }
                        }
                    }
                }
                match child_origin_res {
                    Ok(origin) if origin != *page_origin => {
                        if cross_origin_child.is_none() {
                            cross_origin_child = Some(origin.as_str().to_string());
                        }
                    }
                    Err(BotBrowserError::FrameOriginMismatch { actual, .. }) => {
                        if cross_origin_child.is_none() {
                            cross_origin_child = Some(actual);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(actual) = cross_origin_child {
                return Err(BotBrowserError::FrameOriginMismatch {
                    expected: page_origin.as_str().to_string(),
                    actual,
                });
            }
        }

        Ok(None)
    }

    async fn click_selector_internal(&self, selector: &str) -> Result<Value, BotBrowserError> {
        let sel_json = serde_json::to_string(selector)
            .map_err(|e| BotBrowserError::Cdp(format!("invalid selector: {e}")))?;
        let expr = format!(
            "(() => {{ const el = document.querySelector({sel_json}); if (!el) return 'NOT_FOUND'; el.click(); return 'CLICKED'; }})()"
        );
        let res = self
            .transport
            .send_command(
                "Runtime.evaluate",
                json!({ "expression": expr, "returnByValue": true }),
            )
            .await?;
        let val = extract_eval_value(&res).and_then(|v| v.as_str().map(str::to_string));
        if val.as_deref() == Some("NOT_FOUND") {
            return Err(BotBrowserError::Cdp(format!(
                "element not found for selector '{selector}'"
            )));
        }
        Ok(res)
    }

    async fn dispatch_mouse_click(&self, x: f64, y: f64) -> Result<Value, BotBrowserError> {
        self.transport
            .send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": x, "y": y, "button": "none" }),
            )
            .await?;
        self.transport
            .send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }),
            )
            .await?;
        tokio::time::sleep(Duration::from_millis(25)).await;
        self.transport
            .send_command(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }),
            )
            .await
    }

    async fn fill_input_via_cdp(
        &self,
        selector: &str,
        secret_text: &str,
    ) -> Result<(), BotBrowserError> {
        self.focus_selector_via_cdp(selector).await?;
        self.clear_focused_input().await?;
        // Secrets must ONLY travel via CDP Input.insertText, never Runtime.evaluate.
        self.transport
            .send_command("Input.insertText", json!({ "text": secret_text }))
            .await?;
        Ok(())
    }

    async fn focus_selector_via_cdp(&self, selector: &str) -> Result<(), BotBrowserError> {
        if let Ok(doc) = self
            .transport
            .send_command("DOM.getDocument", json!({ "depth": 1 }))
            .await
        {
            if let Some(root_node_id) = doc
                .get("root")
                .and_then(|r| r.get("nodeId"))
                .and_then(|id| id.as_i64())
                .filter(|&id| id >= 0)
            {
                if let Ok(queried) = self
                    .transport
                    .send_command(
                        "DOM.querySelector",
                        json!({ "nodeId": root_node_id, "selector": selector }),
                    )
                    .await
                {
                    if let Some(node_id) = queried
                        .get("nodeId")
                        .and_then(|id| id.as_i64())
                        .filter(|&id| id > 0)
                    {
                        if self
                            .transport
                            .send_command("DOM.focus", json!({ "nodeId": node_id }))
                            .await
                            .is_ok()
                        {
                            return Ok(());
                        }
                    }
                }
            }
        }

        // Fallback focuses only the selector without touching any credential value.
        let sel_json = serde_json::to_string(selector)
            .map_err(|e| BotBrowserError::Cdp(format!("invalid selector: {e}")))?;
        let focus_expr = format!(
            "(() => {{ const el = document.querySelector({sel_json}); if (!el) return false; el.focus(); return true; }})()"
        );
        let res = self
            .transport
            .send_command(
                "Runtime.evaluate",
                json!({ "expression": focus_expr, "returnByValue": true }),
            )
            .await?;
        let focused = extract_eval_value(&res).and_then(|v| v.as_bool());
        if focused == Some(false) {
            return Err(BotBrowserError::Cdp(format!(
                "input selector not found: '{selector}'"
            )));
        }
        Ok(())
    }

    async fn clear_focused_input(&self) -> Result<(), BotBrowserError> {
        let _ = self
            .transport
            .send_command(
                "Runtime.evaluate",
                json!({ "expression": CLEAR_FOCUSED_INPUT_JS, "returnByValue": true }),
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn dispatch_enter_key_guarded(&self) -> Result<(), BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.dispatch_enter_key().await
    }

    async fn dispatch_enter_key(&self) -> Result<(), BotBrowserError> {
        self.transport
            .send_command(
                "Input.dispatchKeyEvent",
                json!({
                    "type": "rawKeyDown",
                    "key": "Enter",
                    "code": "Enter",
                    "text": "\r",
                    "unmodifiedText": "\r",
                    "windowsVirtualKeyCode": 13,
                    "nativeVirtualKeyCode": 13,
                    "modifiers": 0
                }),
            )
            .await?;
        self.transport
            .send_command(
                "Input.dispatchKeyEvent",
                json!({
                    "type": "char",
                    "key": "Enter",
                    "code": "Enter",
                    "text": "\r",
                    "unmodifiedText": "\r",
                    "windowsVirtualKeyCode": 13,
                    "nativeVirtualKeyCode": 13,
                    "modifiers": 0
                }),
            )
            .await?;
        self.transport
            .send_command(
                "Input.dispatchKeyEvent",
                json!({
                    "type": "keyUp",
                    "key": "Enter",
                    "code": "Enter",
                    "windowsVirtualKeyCode": 13,
                    "nativeVirtualKeyCode": 13,
                    "modifiers": 0
                }),
            )
            .await?;
        Ok(())
    }
}

#[derive(Deserialize)]
struct InspectOriginPayload {
    #[serde(default)]
    page_origin: String,
    #[serde(default)]
    frame_origin: Option<String>,
    #[serde(default)]
    href: String,
}

#[derive(Deserialize)]
struct IsolatedObserverSnapshotPayload {
    #[serde(default)]
    observer_seq: u64,
    #[serde(default)]
    transient_events: Vec<BrowserTransientEvent>,
    #[serde(default)]
    inline_errors: Vec<String>,
}

struct FrameTreeInfo {
    id: String,
    url: String,
    security_origin: Option<String>,
    loader_id: Option<String>,
}

struct FrameTreeIndex {
    main_frame_id: String,
    main_frame_url: String,
    frames_by_id: HashMap<String, FrameTreeInfo>,
    ordered_ids: Vec<String>,
}

impl FrameTreeIndex {
    fn child_frames(&self) -> Vec<&FrameTreeInfo> {
        self.ordered_ids
            .iter()
            .filter(|id| *id != &self.main_frame_id)
            .filter_map(|id| self.frames_by_id.get(id))
            .collect()
    }

    fn frame_documents(&self) -> HashMap<String, String> {
        let mut docs = HashMap::with_capacity(self.frames_by_id.len());
        for (fid, info) in &self.frames_by_id {
            let doc_id = match info.loader_id.as_deref() {
                Some(loader) => format!("loader:{loader}|{}", info.url),
                None => info.url.clone(),
            };
            docs.insert(fid.clone(), doc_id);
        }
        docs
    }
}

fn collect_frame_tree_node(
    node: &Value,
    frames_by_id: &mut HashMap<String, FrameTreeInfo>,
    ordered_ids: &mut Vec<String>,
) {
    if let Some(frame) = node.get("frame") {
        let id = frame
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let url = frame
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let security_origin = frame
            .get("securityOrigin")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let loader_id = frame
            .get("loaderId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if !id.is_empty() && !frames_by_id.contains_key(&id) {
            ordered_ids.push(id.clone());
            frames_by_id.insert(
                id.clone(),
                FrameTreeInfo {
                    id,
                    url,
                    security_origin,
                    loader_id,
                },
            );
        }
    }
    if let Some(children) = node.get("childFrames").and_then(Value::as_array) {
        for child in children {
            collect_frame_tree_node(child, frames_by_id, ordered_ids);
        }
    }
}

fn extract_frame_tree_index(frame_tree: &Value) -> Option<FrameTreeIndex> {
    let root = frame_tree.get("frameTree")?;
    let main_frame = root.get("frame")?;
    let main_frame_url = main_frame
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let main_frame_id = main_frame
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let mut frames_by_id = HashMap::new();
    let mut ordered_ids = Vec::new();
    collect_frame_tree_node(root, &mut frames_by_id, &mut ordered_ids);
    Some(FrameTreeIndex {
        main_frame_id,
        main_frame_url,
        frames_by_id,
        ordered_ids,
    })
}

fn extract_dom_attribute<'a>(node_obj: &'a Value, attr_name: &str) -> Option<&'a str> {
    let attrs = node_obj.get("attributes")?.as_array()?;
    let mut idx = 0usize;
    while idx + 1 < attrs.len() {
        if attrs[idx]
            .as_str()
            .is_some_and(|k| k.eq_ignore_ascii_case(attr_name))
        {
            return attrs[idx + 1]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
        }
        idx += 2;
    }
    None
}

fn resolve_frame_info_origin(
    info: &FrameTreeInfo,
    page_origin: &NormalizedOrigin,
) -> Result<NormalizedOrigin, BotBrowserError> {
    if let Some(sec_origin) = info.security_origin.as_deref() {
        if sec_origin == "null" || sec_origin == "://" {
            return Err(BotBrowserError::FrameOriginMismatch {
                expected: page_origin.as_str().to_string(),
                actual: "null".to_string(),
            });
        }
        if let Ok(parsed) = NormalizedOrigin::parse(sec_origin) {
            return Ok(parsed);
        }
    }
    if info.url.eq_ignore_ascii_case("about:blank") || info.url.eq_ignore_ascii_case("about:srcdoc")
    {
        return Ok(page_origin.clone());
    }
    NormalizedOrigin::parse(&info.url).map_err(|_| BotBrowserError::FrameOriginMismatch {
        expected: page_origin.as_str().to_string(),
        actual: if info.url.is_empty() {
            "null".to_string()
        } else {
            info.url.clone()
        },
    })
}

fn resolve_raw_frame_origin(
    raw: &str,
    base_url: &str,
    page_origin: &NormalizedOrigin,
) -> Result<NormalizedOrigin, BotBrowserError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Err(BotBrowserError::FrameOriginMismatch {
            expected: page_origin.as_str().to_string(),
            actual: "null".to_string(),
        });
    }
    if trimmed.eq_ignore_ascii_case("about:blank") || trimmed.eq_ignore_ascii_case("about:srcdoc") {
        return Ok(page_origin.clone());
    }
    if let Ok(parsed) = NormalizedOrigin::parse(trimmed) {
        return Ok(parsed);
    }
    if let Ok(base) = url::Url::parse(base_url) {
        if let Ok(joined) = base.join(trimmed) {
            if let Ok(parsed) = NormalizedOrigin::parse(joined.as_str()) {
                return Ok(parsed);
            }
        }
    }
    Err(BotBrowserError::FrameOriginMismatch {
        expected: page_origin.as_str().to_string(),
        actual: trimmed.to_string(),
    })
}

fn extract_frame_tree_url(frame_tree: &Value) -> Option<String> {
    frame_tree
        .get("frameTree")
        .and_then(|ft| ft.get("frame"))
        .and_then(|f| f.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn is_plausible_browser_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.eq_ignore_ascii_case("about:blank")
        || trimmed.contains("://")
        || trimmed.starts_with("about:")
        || trimmed.starts_with("data:")
        || trimmed.starts_with("blob:")
}

fn extract_url_from_primitive_or_mock_json(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_plausible_browser_url(trimmed) {
        return Some(trimmed.to_string());
    }
    if trimmed.starts_with('{') {
        if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
            if let Some(u) = parsed
                .get("url")
                .or_else(|| parsed.get("href"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| is_plausible_browser_url(s))
            {
                return Some(u.to_string());
            }
        }
    }
    None
}

#[derive(Deserialize)]
struct ElementBoundsPayload {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    x: f64,
    #[serde(default)]
    y: f64,
    #[serde(default)]
    width: f64,
    #[serde(default)]
    height: f64,
    #[serde(default)]
    scroll_x: f64,
    #[serde(default)]
    scroll_y: f64,
    #[serde(default = "default_true")]
    image_ready: bool,
    #[serde(default = "default_dpr")]
    device_pixel_ratio: f64,
    #[serde(default)]
    viewport_width: f64,
    #[serde(default)]
    viewport_height: f64,
}

fn default_dpr() -> f64 {
    1.0
}

fn default_true() -> bool {
    true
}

/// Viewport and scroll metrics read from the active document before capturing a 1:1 CSS-pixel
/// screenshot on HiDPI displays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ScreenshotViewportMetrics {
    #[serde(default = "default_dpr")]
    pub dpr: f64,
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
    #[serde(default)]
    pub scroll_x: f64,
    #[serde(default)]
    pub scroll_y: f64,
    #[serde(default)]
    pub page_width: f64,
    #[serde(default)]
    pub page_height: f64,
}

/// Computes the CDP `Page.captureScreenshot` `clip` object with `scale: 1.0 / dpr` when
/// `dpr > 0.0 && (dpr - 1.0).abs() > 0.01`, yielding 1:1 CSS-pixel coordinates for Vision LLMs.
/// Returns `None` on standard 1x displays or invalid/zero viewport bounds.
pub fn compute_css_pixel_screenshot_clip(
    metrics: &ScreenshotViewportMetrics,
    full_page: bool,
) -> Option<Value> {
    if !metrics.dpr.is_finite() || metrics.dpr <= 0.0 || (metrics.dpr - 1.0).abs() <= 0.01 {
        return None;
    }
    let width = if full_page {
        metrics.page_width
    } else {
        metrics.width
    };
    let height = if full_page {
        metrics.page_height
    } else {
        metrics.height
    };
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    let x = if full_page {
        0.0
    } else if metrics.scroll_x.is_finite() {
        metrics.scroll_x.max(0.0)
    } else {
        0.0
    };
    let y = if full_page {
        0.0
    } else if metrics.scroll_y.is_finite() {
        metrics.scroll_y.max(0.0)
    } else {
        0.0
    };
    Some(json!({
        "x": x,
        "y": y,
        "width": width,
        "height": height,
        "scale": 1.0 / metrics.dpr
    }))
}

pub fn build_capture_snapshot_js(root_selector: Option<&str>) -> Result<String, BotBrowserError> {
    build_capture_snapshot_js_with_options(root_selector, None, false)
}

pub fn build_capture_snapshot_js_with_options(
    root_selector: Option<&str>,
    root_ref: Option<&str>,
    viewport_only: bool,
) -> Result<String, BotBrowserError> {
    let root_json = match root_selector {
        Some(sel) => serde_json::to_string(sel)
            .map_err(|e| BotBrowserError::Cdp(format!("invalid root selector: {e}")))?
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029"),
        None => "null".to_string(),
    };
    let root_ref_json = match root_ref {
        Some(r) => serde_json::to_string(r)
            .map_err(|e| BotBrowserError::Cdp(format!("invalid root ref: {e}")))?
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029"),
        None => "null".to_string(),
    };
    let viewport_only_flag = if viewport_only { "true" } else { "false" };

    let script_body = r####"
  function normalizeSnapRef(raw) {
    const base = String(raw || "").split("@rev=")[0].trim().replace(/^@/, "");
    if (/^el_\d+$/.test(base)) return base;
    const m = /^e(\d+)$/i.exec(base);
    if (m) return "el_" + m[1];
    if (/^\d+$/.test(base)) return "el_" + base;
    return base;
  }
  let root = null;
  if (rootRef && window.__fabushiSnapshot && window.__fabushiSnapshot.refs) {
    const entry = window.__fabushiSnapshot.refs.get(String(rootRef)) || window.__fabushiSnapshot.refs.get(normalizeSnapRef(rootRef));
    if (entry && entry.el && entry.el.isConnected) root = entry.el;
  }
  if (!root) {
    root = rootSel ? document.querySelector(rootSel) : (document.body || document.documentElement);
  }
  const pageUrl = String(window.location.href || "");
  const pageOrigin = String(window.location.origin || "");
  const title = String(document.title || "");
  const vw = Number(window.innerWidth || document.documentElement.clientWidth || 0);
  const vh = Number(window.innerHeight || document.documentElement.clientHeight || 0);
  const dpr = Number(window.devicePixelRatio || 1);
  const scrollY = Number(window.scrollY || window.pageYOffset || 0);
  const pageHeight = Number((document.documentElement && document.documentElement.scrollHeight) || (document.body && document.body.scrollHeight) || 0);

  const CONTAINER_ROLES = new Set([
    "menu", "menubar", "listbox", "dialog", "alertdialog", "region", "group", "list",
    "navigation", "main", "tabpanel", "toolbar", "tree", "grid", "table", "application",
    "presentation", "none", "form", "document", "banner", "contentinfo", "complementary",
    "feed", "directory", "status", "log", "marquee", "timer", "note", "article", "section",
    "rowgroup", "row"
  ]);
  const ACTIONABLE_ROLES = new Set([
    "button", "link", "menuitem", "menuitemradio", "menuitemcheckbox", "option", "tab",
    "textbox", "searchbox", "combobox", "checkbox", "radio", "switch", "treeitem",
    "slider", "spinbutton"
  ]);

  function cssEscapeIdent(val) {
    try {
      if (window.CSS && typeof CSS.escape === "function") return CSS.escape(val);
    } catch (_) {}
    return String(val).replace(/[^a-zA-Z0-9_-]/g, "\\$&");
  }

  function isUniqueSelector(sel, el) {
    if (!sel) return false;
    try {
      const scope = (el && typeof el.getRootNode === "function" ? el.getRootNode() : null) || document;
      if (!scope || typeof scope.querySelectorAll !== "function") return false;
      const list = scope.querySelectorAll(sel);
      return list.length === 1 && list[0] === el;
    } catch (_) {
      return false;
    }
  }

  function cssPath(el) {
    if (!el || el.nodeType !== 1) return "";
    if (el.id) {
      const idSel = "#" + cssEscapeIdent(el.id);
      if (isUniqueSelector(idSel, el)) return idSel;
    }
    const tid = el.getAttribute("data-testid");
    if (tid) {
      const tidSel = '[data-testid="' + String(tid).replace(/\\/g, "\\\\").replace(/"/g, '\\"') + '"]';
      if (isUniqueSelector(tidSel, el)) return tidSel;
    }
    const tag = (el.tagName || "div").toLowerCase();
    const nm = el.getAttribute("name");
    if (nm) {
      const nmSel = tag + '[name="' + String(nm).replace(/\\/g, "\\\\").replace(/"/g, '\\"') + '"]';
      if (isUniqueSelector(nmSel, el)) return nmSel;
    }
    const parts = [];
    let cur = el;
    while (cur && cur.nodeType === 1 && parts.length < 16) {
      const t = (cur.tagName || "div").toLowerCase();
      if (cur !== el && cur.id) {
        const ancIdSel = "#" + cssEscapeIdent(cur.id);
        if (isUniqueSelector(ancIdSel, cur)) {
          parts.unshift(ancIdSel);
          const joinedWithId = parts.join(" > ");
          if (isUniqueSelector(joinedWithId, el)) return joinedWithId;
          break;
        }
      }
      let idx = 1;
      let sib = cur.previousElementSibling;
      while (sib) {
        if (sib.tagName === cur.tagName) idx++;
        sib = sib.previousElementSibling;
      }
      parts.unshift(t + ":nth-of-type(" + idx + ")");
      const candidate = parts.join(" > ");
      if (isUniqueSelector(candidate, el)) return candidate;
      if (t === "html") break;
      cur = cur.parentElement;
    }
    return parts.join(" > ");
  }

  function isDecorativeIconNode(node) {
    if (!node || node.nodeType !== 1) return false;
    const tag = String(node.tagName || "").toLowerCase();
    if (tag === "mat-icon" || tag === "svg" || tag === "script" || tag === "style" || tag === "noscript" || tag === "template") {
      return true;
    }
    if (node.hidden || (typeof node.getAttribute === "function" && node.getAttribute("aria-hidden") === "true")) {
      return true;
    }
    const cls = typeof node.className === "string" ? node.className : "";
    if (cls && /(?:^|\s)(?:material-icons|material-symbols(?:-outlined|-rounded|-sharp)?|mat-icon|google-symbols|fa-[a-z0-9-]+)(?:\s|$)/.test(cls)) {
      return true;
    }
    return false;
  }

  function cleanElementText(el) {
    if (!el || el.nodeType !== 1) return "";
    const parts = [];
    const stack = [el];
    let guard = 0;
    while (stack.length > 0 && guard < 256) {
      guard++;
      const cur = stack.pop();
      if (!cur) continue;
      if (cur.nodeType === 3) {
        const s = String(cur.nodeValue || "").replace(/\s+/g, " ").trim();
        if (s) parts.push(s);
        continue;
      }
      if (cur.nodeType !== 1) continue;
      if (cur !== el && isDecorativeIconNode(cur)) continue;
      if (cur.shadowRoot && cur.shadowRoot.childNodes) {
        for (let i = cur.shadowRoot.childNodes.length - 1; i >= 0; i--) {
          stack.push(cur.shadowRoot.childNodes[i]);
        }
      }
      if (cur.childNodes) {
        for (let i = cur.childNodes.length - 1; i >= 0; i--) {
          stack.push(cur.childNodes[i]);
        }
      }
    }
    const joined = parts.join(" ").replace(/\s+/g, " ").trim();
    if (joined) return joined;
    const directAttr = String(
      el.getAttribute("aria-label") ||
      el.getAttribute("title") ||
      el.getAttribute("placeholder") ||
      el.getAttribute("alt") ||
      ""
    ).replace(/\s+/g, " ").trim();
    if (directAttr) return directAttr;
    try {
      const doc = el.ownerDocument || document;
      const labelledBy = String(el.getAttribute("aria-labelledby") || "").trim();
      if (labelledBy && doc && typeof doc.getElementById === "function") {
        const lblText = labelledBy.split(/\s+/).map((id) => {
          const refEl = doc.getElementById(id);
          return refEl ? String(refEl.textContent || "").replace(/\s+/g, " ").trim() : "";
        }).filter(Boolean).join(" ").trim();
        if (lblText) return lblText;
      }
      if (el.labels && el.labels.length > 0) {
        const lblText = Array.from(el.labels)
          .map((l) => String(l.textContent || "").replace(/\s+/g, " ").trim())
          .filter(Boolean)
          .join(" ")
          .trim();
        if (lblText) return lblText;
      }
    } catch (_) {}
    return "";
  }

  function isSensitiveField(el) {
    if (!el || el.nodeType !== 1) return false;
    const inputType = String(el.getAttribute("type") || el.type || "").toLowerCase();
    const ac = String(el.getAttribute("autocomplete") || "").toLowerCase();
    const nm = String(el.getAttribute("name") || "").toLowerCase();
    const eid = String(el.getAttribute("id") || "").toLowerCase();
    const aria = String(el.getAttribute("aria-label") || "").toLowerCase();
    const ph = String(el.getAttribute("placeholder") || "").toLowerCase();
    const tid = String(el.getAttribute("data-testid") || "").toLowerCase();
    const hay = [ac, nm, eid, aria, ph, tid].join(" ");
    if (
      inputType === "password" ||
      ac.includes("password") ||
      ac === "one-time-code" ||
      hay.includes("password") ||
      hay.includes("passwd") ||
      hay.includes("passcode") ||
      hay.includes("pwd") ||
      hay.includes("totp") ||
      hay.includes("one-time-code") ||
      hay.includes("secret") ||
      hay.includes("api_key") ||
      hay.includes("apikey") ||
      hay.includes("auth_token") ||
      hay.includes("access_token") ||
      hay.includes("ct0")
    ) {
      return true;
    }
    const tag = String(el.tagName || "").toLowerCase();
    const isInputLike = tag === "input" || tag === "textarea" || el.getAttribute("contenteditable") === "true" || el.getAttribute("role") === "textbox";
    if (isInputLike) {
      return /(?:^|[^a-z0-9])(otp|token|pin)(?:[^a-z0-9]|$)/.test(hay);
    }
    return /(?:^|[^a-z0-9])(otp|auth_token|access_token)(?:[^a-z0-9]|$)/.test(hay);
  }

  function isHiddenOrIgnoredTag(el) {
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || "").toLowerCase();
    if (tag === "script" || tag === "style" || tag === "noscript" || tag === "template" || tag === "svg") {
      return true;
    }
    if (el.hidden || el.getAttribute("aria-hidden") === "true" || el.hasAttribute("inert")) return true;
    if (el.style && (el.style.display === "none" || el.style.visibility === "hidden")) return true;
    return false;
  }

  function extractReadOnlyRedactedText(rootNode, maxChars) {
    if (!rootNode) return "";
    if (isSensitiveField(rootNode)) return "[REDACTED]";
    const out = [];
    let totalLen = 0;
    const visitedRoots = new WeakSet();

    function walkDoc(startNode, depth) {
      if (!startNode || totalLen >= maxChars || depth > 10) return;
      const doc = startNode.ownerDocument || document;
      if (typeof doc.createTreeWalker !== "function" || typeof NodeFilter === "undefined") {
        const fallback = String(startNode.textContent || "").slice(0, maxChars - totalLen);
        if (fallback) {
          out.push(fallback);
          totalLen += fallback.length;
        }
        return;
      }
      const redactedAncestors = new WeakSet();
      const walker = doc.createTreeWalker(startNode, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {
        acceptNode(node) {
          if (node.nodeType === 1) {
            if (isHiddenOrIgnoredTag(node)) return NodeFilter.FILTER_REJECT;
            if (isSensitiveField(node)) {
              redactedAncestors.add(node);
              return NodeFilter.FILTER_ACCEPT;
            }
            if (String(node.tagName || "").toLowerCase() === "iframe" || node.shadowRoot) {
              return NodeFilter.FILTER_ACCEPT;
            }
            return NodeFilter.FILTER_SKIP;
          }
          return NodeFilter.FILTER_ACCEPT;
        }
      });
      let cur;
      while ((cur = walker.nextNode())) {
        if (totalLen >= maxChars) break;
        if (cur.nodeType === 1) {
          if (redactedAncestors.has(cur) || isSensitiveField(cur)) {
            out.push("[REDACTED]");
            totalLen += 11;
            continue;
          }
          if (String(cur.tagName || "").toLowerCase() === "iframe") {
            try {
              const fdoc = cur.contentDocument;
              if (fdoc && fdoc.body && !visitedRoots.has(fdoc)) {
                visitedRoots.add(fdoc);
                walkDoc(fdoc.body, depth + 1);
              }
            } catch (_) {}
            continue;
          }
          if (cur.shadowRoot && !visitedRoots.has(cur.shadowRoot)) {
            visitedRoots.add(cur.shadowRoot);
            walkDoc(cur.shadowRoot, depth + 1);
          }
          continue;
        }
        let p = cur.parentElement;
        let insideSensitive = false;
        while (p && p !== startNode) {
          if (redactedAncestors.has(p) || isHiddenOrIgnoredTag(p)) {
            insideSensitive = true;
            break;
          }
          p = p.parentElement;
        }
        if (insideSensitive) continue;
        const raw = String(cur.nodeValue || "").replace(/\s+/g, " ").trim();
        if (!raw) continue;
        out.push(raw);
        totalLen += raw.length + 1;
      }
    }

    visitedRoots.add(document);
    if (rootNode.shadowRoot && !visitedRoots.has(rootNode.shadowRoot)) {
      visitedRoots.add(rootNode.shadowRoot);
      walkDoc(rootNode.shadowRoot, 1);
    }
    walkDoc(rootNode, 0);
    return out.join("\n").slice(0, maxChars);
  }

  function isElementVisible(el, rect) {
    if (!el || el.nodeType !== 1) return false;
    if (el.hidden || el.getAttribute("aria-hidden") === "true" || el.hasAttribute("inert")) return false;
    try {
      const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
      const style = win.getComputedStyle(el);
      if (style && (style.display === "none" || style.visibility === "hidden" || style.visibility === "collapse" || style.opacity === "0")) {
        return false;
      }
    } catch (_) {}
    if (!rect || (rect.width <= 0 && rect.height <= 0)) return false;
    return true;
  }

  function composedParent(el) {
    if (!el) return null;
    if (el.assignedSlot) return el.assignedSlot;
    if (el.parentElement) return el.parentElement;
    const r = typeof el.getRootNode === "function" ? el.getRootNode() : null;
    return r && r.nodeType === 11 ? r.host : null;
  }

  const HOVER_REVEAL_CARD_MATCH =
    'figure, article, [role="article"], [role="listitem"], [class*="media"], [class*="video"], [class*="card"], [class*="image"], [class*="message"], [class*="response"], [class*="player"], [class*="toolbar"], [class*="action"], [class*="download"], [class*="attachment"], [class*="preview"]';

  function isHoverRevealActionable(el, rect) {
    if (!el || el.nodeType !== 1) return false;
    if (el.hidden || el.getAttribute("aria-hidden") === "true" || el.hasAttribute("inert")) return false;
    if (!rect || rect.width < 8 || rect.height < 8) return false;
    const tag = String(el.tagName || "").toLowerCase();
    const role = String(el.getAttribute("role") || "").toLowerCase();
    const isControl =
      tag === "button" ||
      tag === "a" ||
      role === "button" ||
      role === "link" ||
      role === "menuitem" ||
      el.hasAttribute("download");
    if (!isControl) return false;
    const labelHint =
      el.getAttribute("aria-label") ||
      el.getAttribute("title") ||
      el.getAttribute("data-tooltip") ||
      el.getAttribute("mattooltip") ||
      el.getAttribute("data-testid") ||
      (el.hasAttribute("download") ? "download" : "") ||
      cleanElementText(el);
    if (!labelHint || !String(labelHint).trim()) return false;
    let sawZeroOpacity = false;
    let inCard = false;
    let cur = el;
    let depth = 0;
    while (cur && cur.nodeType === 1 && depth < 10) {
      if (cur.hidden || cur.getAttribute("aria-hidden") === "true" || cur.hasAttribute("inert")) return false;
      try {
        const win = (cur.ownerDocument && cur.ownerDocument.defaultView) || window;
        const st = win.getComputedStyle(cur);
        if (st && (st.display === "none" || st.visibility === "hidden" || st.visibility === "collapse")) {
          return false;
        }
        if (st && st.opacity === "0") {
          sawZeroOpacity = true;
        }
      } catch (_) {}
      if (!inCard && depth > 0) {
        try {
          if (
            (typeof cur.matches === "function" && cur.matches(HOVER_REVEAL_CARD_MATCH)) ||
            (typeof cur.querySelector === "function" && cur.querySelector("video, audio, img, canvas"))
          ) {
            inCard = true;
          }
        } catch (_) {}
      }
      cur = composedParent(cur);
      depth++;
    }
    return sawZeroOpacity && inCard;
  }

  const OVERLAY_CONTAINER_MATCH =
    ".cdk-overlay-pane, .cdk-overlay-container, [data-radix-popper-content-wrapper], [data-floating-ui-portal], .MuiPopover-root, .MuiMenu-paper, .ant-dropdown, .ant-select-dropdown, .ant-popover, .ant-modal, .ant-drawer, .ant-picker-dropdown, .ant-cascader-menus, .el-select-dropdown, .el-autocomplete-suggestion, .el-cascader__dropdown, .el-dropdown-menu, .el-popper, .el-dialog, .el-message-box, .el-drawer, .el-picker-panel, .el-popover, .n-popover, .n-modal, .n-base-select-menu, .arco-select-popup, .arco-trigger-popup, .t-popup, .ivu-select-dropdown, .layui-layer, .v-overlay__content, .tippy-box, [popover]:popover-open";

  function isInActiveOverlay(el) {
    let cur = el;
    let depth = 0;
    while (cur && cur.nodeType === 1 && depth < 14) {
      const role = String(cur.getAttribute("role") || "").toLowerCase();
      if (role === "menu" || role === "menubar" || role === "listbox" || role === "dialog" || role === "alertdialog") {
        return true;
      }
      if (cur.getAttribute("aria-modal") === "true") return true;
      const tag = String(cur.tagName || "").toLowerCase();
      if (tag === "dialog" && cur.hasAttribute("open")) return true;
      try {
        if (typeof cur.matches === "function" && cur.matches(OVERLAY_CONTAINER_MATCH)) {
          return true;
        }
      } catch (_) {}
      cur = cur.parentElement || (cur.getRootNode && cur.getRootNode().host) || null;
      depth++;
    }
    return false;
  }

  const ENTERPRISE_ITEM_MATCH =
    ".el-select-dropdown__item, .el-dropdown-menu__item, .el-autocomplete-suggestion li, .el-cascader-node, .el-menu-item, .el-submenu__title, .el-sub-menu__title, .el-tabs__item, .el-radio, .el-checkbox, .el-switch, .el-tree-node__content, .el-date-table td.available, .ant-select-item-option, .ant-dropdown-menu-item, .ant-menu-item, .ant-tabs-tab, .ant-cascader-menu-item, .ant-tree-node-content-wrapper, .n-base-select-option, .arco-select-option, .t-select-option, .ivu-select-item";

  function isActionableCandidate(el) {
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || "").toLowerCase();
    const role = String(el.getAttribute("role") || "").toLowerCase();
    if (tag === "button" || tag === "input" || tag === "select" || tag === "textarea" || tag === "summary") {
      return !(tag === "input" && String(el.getAttribute("type") || "").toLowerCase() === "hidden");
    }
    if (tag === "a" && (el.hasAttribute("href") || el.hasAttribute("download") || el.getAttribute("role") || el.getAttribute("tabindex") !== null || el.hasAttribute("onclick"))) {
      return true;
    }
    const ce = el.getAttribute("contenteditable");
    if (ce !== null && ce !== "false") return true;
    if (ACTIONABLE_ROLES.has(role)) return true;
    try {
      if (typeof el.matches === "function" && el.matches(ENTERPRISE_ITEM_MATCH)) {
        return true;
      }
    } catch (_) {}
    if (role && CONTAINER_ROLES.has(role)) return false;
    if (el.hasAttribute("aria-haspopup") || el.hasAttribute("aria-expanded")) return true;
    if (el.hasAttribute("onclick") || el.hasAttribute("ng-click")) {
      const txt = cleanElementText(el);
      return txt.length > 0 && txt.length <= 200;
    }
    const ti = el.getAttribute("tabindex");
    if (ti !== null && ti !== "-1") {
      const txt = cleanElementText(el);
      return txt.length > 0 && txt.length <= 200;
    }
    if (el.hasAttribute("data-testid")) {
      const txt = cleanElementText(el);
      return txt.length > 0 && txt.length <= 200;
    }
    return false;
  }

  const INTERACTIVE_SELECTOR =
    'a, button, input, select, textarea, summary, [download], [data-testid], [onclick], [ng-click], [role="button"], [role="link"], [role="textbox"], [role="searchbox"], [role="tab"], [role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"], [role="option"], [role="checkbox"], [role="radio"], [role="switch"], [role="combobox"], [role="treeitem"], [role="slider"], [role="spinbutton"], [aria-haspopup], [aria-expanded], [tabindex]:not([tabindex="-1"]), [contenteditable]:not([contenteditable="false"]), ' + ENTERPRISE_ITEM_MATCH;

  const seen = new Set();
  const collected = [];
  const seenMedia = new Set();
  const collectedMedia = [];
  let orderCounter = 0;

  function pushCollected(el, ox, oy, forcedInOv) {
    if (seen.has(el) || collected.length >= 900) return;
    seen.add(el);
    const rRaw = typeof el.getBoundingClientRect === "function" ? el.getBoundingClientRect() : null;
    const vis = isElementVisible(el, rRaw);
    const hoverReveal = !vis && isHoverRevealActionable(el, rRaw);
    if (!vis && !hoverReveal) return;
    const rx = Number(rRaw.x || 0) + ox;
    const ry = Number(rRaw.y || 0) + oy;
    const rw = Number(rRaw.width || 0);
    const rh = Number(rRaw.height || 0);
    const inVp = (vw <= 0 || vh <= 0) || (rx + rw > 0 && rx < vw && ry + rh > 0 && ry < vh);
    const inOv = forcedInOv || isInActiveOverlay(el);
    const tier = inOv ? (inVp ? 0 : 1) : (inVp ? 2 : 3);
    collected.push({
      el,
      ox,
      oy,
      tier,
      order: orderCounter++,
      inOv,
      inVp,
      hoverReveal,
      rect: { x: rx, y: ry, width: rw, height: rh, device_pixel_ratio: dpr }
    });
  }

  function pushMediaElement(m, ox, oy, inShadow) {
    if (!m || seenMedia.has(m) || collectedMedia.length >= 32) return;
    seenMedia.add(m);
    const tag = String(m.tagName || "").toLowerCase();
    let src = String(m.getAttribute("src") || m.src || "").trim();
    if (!src) {
      try {
        const srcEl = m.querySelector("source[src]");
        if (srcEl) {
          src = String(srcEl.getAttribute("src") || srcEl.src || "").trim();
        }
      } catch (_) {}
    }
    const currentSrc = String(m.currentSrc || "").trim();
    const readyState = Number.isFinite(Number(m.readyState)) ? Math.max(0, Math.min(255, Math.floor(Number(m.readyState)))) : 0;
    const networkState = Number.isFinite(Number(m.networkState)) ? Math.max(0, Math.min(255, Math.floor(Number(m.networkState)))) : 0;
    let errorCode = null;
    let errorMessage = null;
    try {
      if (m.error) {
        const ec = Number(m.error.code);
        if (Number.isFinite(ec) && ec > 0) {
          errorCode = Math.max(0, Math.min(255, Math.floor(ec)));
        }
        const rawMsg = m.error.message ? String(m.error.message).trim() : "";
        if (rawMsg) {
          errorMessage = rawMsg.slice(0, 300);
        } else if (errorCode !== null) {
          const names = { 1: "MEDIA_ERR_ABORTED", 2: "MEDIA_ERR_NETWORK", 3: "MEDIA_ERR_DECODE", 4: "MEDIA_ERR_SRC_NOT_SUPPORTED" };
          errorMessage = names[errorCode] || null;
        }
      }
    } catch (_) {}
    const paused = Boolean(m.paused);
    const durRaw = Number(m.duration);
    const durationSecs = (typeof m.duration === "number" && Number.isFinite(durRaw) && durRaw >= 0) ? durRaw : null;
    const videoWidth = tag === "video" && Number.isFinite(Number(m.videoWidth)) ? Math.max(0, Math.floor(Number(m.videoWidth))) : 0;
    const videoHeight = tag === "video" && Number.isFinite(Number(m.videoHeight)) ? Math.max(0, Math.floor(Number(m.videoHeight))) : 0;
    collectedMedia.push({
      el: m,
      ox,
      oy,
      tag,
      src,
      current_src: currentSrc,
      ready_state: readyState,
      network_state: networkState,
      error_code: errorCode,
      error_message: errorMessage,
      paused,
      duration_secs: durationSecs,
      video_width: videoWidth,
      video_height: videoHeight,
      in_shadow_dom: Boolean(inShadow)
    });
  }

  function collectFromRoot(container, ox, oy, depth, inShadow) {
    if (!container || depth > 10 || collected.length >= 900) return;
    let matchedNodes = [];
    try {
      matchedNodes = Array.from(container.querySelectorAll(INTERACTIVE_SELECTOR));
    } catch (_) {
      matchedNodes = [];
    }
    for (const el of matchedNodes) {
      if (seen.has(el)) continue;
      if (!isActionableCandidate(el)) continue;
      pushCollected(el, ox, oy, false);
      if (collected.length >= 900) break;
    }

    // Capture `<video>` / `<audio>` elements for media/playback diagnostics.
    try {
      const mediaNodes = container.querySelectorAll("video, audio");
      for (const m of mediaNodes) {
        if (collectedMedia.length >= 32) break;
        pushMediaElement(m, ox, oy, inShadow);
      }
    } catch (_) {}

    // Also capture custom clickable items (e.g. framework-free dropdown <li> or cursor:pointer options)
    // inside any currently visible overlay/popup container.
    try {
      const ovRoots = container.querySelectorAll(OVERLAY_CONTAINER_MATCH + ', [role="listbox"], [role="menu"]');
      for (const ov of ovRoots) {
        if (collected.length >= 900) break;
        const ovRect = typeof ov.getBoundingClientRect === "function" ? ov.getBoundingClientRect() : null;
        if (!isElementVisible(ov, ovRect)) continue;
        const cands = ov.querySelectorAll("li, tr, [data-value]");
        const cap = Math.min(cands.length, 80);
        for (let i = 0; i < cap && collected.length < 900; i++) {
          const item = cands[i];
          if (seen.has(item)) continue;
          const txt = cleanElementText(item);
          if (!txt || txt.length > 140) continue;
          pushCollected(item, ox, oy, true);
        }
      }
    } catch (_) {}

    // Traverse open Shadow DOM roots and same-origin iframes
    let allDesc = [];
    try {
      allDesc = Array.from(container.querySelectorAll("*"));
    } catch (_) {
      allDesc = [];
    }
    for (const node of allDesc) {
      if (collected.length >= 900 && collectedMedia.length >= 32) break;
      if (node.shadowRoot) {
        collectFromRoot(node.shadowRoot, ox, oy, depth + 1, true);
      }
      if (String(node.tagName || "").toLowerCase() === "iframe") {
        try {
          const fdoc = node.contentDocument;
          if (fdoc && fdoc.body) {
            const fr = typeof node.getBoundingClientRect === "function" ? node.getBoundingClientRect() : { x: 0, y: 0 };
            let padX = Number(node.clientLeft || 0);
            let padY = Number(node.clientTop || 0);
            try {
              const fwin = (node.ownerDocument && node.ownerDocument.defaultView) || window;
              const fst = fwin && fwin.getComputedStyle ? fwin.getComputedStyle(node) : null;
              if (fst) {
                padX += parseFloat(fst.paddingLeft || "0") || 0;
                padY += parseFloat(fst.paddingTop || "0") || 0;
              }
            } catch (_) {}
            collectFromRoot(fdoc.body, ox + Number(fr.x || 0) + padX, oy + Number(fr.y || 0) + padY, depth + 1, inShadow);
          }
        } catch (_) {}
      }
    }
  }

  // Transient events and inline errors are collected out-of-band inside the dedicated isolated
  // observer world + host CDP Network/Log listeners (never read from spoofable webpage Main World).
  const transient_events = [];
  const inline_errors = [];
  const observer_seq = 0;

  // Strictly read-only extraction: NEVER mutates live DOM Text nodes (which breaks streaming
  // Angular/Lit/React SPAs like Gemini) and avoids forced synchronous `innerText` reflow storms.
  let textExcerpt = root ? extractReadOnlyRedactedText(root, 12000) : "";

  if (root) {
    collectFromRoot(root, 0, 0, 0, false);
    // Also ensure active overlay portals appended directly under document.body are captured even when rootSel is narrowed.
    if (rootSel && document.body && root !== document.body) {
      try {
        const portals = document.querySelectorAll(OVERLAY_CONTAINER_MATCH + ', [role="menu"], [role="listbox"], [role="dialog"], dialog[open]');
        for (const p of portals) {
          collectFromRoot(p, 0, 0, 1, false);
        }
      } catch (_) {}
    }
  }

  collected.sort((a, b) => (a.tier - b.tier) || (a.order - b.order));
  const filteredItems = viewportOnly ? collected.filter((item) => item.inVp || item.inOv) : collected;
  const selectedItems = (filteredItems.length > 0 ? filteredItems : collected).slice(0, 220);

  const prevRev = (window.__fabushiSnapshot && Number(window.__fabushiSnapshot.rev)) || 0;
  const nextRev = prevRev + 1;
  const refMap = new Map();
  const elToRef = new WeakMap();
  let redactedCount = 0;
  const leakedStrings = [];

  const interactive_elements = selectedItems.map((item, idx) => {
    const el = item.el;
    const refId = "el_" + (idx + 1);
    refMap.set(refId, { el, ox: item.ox, oy: item.oy });
    try { elToRef.set(el, refId); } catch (_) {}

    const sensitive = isSensitiveField(el);
    if (sensitive) {
      redactedCount += 1;
      const sv = typeof el.value === "string" ? el.value.trim() : "";
      if (sv.length >= 3) leakedStrings.push(sv);
      const st = String(el.textContent || "").trim();
      if (st.length >= 3) leakedStrings.push(st);
    }
    const frameOrigin = (el.ownerDocument && el.ownerDocument.location && el.ownerDocument.location.origin) || pageOrigin || null;
    const tag = String(el.tagName || "").toLowerCase();
    const rawVal = typeof el.value === "string" ? el.value : null;
    const value = sensitive ? "[REDACTED]" : (rawVal !== null ? rawVal.slice(0, 500) : null);
    const baseText = cleanElementText(el).slice(0, 200);
    const elemText = item.hoverReveal
      ? (baseText ? (baseText + " [hover-reveal]").slice(0, 200) : "[hover-reveal]")
      : baseText;
    const text = sensitive ? "[REDACTED]" : elemText;
    const ariaLabel = item.hoverReveal
      ? (el.getAttribute("aria-label") || el.getAttribute("title") || el.getAttribute("data-tooltip") || el.getAttribute("mattooltip") || null)
      : el.getAttribute("aria-label");
    const disabled = Boolean(el.disabled) || el.getAttribute("aria-disabled") === "true" || (el.classList && (el.classList.contains("is-disabled") || el.classList.contains("ant-select-item-option-disabled")));
    const readonly = Boolean(el.readOnly) || el.getAttribute("aria-readonly") === "true";
    const expAttr = el.getAttribute("aria-expanded");
    const expanded = expAttr === "true" ? true : (expAttr === "false" ? false : null);
    const selAttr = el.getAttribute("aria-selected") || el.getAttribute("aria-checked") || el.getAttribute("aria-pressed");
    const selected = selAttr === "true" ? true : (selAttr === "false" ? false : (el.classList && (el.classList.contains("selected") || el.classList.contains("is-active") || el.classList.contains("ant-select-item-option-selected")) ? true : null));
    let options = [];
    if (tag === "select" && !sensitive && el.options) {
      options = Array.from(el.options).slice(0, 24).map((o) => String(o.textContent || o.label || o.value || "").replace(/\s+/g, " ").trim()).filter(Boolean);
    }
    let hrefHint = null;
    if (tag === "a" && !sensitive) {
      const rawHref = String(el.getAttribute("href") || "").trim();
      if (rawHref && !rawHref.startsWith("javascript:")) {
        if (rawHref.length <= 512) {
          hrefHint = "loc=href:" + rawHref;
        } else {
          try {
            const parsedHref = new URL(rawHref, window.location.href);
            const prefix = (parsedHref.origin && parsedHref.origin !== "null" ? parsedHref.origin : "") + (parsedHref.pathname || "");
            hrefHint = "loc=href:" + (prefix && prefix.length <= 512 ? prefix : rawHref.slice(0, 512));
          } catch (_) {
            hrefHint = "loc=href:" + rawHref.slice(0, 512);
          }
        }
      }
    }

    return {
      ref_id: refId,
      tag,
      input_type: el.getAttribute("type") || (typeof el.type === "string" ? el.type : null),
      name: el.getAttribute("name"),
      id: el.getAttribute("id"),
      aria_label: ariaLabel,
      placeholder: el.getAttribute("placeholder"),
      test_id: el.getAttribute("data-testid"),
      role: el.getAttribute("role"),
      autocomplete: el.getAttribute("autocomplete"),
      text,
      value,
      is_password: sensitive,
      selector: cssPath(el),
      frame_origin: frameOrigin,
      rect: item.rect,
      in_overlay: item.inOv,
      in_viewport: item.inVp,
      disabled,
      readonly,
      expanded,
      selected,
      options,
      stable_locator: hrefHint
    };
  });

  const media_elements = collectedMedia.map((m, idx) => {
    let mediaRefId = elToRef.get(m.el) || null;
    if (!mediaRefId) {
      mediaRefId = "media_" + (idx + 1);
      refMap.set(mediaRefId, { el: m.el, ox: m.ox, oy: m.oy });
    }
    return {
      ref_id: mediaRefId,
      tag: m.tag,
      src: m.src,
      current_src: m.current_src,
      ready_state: m.ready_state,
      network_state: m.network_state,
      error_code: m.error_code,
      error_message: m.error_message,
      paused: m.paused,
      duration_secs: m.duration_secs,
      video_width: m.video_width,
      video_height: m.video_height,
      in_shadow_dom: m.in_shadow_dom
    };
  });

  try {
    window.__fabushiSnapshot = { rev: nextRev, refs: refMap };
  } catch (_) {}

  if (leakedStrings.length > 0 && textExcerpt) {
    for (const s of leakedStrings) {
      if (s && textExcerpt.includes(s)) {
        textExcerpt = textExcerpt.split(s).join("[REDACTED]");
      }
    }
  }

  return JSON.stringify({
    url: pageUrl,
    origin: pageOrigin,
    title,
    text_excerpt: textExcerpt,
    interactive_elements,
    media_elements,
    redacted_field_count: redactedCount,
    viewport: {
      width: vw,
      height: vh,
      device_pixel_ratio: dpr
    },
    transient_events,
    inline_errors,
    observer_seq,
    snapshot_rev: nextRev,
    scroll_y: scrollY,
    page_height: pageHeight
  });
})()"####;
    Ok(format!(
        "(() => {{\n  const rootSel = {root_json};\n  const rootRef = {root_ref_json};\n  const viewportOnly = {viewport_only_flag};\n{script_body}"
    ))
}

#[derive(Deserialize)]
struct RawBrowserSnapshot {
    #[serde(default)]
    url: String,
    #[serde(default)]
    origin: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    text_excerpt: String,
    #[serde(default)]
    interactive_elements: Vec<RawDomNodeSnapshot>,
    #[serde(default)]
    media_elements: Vec<BrowserMediaElementInfo>,
    #[serde(default)]
    redacted_field_count: usize,
    #[serde(default)]
    viewport: Option<ViewportMetrics>,
    #[serde(default)]
    transient_events: Vec<BrowserTransientEvent>,
    #[serde(default)]
    inline_errors: Vec<String>,
    #[serde(default)]
    active_dialog: Option<String>,
    #[serde(default)]
    observer_seq: u64,
    #[serde(default)]
    snapshot_rev: u64,
    #[serde(default)]
    scroll_y: f64,
    #[serde(default)]
    page_height: f64,
}

#[derive(Deserialize)]
struct RawDomNodeSnapshot {
    ref_id: String,
    tag: String,
    #[serde(default)]
    input_type: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    aria_label: Option<String>,
    #[serde(default)]
    placeholder: Option<String>,
    #[serde(default)]
    test_id: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    autocomplete: Option<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    is_password: bool,
    selector: String,
    #[serde(default)]
    frame_origin: Option<String>,
    #[serde(default)]
    rect: Option<ElementRect>,
    #[serde(default)]
    in_overlay: bool,
    #[serde(default)]
    in_viewport: bool,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    readonly: bool,
    #[serde(default)]
    expanded: Option<bool>,
    #[serde(default)]
    selected: Option<bool>,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    backend_node_id: Option<i64>,
    #[serde(default)]
    frame_id: Option<String>,
    #[serde(default)]
    stable_locator: Option<String>,
}

fn sanitize_media_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let cleaned = if let Ok(mut parsed) = url::Url::parse(trimmed) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
        }
        parsed.to_string()
    } else {
        trimmed.to_string()
    };
    let cap = if cleaned.to_ascii_lowercase().starts_with("data:") {
        512
    } else {
        2048
    };
    cleaned.chars().take(cap).collect()
}

fn sanitize_snapshot(raw: RawBrowserSnapshot) -> BrowserSnapshot {
    let mut redacted_count = 0usize;
    let mut elements = Vec::with_capacity(raw.interactive_elements.len());
    let mut text_excerpt = raw.text_excerpt;
    let mut transient_events = raw.transient_events;
    let mut inline_errors = raw.inline_errors;
    let mut redact_needles: Vec<String> = Vec::new();
    let mut seen_needles: HashSet<String> = HashSet::new();

    for node in raw.interactive_elements {
        let sensitive = is_sensitive_dom_node(&node);
        if sensitive {
            let trimmed_text = node.text.trim();
            if trimmed_text.len() >= 4
                && trimmed_text != "[REDACTED]"
                && seen_needles.insert(trimmed_text.to_string())
            {
                redact_needles.push(trimmed_text.to_string());
            }
            if let Some(raw_val) = node.value.as_deref().map(str::trim) {
                if raw_val.len() >= 4
                    && raw_val != "[REDACTED]"
                    && seen_needles.insert(raw_val.to_string())
                {
                    redact_needles.push(raw_val.to_string());
                }
            }
        }
        let value = if sensitive {
            redacted_count += 1;
            Some("[REDACTED]".to_string())
        } else {
            node.value
        };
        let text = if sensitive {
            "[REDACTED]".to_string()
        } else {
            node.text
        };

        elements.push(DomNodeSnapshot {
            ref_id: node.ref_id,
            tag: node.tag,
            input_type: node.input_type,
            name: node.name,
            id: node.id,
            aria_label: node.aria_label,
            placeholder: node.placeholder,
            test_id: node.test_id,
            role: node.role,
            text,
            value,
            is_password: sensitive,
            selector: node.selector,
            frame_origin: node.frame_origin,
            rect: node.rect,
            in_overlay: node.in_overlay,
            in_viewport: node.in_viewport,
            disabled: node.disabled,
            readonly: node.readonly,
            expanded: node.expanded,
            selected: node.selected,
            options: if sensitive { Vec::new() } else { node.options },
            backend_node_id: node.backend_node_id,
            frame_id: node.frame_id,
            session_id: None,
            stable_locator: if sensitive {
                None
            } else {
                node.stable_locator.map(|loc| {
                    if let Some(href) = loc.strip_prefix("loc=href:") {
                        format!("loc=href:{}", crate::host_facts::redact_sensitive_url(href))
                    } else {
                        loc
                    }
                })
            },
        });
    }

    let mut media_elements: Vec<BrowserMediaElementInfo> = raw
        .media_elements
        .into_iter()
        .take(32)
        .map(|mut m| {
            m.tag = m.tag.trim().to_ascii_lowercase();
            m.src = sanitize_media_url(&m.src);
            m.current_src = sanitize_media_url(&m.current_src);
            m.duration_secs = m.duration_secs.filter(|d| d.is_finite() && *d >= 0.0);
            m.error_message = m
                .error_message
                .map(|s| s.trim().chars().take(300).collect::<String>())
                .filter(|s| !s.is_empty());
            m
        })
        .collect();

    // Apply deduplicated redaction needles only when actually present to avoid O(N*M) allocations.
    for needle in &redact_needles {
        if text_excerpt.contains(needle.as_str()) {
            text_excerpt = text_excerpt.replace(needle.as_str(), "[REDACTED]");
        }
        for ev in &mut transient_events {
            if ev.text.contains(needle.as_str()) {
                ev.text = ev.text.replace(needle.as_str(), "[REDACTED]");
            }
        }
        for err in &mut inline_errors {
            if err.contains(needle.as_str()) {
                *err = err.replace(needle.as_str(), "[REDACTED]");
            }
        }
        for media in &mut media_elements {
            if let Some(ref mut msg) = media.error_message {
                if msg.contains(needle.as_str()) {
                    *msg = msg.replace(needle.as_str(), "[REDACTED]");
                }
            }
        }
    }

    let origin = NormalizedOrigin::parse(&raw.origin)
        .or_else(|_| NormalizedOrigin::parse(&raw.url))
        .map(|o| o.as_str().to_string())
        .unwrap_or(raw.origin);

    BrowserSnapshot {
        url: raw.url,
        origin,
        title: raw.title,
        text_excerpt,
        interactive_elements: elements,
        redacted_field_count: redacted_count.max(raw.redacted_field_count),
        viewport: raw.viewport,
        recent_downloads: Vec::new(),
        transient_events,
        inline_errors,
        active_dialog: raw.active_dialog,
        observer_seq: raw.observer_seq,
        snapshot_rev: raw.snapshot_rev,
        scope: crate::types::SnapshotScope::Viewport,
        viewport_overflow_hint: None,
        compact_tree: None,
        media_elements,
        unsupported_video: None,
    }
}

fn is_sensitive_dom_node(node: &RawDomNodeSnapshot) -> bool {
    if node.is_password {
        return true;
    }
    if node
        .input_type
        .as_deref()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("password"))
    {
        return true;
    }

    for candidate in [
        node.autocomplete.as_deref(),
        node.name.as_deref(),
        node.id.as_deref(),
        node.aria_label.as_deref(),
        node.placeholder.as_deref(),
        node.test_id.as_deref(),
        Some(node.selector.as_str()),
    ]
    .into_iter()
    .flatten()
    {
        if candidate.is_empty() {
            continue;
        }
        let lower = candidate.to_ascii_lowercase();
        if SENSITIVE_FIELD_MARKERS.iter().any(|m| lower.contains(m))
            || contains_word(&lower, "otp")
            || contains_word(&lower, "token")
            || contains_word(&lower, "pin")
        {
            return true;
        }
    }
    false
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| token == needle)
}

pub fn check_eval_exception(res: &Value, op_name: &str) -> Result<(), BotBrowserError> {
    if let Some(details) = res.get("exceptionDetails").filter(|v| !v.is_null()) {
        let msg = details
            .get("exception")
            .and_then(|e| e.get("description").or_else(|| e.get("value")))
            .and_then(|v| v.as_str())
            .or_else(|| details.get("text").and_then(|v| v.as_str()))
            .unwrap_or("unknown JS exception");
        return Err(BotBrowserError::Cdp(format!("{op_name}: JS exception: {msg}")));
    }
    Ok(())
}

pub(crate) fn extract_eval_value(res: &Value) -> Option<&Value> {
    res.get("result")
        .and_then(|r| r.get("value"))
        .or_else(|| res.get("value"))
}

pub(crate) fn parse_eval_json<T: for<'de> Deserialize<'de>>(
    res: &Value,
    op_name: &str,
) -> Result<T, BotBrowserError> {
    check_eval_exception(res, op_name)?;
    let val = extract_eval_value(res)
        .ok_or_else(|| BotBrowserError::Cdp(format!("{op_name}: missing Runtime.evaluate result")))?;
    if let Some(json_str) = val.as_str() {
        serde_json::from_str::<T>(json_str)
            .map_err(|e| BotBrowserError::Cdp(format!("{op_name}: invalid JSON payload: {e}")))
    } else {
        serde_json::from_value::<T>(val.clone())
            .map_err(|e| BotBrowserError::Cdp(format!("{op_name}: unexpected result shape: {e}")))
    }
}

pub(crate) fn decode_screenshot_png(res: &Value) -> Result<Vec<u8>, BotBrowserError> {
    let b64 = res
        .get("data")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BotBrowserError::Cdp("Page.captureScreenshot missing base64 'data'".to_string())
        })?;
    if b64.len() > MAX_SCREENSHOT_BASE64_BYTES {
        return Err(BotBrowserError::Cdp(format!(
            "Page.captureScreenshot payload exceeded {MAX_SCREENSHOT_BASE64_BYTES} byte limit ({} bytes)",
            b64.len()
        )));
    }
    BASE64_STANDARD
        .decode(b64)
        .map_err(|e| BotBrowserError::Cdp(format!("invalid screenshot base64: {e}")))
}

pub(crate) fn crop_element_png_if_needed(
    raw_png: Vec<u8>,
    rect: &ElementRect,
    viewport_width: f64,
    _viewport_height: f64,
) -> Result<Vec<u8>, BotBrowserError> {
    // Check PNG IHDR header dimensions BEFORE decompressing full RGBA pixels to prevent
    // decompression-bomb OOM and skip decoding entirely when CDP already returned a cropped clip.
    let (img_w, img_h) = validate_png_dimensions(&raw_png, "crop_element_png_if_needed")?;
    let dpr = if rect.device_pixel_ratio.is_finite() && rect.device_pixel_ratio > 0.0 {
        rect.device_pixel_ratio
    } else {
        1.0
    };

    let near_1x =
        (img_w as f64 - rect.width).abs() <= 2.0 && (img_h as f64 - rect.height).abs() <= 2.0;
    let near_dpr = (img_w as f64 - rect.width * dpr).abs() <= 2.0 * dpr
        && (img_h as f64 - rect.height * dpr).abs() <= 2.0 * dpr;
    let looks_full_viewport_1x =
        viewport_width > 0.0 && (img_w as f64 - viewport_width).abs() <= 2.0 && rect.width < viewport_width - 4.0;

    if (near_1x || (dpr > 1.0 && near_dpr)) && !looks_full_viewport_1x {
        return Ok(raw_png);
    }

    let img = image::load_from_memory_with_format(&raw_png, ImageFormat::Png)
        .map_err(|e| BotBrowserError::Cdp(format!("failed to decode screenshot PNG: {e}")))?;
    let (img_w, img_h) = img.dimensions();

    let scale = if viewport_width > 0.0 {
        let ratio = img_w as f64 / viewport_width;
        if dpr > 1.0 && (ratio - dpr).abs() < 0.25 {
            dpr
        } else if (ratio - 1.0).abs() < 0.25 {
            1.0
        } else if ratio > 0.5 {
            ratio
        } else {
            1.0
        }
    } else if dpr > 1.0
        && ((rect.x + rect.width) * dpr) <= img_w as f64 + 2.0
        && ((rect.y + rect.height) * dpr) <= img_h as f64 + 2.0
    {
        dpr
    } else {
        1.0
    };

    let crop_x = (rect.x * scale).round().max(0.0) as u32;
    let crop_y = (rect.y * scale).round().max(0.0) as u32;
    let mut crop_w = (rect.width * scale).round().max(1.0) as u32;
    let mut crop_h = (rect.height * scale).round().max(1.0) as u32;

    if crop_x >= img_w || crop_y >= img_h {
        return Err(BotBrowserError::Cdp(format!(
            "element crop origin ({crop_x}, {crop_y}) is outside screenshot bounds ({img_w}x{img_h})"
        )));
    }
    crop_w = crop_w.min(img_w - crop_x);
    crop_h = crop_h.min(img_h - crop_y);

    let cropped = img.crop_imm(crop_x, crop_y, crop_w, crop_h);
    let mut out = Cursor::new(Vec::new());
    cropped
        .write_to(&mut out, ImageFormat::Png)
        .map_err(|e| BotBrowserError::Cdp(format!("failed to encode cropped PNG: {e}")))?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod stealth_removal_tests {
    use super::*;
    use std::sync::Mutex;

    struct CaptureTransport {
        calls: Mutex<Vec<(String, Value)>>,
    }

    #[async_trait]
    impl CdpTransport for CaptureTransport {
        async fn send_command(
            &self,
            method: &str,
            params: Value,
        ) -> Result<Value, BotBrowserError> {
            self.calls
                .lock()
                .expect("capture lock")
                .push((method.to_string(), params));
            Ok(json!({}))
        }

        async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
            Ok("ws://127.0.0.1:9222/devtools/page/test".to_string())
        }
    }

    #[tokio::test]
    async fn configure_desktop_viewport_does_not_spoof_ua_or_webdriver() {
        let transport = Arc::new(CaptureTransport {
            calls: Mutex::new(Vec::new()),
        });
        let bridge = CdpBridge::new(transport.clone());

        bridge
            .configure_desktop_viewport_and_locale(1280, 800, "zh-CN")
            .await;

        let calls = transport.calls.lock().expect("capture lock");
        assert!(
            !calls.iter().any(|(m, _)| m == "Emulation.setUserAgentOverride"),
            "must not override User-Agent to hide headless automation"
        );
        assert!(
            !calls.iter().any(|(m, _)| m == "Runtime.evaluate"),
            "must not probe userAgent for UA spoofing"
        );
        let new_doc_calls: Vec<&Value> = calls
            .iter()
            .filter(|(m, _)| m == "Page.addScriptToEvaluateOnNewDocument")
            .map(|(_, p)| p)
            .collect();
        assert_eq!(
            new_doc_calls.len(),
            1,
            "only FABUSHI_OBSERVER_BOOT_JS should be registered on new document"
        );
        let new_doc_script = new_doc_calls[0]
            .get("source")
            .and_then(|v| v.as_str())
            .expect("source string");
        assert_eq!(new_doc_script, crate::observer::FABUSHI_OBSERVER_BOOT_JS);
        assert_eq!(
            new_doc_calls[0].get("worldName").and_then(|v| v.as_str()),
            Some(crate::observer::FABUSHI_OBSERVER_ISOLATED_WORLD_NAME),
            "observer boot script MUST run in an isolated world, never webpage main world"
        );
        assert!(
            !new_doc_script.contains("webdriver"),
            "boot script must not spoof automation webdriver flag"
        );
        assert!(
            !new_doc_script.contains("window.fetch ="),
            "observer boot script must not monkey-patch main-world window.fetch"
        );
        assert!(
            !new_doc_script.contains("XMLHttpRequest.prototype.open ="),
            "observer boot script must not monkey-patch main-world XMLHttpRequest"
        );
    }

    #[test]
    fn hardening_validate_cdp_and_frame_parser_and_observer_binary_search() {
        // 1. Fail-fast empty CDP method
        assert!(matches!(
            validate_cdp_command("   ", &json!({})),
            Err(BotBrowserError::PermissionDenied(_))
        ));

        // 2. O(log N) HostCdpObserverBuffer::events_since + limit tail slicing
        let mut buf = HostCdpObserverBuffer::new();
        for i in 1..=10 {
            buf.push("toast", "info", &format!("msg-{i}"), "test");
        }
        let tail = buf.events_since(3, 4);
        assert_eq!(tail.len(), 4);
        assert_eq!(tail.first().map(|e| e.seq), Some(7));
        assert_eq!(tail.last().map(|e| e.seq), Some(10));
        assert!(buf.events_since(10, 4).is_empty());
        assert!(buf.events_since(0, 0).is_empty());

        // 3. Structured frame parser distinguishes Matched, EventOrOther, Malformed
        assert!(matches!(
            parse_cdp_response_frame(b"not-json{", 1, "Page.getFrameTree", None),
            Ok(CdpFrameParse::Malformed(_))
        ));
        assert!(matches!(
            parse_cdp_response_frame(b"123", 1, "Page.getFrameTree", None),
            Ok(CdpFrameParse::Malformed(_))
        ));
        assert!(matches!(
            parse_cdp_response_frame(br#"{"id":1,"result":{"ok":true}}"#, 1, "Page.getFrameTree", None),
            Ok(CdpFrameParse::Matched(_))
        ));

        // 4. PNG header validator blocks corrupt and zero/oversized headers before pixel decode
        assert!(validate_png_dimensions(b"not-a-png", "test").is_err());
        // Crafted PNG IHDR claiming 65535 x 65535 pixels (> 64M pixel decompression bomb)
        let mut bomb_ihdr = Vec::new();
        bomb_ihdr.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        bomb_ihdr.extend_from_slice(&13u32.to_be_bytes());
        bomb_ihdr.extend_from_slice(b"IHDR");
        bomb_ihdr.extend_from_slice(&65535u32.to_be_bytes());
        bomb_ihdr.extend_from_slice(&65535u32.to_be_bytes());
        bomb_ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        bomb_ihdr.extend_from_slice(&0xb605_d950u32.to_be_bytes());
        bomb_ihdr.extend_from_slice(&[0, 0, 0, 0, b'I', b'D', b'A', b'T', 0x35, 0xAF, 0x06, 0x1E]);
        bomb_ihdr.extend_from_slice(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]);
        let err = validate_png_dimensions(&bomb_ihdr, "test").unwrap_err();
        assert!(err.to_string().contains("exceed safe limits"), "got: {err}");
    }

    #[tokio::test]
    async fn hardening_bridge_and_ws_transport_fail_fast_validation() {
        let transport = Arc::new(CaptureTransport {
            calls: Mutex::new(Vec::new()),
        });
        let bridge = CdpBridge::new(transport);

        assert!(bridge.click_selector("   ").await.is_err());
        assert!(bridge.click_coords(f64::NAN, 10.0).await.is_err());
        assert!(bridge.hover_coords(10.0, f64::INFINITY).await.is_err());
        assert!(bridge.capture_element_png("").await.is_err());

        let ws_empty = WsCdpTransport::new("   ");
        assert!(ws_empty.resolve_ws_target().await.is_err());
        let ws_bad_scheme = WsCdpTransport::new("ftp://127.0.0.1:9222");
        assert!(ws_bad_scheme.resolve_ws_target().await.is_err());
    }

    #[test]
    fn snapshot_js_clear_js_and_sanitization_handle_media_shadow_hover_and_long_hrefs() {
        // 1. CLEAR_FOCUSED_INPUT_JS guards contenteditable against smashing empty block markup.
        assert!(CLEAR_FOCUSED_INPUT_JS.contains("hasVisibleText"));

        // 2. Snapshot capture JS pierces Shadow DOM to depth 10, extracts media, hover-reveal, and 512-char hrefs.
        let snap_js = build_capture_snapshot_js_with_options(None, None, false).unwrap();
        assert!(snap_js.contains("depth > 10"));
        assert!(snap_js.contains("isHoverRevealActionable"));
        assert!(snap_js.contains("[hover-reveal]"));
        assert!(snap_js.contains("querySelectorAll(\"video, audio\")"));
        assert!(snap_js.contains("rawHref.length <= 512"));

        // 3. sanitize_snapshot preserves media elements, strips URL credentials, drops non-finite duration,
        //    and AX fusion surfaces media + unsupported_video in compact_tree.
        let raw: RawBrowserSnapshot = serde_json::from_value(json!({
            "url": "https://gemini.google.com/app",
            "origin": "https://gemini.google.com",
            "title": "Gemini",
            "text_excerpt": "Generated video ready",
            "interactive_elements": [],
            "media_elements": [
                {
                    "ref_id": "media_1",
                    "tag": "VIDEO",
                    "src": "https://user:pass@contribution.usercontent.google.com/v.mp4",
                    "current_src": "https://contribution.usercontent.google.com/v.mp4?token=secret_tok",
                    "ready_state": 0,
                    "network_state": 3,
                    "error_code": 4,
                    "error_message": "MEDIA_ERR_SRC_NOT_SUPPORTED",
                    "paused": true,
                    "duration_secs": null,
                    "video_width": 0,
                    "video_height": 0,
                    "in_shadow_dom": true
                }
            ]
        }))
        .unwrap();
        let mut snap = sanitize_snapshot(raw);
        assert_eq!(snap.media_elements.len(), 1);
        assert_eq!(snap.media_elements[0].tag, "video");
        assert!(!snap.media_elements[0].src.contains("user:pass"));
        assert!(snap.media_elements[0].in_shadow_dom);
        assert_eq!(snap.media_elements[0].error_code, Some(4));

        snap.unsupported_video = Some(crate::types::BrowserUnsupportedVideoInfo {
            src: "https://contribution.usercontent.google.com/v.mp4?token=secret_tok".into(),
            page_url: "https://gemini.google.com/app".into(),
            codec_hint: "video/mp4".into(),
            reason: "H.264/AAC codec unavailable".into(),
        });

        crate::snapshot_v2::fuse_ax_tree_with_snapshot(&mut snap, &[], Some("main"), true, true);
        let tree = snap.compact_tree.as_deref().expect("compact_tree");
        assert!(tree.contains("video ") && tree.contains("err=4:MEDIA_ERR_SRC_NOT_SUPPORTED"));
        assert!(tree.contains("shadow"));
        assert!(tree.contains("unsupported_video"));
        assert!(!tree.contains("secret_tok"));

        let fenced = snap.render_untrusted_fenced_payload();
        assert!(!fenced.contains("secret_tok"));
    }
}
