use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use futures::{SinkExt, StreamExt};
use image::{GenericImageView, ImageFormat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, RwLock};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use zeroize::Zeroizing;

use crate::types::{
    BotBrowserError, BrowserCookie, BrowserSnapshot, BrowserTransientEvent, DecryptedSecret,
    DomNodeSnapshot, ElementRect, NormalizedClickPoint, NormalizedOrigin, ViewportMetrics,
};

const DEFAULT_CDP_COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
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

#[async_trait]
pub trait CdpTransport: Send + Sync {
    async fn send_command(&self, method: &str, params: Value) -> Result<Value, BotBrowserError>;
    async fn current_endpoint(&self) -> Result<String, BotBrowserError>;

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
}

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct WsConn {
    stream: WsStream,
    session_id: Option<String>,
}

struct ResolvedWsTarget {
    ws_url: String,
    needs_target_attach: bool,
}

pub struct WsCdpTransport {
    endpoint: String,
    http_client: reqwest::Client,
    command_timeout: Duration,
    next_id: AtomicU64,
    ws_conn: Mutex<Option<WsConn>>,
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
            endpoint: endpoint.into().trim_end_matches('/').to_string(),
            http_client,
            command_timeout,
            next_id: AtomicU64::new(1),
            ws_conn: Mutex::new(None),
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    async fn resolve_ws_target(&self) -> Result<ResolvedWsTarget, BotBrowserError> {
        if self.endpoint.starts_with("ws://") || self.endpoint.starts_with("wss://") {
            let needs_target_attach = self.endpoint.contains("/devtools/browser");
            return Ok(ResolvedWsTarget {
                ws_url: self.endpoint.clone(),
                needs_target_attach,
            });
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
                if let Ok(body) = version_resp.json::<Value>().await {
                    if let Some(ws_url) = body
                        .as_object()
                        .and_then(|obj| obj.get("webSocketDebuggerUrl"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        return Ok(ResolvedWsTarget {
                            ws_url: ws_url.to_string(),
                            needs_target_attach: ws_url.contains("/devtools/browser"),
                        });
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
            let targets: Value = list_resp.json().await.map_err(|e| {
                BotBrowserError::Io(format!("failed to parse CDP /json/list JSON: {e}"))
            })?;
            if let Some(ws_url) = extract_ws_url_from_list(&targets) {
                return Ok(ResolvedWsTarget {
                    ws_url,
                    needs_target_attach: false,
                });
            }
        }

        Err(BotBrowserError::Cdp(format!(
            "no page target with webSocketDebuggerUrl found at {}",
            self.endpoint
        )))
    }

    async fn connect_ws(&self) -> Result<WsConn, BotBrowserError> {
        let resolved = self.resolve_ws_target().await?;
        let (mut stream, _) =
            tokio::time::timeout(self.command_timeout, connect_async(&resolved.ws_url))
                .await
                .map_err(|_| BotBrowserError::SidecarTimeout {
                    method: "ws_connect".to_string(),
                    timeout_ms: self.command_timeout.as_millis() as u64,
                })?
                .map_err(|e| {
                    BotBrowserError::Io(format!(
                        "CDP WebSocket connect failed at {}: {e}",
                        resolved.ws_url
                    ))
                })?;

        let session_id = if resolved.needs_target_attach {
            Some(
                attach_or_create_page_session(&mut stream, &self.next_id, self.command_timeout)
                    .await?,
            )
        } else {
            None
        };

        Ok(WsConn { stream, session_id })
    }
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

async fn attach_or_create_page_session(
    stream: &mut WsStream,
    next_id: &AtomicU64,
    command_timeout: Duration,
) -> Result<String, BotBrowserError> {
    let targets = send_raw_cdp_on_stream(
        stream,
        next_id,
        command_timeout,
        "Target.getTargets",
        json!({}),
        None,
    )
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
            let created = send_raw_cdp_on_stream(
                stream,
                next_id,
                command_timeout,
                "Target.createTarget",
                json!({ "url": "about:blank" }),
                None,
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

    let attached = send_raw_cdp_on_stream(
        stream,
        next_id,
        command_timeout,
        "Target.attachToTarget",
        json!({ "targetId": target_id, "flatten": true }),
        None,
    )
    .await?;

    attached
        .get("sessionId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| BotBrowserError::Cdp("Target.attachToTarget missing sessionId".to_string()))
}

async fn send_raw_cdp_on_stream(
    stream: &mut WsStream,
    next_id: &AtomicU64,
    command_timeout: Duration,
    method: &str,
    params: Value,
    session_id: Option<&str>,
) -> Result<Value, BotBrowserError> {
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    let mut payload_obj = json!({
        "id": id,
        "method": method,
        "params": params,
    });
    if let (Some(sid), Some(map)) = (session_id, payload_obj.as_object_mut()) {
        if !method.starts_with("Target.") && !method.starts_with("Browser.") {
            map.insert("sessionId".to_string(), Value::String(sid.to_string()));
        }
    }
    let payload = payload_obj.to_string();

    stream.send(Message::Text(payload)).await.map_err(|err| {
        BotBrowserError::Io(format!("CDP WebSocket send failed for '{method}': {err}"))
    })?;

    let timeout_ms = command_timeout.as_millis() as u64;
    let read_res = tokio::time::timeout(command_timeout, async {
        loop {
            match stream.next().await {
                Some(Ok(Message::Text(txt))) => {
                    if let Some(parsed) = parse_cdp_response_frame(txt.as_bytes(), id, method)? {
                        return Ok(parsed);
                    }
                }
                Some(Ok(Message::Binary(bytes))) => {
                    if let Some(parsed) = parse_cdp_response_frame(&bytes, id, method)? {
                        return Ok(parsed);
                    }
                }
                Some(Ok(Message::Ping(data))) => {
                    stream.send(Message::Pong(data)).await.map_err(|e| {
                        BotBrowserError::Io(format!("CDP WebSocket pong send failed: {e}"))
                    })?;
                }
                Some(Ok(Message::Pong(_))) | Some(Ok(Message::Frame(_))) => {}
                Some(Ok(Message::Close(_))) => {
                    return Err(BotBrowserError::Io(format!(
                        "CDP WebSocket closed while waiting for '{method}'"
                    )));
                }
                Some(Err(e)) => {
                    return Err(BotBrowserError::Io(format!(
                        "CDP WebSocket read error for '{method}': {e}"
                    )));
                }
                None => {
                    return Err(BotBrowserError::Io(format!(
                        "CDP WebSocket EOF while waiting for '{method}'"
                    )));
                }
            }
        }
    })
    .await;

    match read_res {
        Ok(res) => res,
        Err(_) => Err(BotBrowserError::SidecarTimeout {
            method: method.to_string(),
            timeout_ms,
        }),
    }
}

#[async_trait]
impl CdpTransport for WsCdpTransport {
    async fn send_command(&self, method: &str, params: Value) -> Result<Value, BotBrowserError> {
        let mut guard = self.ws_conn.lock().await;

        // Reconnect once if a previously pooled WebSocket closed while idle, or lazy-attach if
        // a direct `/devtools/page/...` endpoint reports missing session page.
        for attempt in 0..2 {
            if guard.is_none() {
                *guard = Some(self.connect_ws().await?);
            }

            let conn = guard.as_mut().expect("ws_conn just initialized");
            let session_id = conn.session_id.clone();
            let res = send_raw_cdp_on_stream(
                &mut conn.stream,
                &self.next_id,
                self.command_timeout,
                method,
                params.clone(),
                session_id.as_deref(),
            )
            .await;

            match res {
                Ok(val) => return Ok(val),
                Err(BotBrowserError::Cdp(msg))
                    if attempt == 0 && conn.session_id.is_none() && msg.contains("No page") =>
                {
                    let sid = attach_or_create_page_session(
                        &mut conn.stream,
                        &self.next_id,
                        self.command_timeout,
                    )
                    .await?;
                    conn.session_id = Some(sid);
                }
                Err(err @ BotBrowserError::Io(_)) | Err(err @ BotBrowserError::SidecarTimeout { .. }) => {
                    *guard = None;
                    if attempt == 1 || matches!(err, BotBrowserError::SidecarTimeout { .. }) {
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

    async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
        Ok(self.endpoint.clone())
    }
}

fn parse_cdp_response_frame(
    raw: &[u8],
    expected_id: u64,
    method: &str,
) -> Result<Option<Value>, BotBrowserError> {
    let Ok(msg) = serde_json::from_slice::<Value>(raw) else {
        return Ok(None);
    };
    if msg.get("id").and_then(|v| v.as_u64()) != Some(expected_id) {
        return Ok(None);
    }
    if let Some(err) = msg.get("error").filter(|v| !v.is_null()) {
        return Err(BotBrowserError::Cdp(format!(
            "CDP error in '{method}': {err}"
        )));
    }
    Ok(Some(msg.get("result").cloned().unwrap_or_else(|| json!({}))))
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
        }
    }

    pub fn transport(&self) -> &Arc<dyn CdpTransport> {
        &self.transport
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

    pub async fn navigate(&self, url: &str) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        let res = self
            .transport
            .send_command("Page.navigate", json!({ "url": url }))
            .await?;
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

    pub async fn click_selector(&self, selector: &str) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.click_selector_internal(selector).await
    }

    pub async fn click_coords(&self, x: f64, y: f64) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.dispatch_mouse_click(x, y).await
    }

    pub async fn hover_coords(&self, x: f64, y: f64) -> Result<Value, BotBrowserError> {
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

    pub async fn send_guarded_command(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        self.transport.send_command(method, params).await
    }

    /// Dynamically resizes the active browser viewport via `Emulation.setDeviceMetricsOverride`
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
        self.transport
            .send_command(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": w,
                    "height": h,
                    "deviceScaleFactor": dpr,
                    "mobile": false
                }),
            )
            .await
            .map(|_| ())
    }

    /// Best-effort desktop viewport, locale, Accept-Language, and anti-headless stealth setup.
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
        let _ = self.transport.send_command("Page.enable", json!({})).await;
        let _ = self
            .transport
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

        let accept_lang = if locale.to_ascii_lowercase().starts_with("zh") {
            "zh-CN,zh;q=0.9,en;q=0.8"
        } else {
            "en-US,en;q=0.9,zh-CN;q=0.8"
        };
        let _ = self
            .transport
            .send_command("Emulation.setLocaleOverride", json!({ "locale": locale }))
            .await;
        let _ = self
            .transport
            .send_command(
                "Network.setExtraHTTPHeaders",
                json!({ "headers": { "Accept-Language": accept_lang } }),
            )
            .await;

        // Replace `HeadlessChrome` token with standard desktop Chrome UA when running headless Chrome.
        if let Ok(ua_res) = self
            .transport
            .send_command(
                "Runtime.evaluate",
                json!({ "expression": "navigator.userAgent", "returnByValue": true }),
            )
            .await
        {
            if let Some(ua) = ua_res
                .get("result")
                .and_then(|r| r.get("value"))
                .and_then(|v| v.as_str())
            {
                if ua.contains("HeadlessChrome") {
                    let clean_ua = ua.replace("HeadlessChrome", "Chrome");
                    let _ = self
                        .transport
                        .send_command(
                            "Emulation.setUserAgentOverride",
                            json!({
                                "userAgent": clean_ua,
                                "acceptLanguage": accept_lang
                            }),
                        )
                        .await;
                }
            }
        }
        let _ = self
            .transport
            .send_command(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({
                    "source": "try { Object.defineProperty(navigator, 'webdriver', { get: () => undefined }); } catch (_) {}"
                }),
            )
            .await;
        let _ = self
            .transport
            .send_command(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({
                    "source": crate::observer::FABUSHI_OBSERVER_BOOT_JS
                }),
            )
            .await;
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
        let _guard = self.acquire_public_guard()?;
        let res = self
            .transport
            .send_command(
                "Page.captureScreenshot",
                json!({
                    "format": "png",
                    "fromSurface": true,
                    "captureBeyondViewport": full_page
                }),
            )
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
        let _guard = self.acquire_public_guard()?;
        let script = build_capture_snapshot_js(root_selector)?;

        let res = self
            .transport
            .send_command(
                "Runtime.evaluate",
                json!({ "expression": script, "returnByValue": true }),
            )
            .await?;

        let raw: RawBrowserSnapshot = parse_eval_json(&res, "capture_redacted_snapshot")?;
        Ok(sanitize_snapshot(raw))
    }

    pub async fn atomic_fill_and_submit(
        &self,
        expected_origin: &NormalizedOrigin,
        secret: &DecryptedSecret,
        totp_code: Option<&Zeroizing<String>>,
        selectors: &LoginFormSelectors,
    ) -> Result<FillSubmitResult, BotBrowserError> {
        let _write_guard = self.secret_fill_lock.write().await;
        let _active_guard = AtomicFillGuard::new(&self.atomic_fill_active);

        let (actual_page_origin, actual_frame_origin, _href) = self
            .inspect_true_origin_internal(Some(&selectors.password_selector))
            .await?;

        if actual_page_origin != *expected_origin {
            return Err(BotBrowserError::OriginMismatch {
                expected: expected_origin.as_str().to_string(),
                actual: actual_page_origin.as_str().to_string(),
            });
        }

        if let Some(frame_origin) = actual_frame_origin {
            if frame_origin != *expected_origin {
                return Err(BotBrowserError::FrameOriginMismatch {
                    expected: expected_origin.as_str().to_string(),
                    actual: frame_origin.as_str().to_string(),
                });
            }
        }

        self.fill_input_via_cdp(&selectors.username_selector, secret.username.as_str())
            .await?;
        self.fill_input_via_cdp(&selectors.password_selector, secret.password.as_str())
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
        let _guard = self.acquire_public_guard()?;
        let clamped = point.clamped();
        let page_x = rect.x + rect.width * clamped.norm_x;
        let page_y = rect.y + rect.height * clamped.norm_y;
        self.dispatch_mouse_click(page_x, page_y).await?;
        Ok((page_x, page_y))
    }

    pub async fn get_cookies(&self) -> Result<Vec<Value>, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        let res = match self
            .transport
            .send_command("Network.getCookies", json!({}))
            .await
        {
            Ok(v) => v,
            Err(BotBrowserError::Cdp(_)) => {
                self.transport
                    .send_command("Storage.getCookies", json!({}))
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

    pub async fn set_cookies(&self, cookies: &[Value]) -> Result<usize, BotBrowserError> {
        let _guard = self.acquire_public_guard()?;
        if cookies.is_empty() {
            return Ok(0);
        }
        match self
            .transport
            .send_command("Network.setCookies", json!({ "cookies": cookies }))
            .await
        {
            Ok(_) => Ok(cookies.len()),
            Err(BotBrowserError::Cdp(_)) => {
                if self
                    .transport
                    .send_command("Storage.setCookies", json!({ "cookies": cookies }))
                    .await
                    .is_ok()
                {
                    return Ok(cookies.len());
                }
                let mut count = 0usize;
                for cookie in cookies {
                    let res = self
                        .transport
                        .send_command("Network.setCookie", cookie.clone())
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

    pub async fn get_browser_cookies(
        &self,
        domain_filter: Option<&str>,
    ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        let raw = self.get_cookies().await?;
        let mut out = Vec::with_capacity(raw.len());
        for item in raw {
            let Ok(cookie) = serde_json::from_value::<BrowserCookie>(item) else {
                continue;
            };
            if let Some(filter) = domain_filter.map(str::trim).filter(|s| !s.is_empty()) {
                let norm_filter = filter.trim_start_matches('.').to_ascii_lowercase();
                let norm_domain = cookie
                    .domain
                    .trim()
                    .trim_start_matches('.')
                    .to_ascii_lowercase();
                if norm_domain != norm_filter && !norm_domain.ends_with(&format!(".{norm_filter}"))
                {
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
        let sel_json = match target_selector {
            Some(sel) => serde_json::to_string(sel)
                .map_err(|e| BotBrowserError::Cdp(format!("invalid selector: {e}")))?,
            None => "null".to_string(),
        };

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
  return JSON.stringify({{ page_origin: pageOrigin, frame_origin: frameOrigin, href }});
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
        let page_origin_src = if !payload.page_origin.trim().is_empty() {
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

        let href = if payload.href.is_empty() {
            page_origin.as_str().to_string()
        } else {
            payload.href
        };
        Ok((page_origin, frame_origin, href))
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
            .send_command("DOM.getDocument", json!({ "depth": 1, "pierce": true }))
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
        // Clear via secret-free activeElement value reset using native prototype setter so
        // React/Vue/ElementUI controlled inputs properly clear before Input.insertText runs.
        let clear_expr = r#"(() => {
  const el = document.activeElement;
  if (el && typeof el.value === "string" && el.value.length > 0) {
    const tag = String(el.tagName || "").toLowerCase();
    let proto = null;
    if (tag === "input" && window.HTMLInputElement) proto = window.HTMLInputElement.prototype;
    else if (tag === "textarea" && window.HTMLTextAreaElement) proto = window.HTMLTextAreaElement.prototype;
    const desc = proto ? Object.getOwnPropertyDescriptor(proto, "value") : null;
    if (desc && typeof desc.set === "function") {
      try { desc.set.call(el, ""); } catch (_) { el.value = ""; }
    } else {
      el.value = "";
    }
    try { el.dispatchEvent(new Event("input", { bubbles: true })); } catch (_) {}
    try { el.dispatchEvent(new Event("change", { bubbles: true })); } catch (_) {}
  }
  return true;
})()"#;
        let _ = self
            .transport
            .send_command(
                "Runtime.evaluate",
                json!({ "expression": clear_expr, "returnByValue": true }),
            )
            .await?;
        Ok(())
    }

    async fn dispatch_enter_key(&self) -> Result<(), BotBrowserError> {
        self.transport
            .send_command(
                "Input.dispatchKeyEvent",
                json!({
                    "type": "keyDown",
                    "key": "Enter",
                    "code": "Enter",
                    "text": "\r",
                    "windowsVirtualKeyCode": 13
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
                    "windowsVirtualKeyCode": 13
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

pub fn build_capture_snapshot_js(root_selector: Option<&str>) -> Result<String, BotBrowserError> {
    let root_json = match root_selector {
        Some(sel) => serde_json::to_string(sel)
            .map_err(|e| BotBrowserError::Cdp(format!("invalid root selector: {e}")))?,
        None => "null".to_string(),
    };

    let script_template = r####"(() => {
  const rootSel = __ROOT_SEL__;
  const root = rootSel ? document.querySelector(rootSel) : (document.body || document.documentElement);
  const pageUrl = String(window.location.href || "");
  const pageOrigin = String(window.location.origin || "");
  const title = String(document.title || "");
  const vw = Number(window.innerWidth || document.documentElement.clientWidth || 0);
  const vh = Number(window.innerHeight || document.documentElement.clientHeight || 0);
  const dpr = Number(window.devicePixelRatio || 1);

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
    return String(
      el.getAttribute("aria-label") ||
      el.getAttribute("title") ||
      el.getAttribute("placeholder") ||
      el.getAttribute("alt") ||
      ""
    ).replace(/\s+/g, " ").trim();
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
    const visitedDocs = new WeakSet();

    function walkDoc(startNode, depth) {
      if (!startNode || totalLen >= maxChars || depth > 4) return;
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
            if (String(node.tagName || "").toLowerCase() === "iframe") {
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
          if (String(cur.tagName || "").toLowerCase() === "iframe") {
            try {
              const fdoc = cur.contentDocument;
              if (fdoc && fdoc.body && !visitedDocs.has(fdoc)) {
                visitedDocs.add(fdoc);
                walkDoc(fdoc.body, depth + 1);
              }
            } catch (_) {}
            continue;
          }
          out.push("[REDACTED]");
          totalLen += 11;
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

    visitedDocs.add(document);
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
    if (tag === "a" && (el.hasAttribute("href") || el.getAttribute("role") || el.getAttribute("tabindex") !== null || el.hasAttribute("onclick"))) {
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
    'a, button, input, select, textarea, summary, [data-testid], [onclick], [ng-click], [role="button"], [role="link"], [role="textbox"], [role="searchbox"], [role="tab"], [role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"], [role="option"], [role="checkbox"], [role="radio"], [role="switch"], [role="combobox"], [role="treeitem"], [role="slider"], [role="spinbutton"], [aria-haspopup], [aria-expanded], [tabindex]:not([tabindex="-1"]), [contenteditable]:not([contenteditable="false"]), ' + ENTERPRISE_ITEM_MATCH;

  const seen = new Set();
  const collected = [];
  let orderCounter = 0;

  function pushCollected(el, ox, oy, forcedInOv) {
    if (seen.has(el) || collected.length >= 900) return;
    seen.add(el);
    const rRaw = typeof el.getBoundingClientRect === "function" ? el.getBoundingClientRect() : null;
    if (!isElementVisible(el, rRaw)) return;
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
      rect: { x: rx, y: ry, width: rw, height: rh, device_pixel_ratio: dpr }
    });
  }

  function collectFromRoot(container, ox, oy, depth) {
    if (!container || depth > 4 || collected.length >= 900) return;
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
      if (collected.length >= 900) break;
      if (node.shadowRoot) {
        collectFromRoot(node.shadowRoot, ox, oy, depth + 1);
      }
      if (String(node.tagName || "").toLowerCase() === "iframe") {
        try {
          const fdoc = node.contentDocument;
          if (fdoc && fdoc.body) {
            const fr = typeof node.getBoundingClientRect === "function" ? node.getBoundingClientRect() : { x: 0, y: 0 };
            collectFromRoot(fdoc.body, ox + Number(fr.x || 0), oy + Number(fr.y || 0), depth + 1);
          }
        } catch (_) {}
      }
    }
  }

  // Ensure always-on transient observer is installed and up to date before capturing state.
  let transient_events = [];
  let inline_errors = [];
  let observer_seq = 0;
  try {
    __OBSERVER_BOOT__;
    if (window.__fabushiObserver) {
      window.__fabushiObserver.scanVisible();
      observer_seq = Number(window.__fabushiObserver.seq() || 0);
      transient_events = window.__fabushiObserver.recent(20000, 12) || [];
      inline_errors = window.__fabushiObserver.inlineErrors() || [];
    }
  } catch (_) {}

  // Strictly read-only extraction: NEVER mutates live DOM Text nodes (which breaks streaming
  // Angular/Lit/React SPAs like Gemini) and avoids forced synchronous `innerText` reflow storms.
  let textExcerpt = root ? extractReadOnlyRedactedText(root, 12000) : "";

  if (root) {
    collectFromRoot(root, 0, 0, 0);
    // Also ensure active overlay portals appended directly under document.body are captured even when rootSel is narrowed.
    if (rootSel && document.body && root !== document.body) {
      try {
        const portals = document.querySelectorAll(OVERLAY_CONTAINER_MATCH + ', [role="menu"], [role="listbox"], [role="dialog"], dialog[open]');
        for (const p of portals) {
          collectFromRoot(p, 0, 0, 1);
        }
      } catch (_) {}
    }
  }

  collected.sort((a, b) => (a.tier - b.tier) || (a.order - b.order));
  const selectedItems = collected.slice(0, 220);

  const prevRev = (window.__fabushiSnapshot && Number(window.__fabushiSnapshot.rev)) || 0;
  const refMap = new Map();
  let redactedCount = 0;
  const leakedStrings = [];

  const interactive_elements = selectedItems.map((item, idx) => {
    const el = item.el;
    const refId = "el_" + (idx + 1);
    refMap.set(refId, { el, ox: item.ox, oy: item.oy });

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
    const text = sensitive ? "[REDACTED]" : cleanElementText(el).slice(0, 200);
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

    return {
      ref_id: refId,
      tag,
      input_type: el.getAttribute("type") || (typeof el.type === "string" ? el.type : null),
      name: el.getAttribute("name"),
      id: el.getAttribute("id"),
      aria_label: el.getAttribute("aria-label"),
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
      options
    };
  });

  try {
    window.__fabushiSnapshot = { rev: prevRev + 1, refs: refMap };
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
    redacted_field_count: redactedCount,
    viewport: {
      width: vw,
      height: vh,
      device_pixel_ratio: dpr
    },
    transient_events,
    inline_errors,
    observer_seq
  });
})()"####;
    Ok(script_template
        .replace("__ROOT_SEL__", &root_json)
        .replace("__OBSERVER_BOOT__", crate::observer::FABUSHI_OBSERVER_BOOT_JS))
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
}

fn sanitize_snapshot(raw: RawBrowserSnapshot) -> BrowserSnapshot {
    let mut redacted_count = 0usize;
    let mut elements = Vec::with_capacity(raw.interactive_elements.len());
    let mut text_excerpt = raw.text_excerpt;
    let mut transient_events = raw.transient_events;
    let mut inline_errors = raw.inline_errors;

    for node in raw.interactive_elements {
        let sensitive = is_sensitive_dom_node(&node);
        if sensitive {
            let trimmed_text = node.text.trim();
            if trimmed_text.len() >= 4 && trimmed_text != "[REDACTED]" {
                text_excerpt = text_excerpt.replace(trimmed_text, "[REDACTED]");
                for ev in &mut transient_events {
                    ev.text = ev.text.replace(trimmed_text, "[REDACTED]");
                }
                for err in &mut inline_errors {
                    *err = err.replace(trimmed_text, "[REDACTED]");
                }
            }
            if let Some(raw_val) = node.value.as_deref().map(str::trim) {
                if raw_val.len() >= 4 && raw_val != "[REDACTED]" {
                    text_excerpt = text_excerpt.replace(raw_val, "[REDACTED]");
                    for ev in &mut transient_events {
                        ev.text = ev.text.replace(raw_val, "[REDACTED]");
                    }
                    for err in &mut inline_errors {
                        *err = err.replace(raw_val, "[REDACTED]");
                    }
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
        });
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
    if node.autocomplete.as_deref().is_some_and(|ac| {
        let lower = ac.to_ascii_lowercase();
        lower.contains("password")
            || lower.contains("one-time-code")
            || contains_word(&lower, "otp")
            || contains_word(&lower, "token")
            || contains_word(&lower, "pin")
    }) {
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

fn extract_eval_value(res: &Value) -> Option<&Value> {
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
    let img = image::load_from_memory_with_format(&raw_png, ImageFormat::Png)
        .map_err(|e| BotBrowserError::Cdp(format!("failed to decode screenshot PNG: {e}")))?;
    let (img_w, img_h) = img.dimensions();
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
