use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use image::ImageFormat;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::{Child, Command};

use crate::cdp::{
    CdpBridge, CdpTransport, WsCdpTransport, check_eval_exception, verify_sandboxed_upload_paths,
};
use crate::host_facts::HostFactsCollector;
use crate::sandbox::SessionSandbox;
use crate::types::{
    BotBrowserError, BrowserSnapshot, BrowserTransientEvent, ElementRect, NormalizedOrigin,
    PageProtectionSignals,
};

pub use crate::types::{
    BrowserBackendKind, BrowserCookie, SameSitePolicy, SemanticLocator, StepTimingMetric,
};

const MAX_RECENT_STEP_METRICS: usize = 256;
const DEFAULT_NAVIGATE_SETTLE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_CDP_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavigationResult {
    pub url: String,
    pub origin: String,
    pub title: String,
    pub duration_ms: u64,
    pub backend: BrowserBackendKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionOutcome {
    pub ok: bool,
    pub operation: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_strategy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extracted_text: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct OffscreenFrameBuffer {
    pub width: u32,
    pub height: u32,
    pub rgba_bytes: Vec<u8>,
    pub captured_at_ms: i64,
}

impl std::fmt::Debug for OffscreenFrameBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OffscreenFrameBuffer")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("rgba_byte_len", &self.rgba_bytes.len())
            .field("captured_at_ms", &self.captured_at_ms)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerEventKind {
    Move,
    Down,
    Up,
    Wheel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerButton {
    None,
    Left,
    Middle,
    Right,
}

impl PointerButton {
    fn as_cdp_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Left => "left",
            Self::Middle => "middle",
            Self::Right => "right",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PointerInputEvent {
    pub kind: PointerEventKind,
    pub x: f64,
    pub y: f64,
    pub button: PointerButton,
    pub click_count: u8,
    pub delta_x: f64,
    pub delta_y: f64,
    /// Bitmask matching CDP Input modifiers: 1=Alt, 2=Ctrl, 4=Meta, 8=Shift.
    pub modifiers: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyEventKind {
    KeyDown,
    KeyUp,
    Char,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyInputEvent {
    pub kind: KeyEventKind,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_virtual_key_code: Option<u32>,
    #[serde(default)]
    pub modifiers: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserPerformanceMetrics {
    pub backend: Option<BrowserBackendKind>,
    pub total_operations: u64,
    pub failed_operations: u64,
    pub total_duration_ms: u64,
    pub avg_duration_ms: u64,
    pub max_duration_ms: u64,
    pub p95_duration_ms: u64,
    pub recent_steps: Vec<StepTimingMetric>,
}

#[derive(Debug, Clone)]
pub struct ChromeLaunchConfig {
    pub binary_path: Option<PathBuf>,
    pub user_data_dir: PathBuf,
    pub headless: bool,
    pub startup_timeout: Duration,
    pub command_timeout: Duration,
    pub extra_args: Vec<String>,
}

impl ChromeLaunchConfig {
    pub fn new(user_data_dir: impl Into<PathBuf>) -> Self {
        Self {
            binary_path: None,
            user_data_dir: user_data_dir.into(),
            headless: true,
            startup_timeout: Duration::from_secs(15),
            command_timeout: DEFAULT_CDP_TIMEOUT,
            extra_args: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserHealthState {
    Healthy,
    Loading,
    FrameStalled,
    RendererCrashed,
    LoadError,
    DialogBlocked,
    EngineDisconnected,
    EngineHung,
}

impl BrowserHealthState {
    pub fn is_anomaly(self) -> bool {
        !matches!(self, Self::Healthy | Self::Loading)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Loading => "loading",
            Self::FrameStalled => "frame_stalled",
            Self::RendererCrashed => "renderer_crashed",
            Self::LoadError => "load_error",
            Self::DialogBlocked => "dialog_blocked",
            Self::EngineDisconnected => "engine_disconnected",
            Self::EngineHung => "engine_hung",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserHealthReport {
    pub healthy: bool,
    pub state: BrowserHealthState,
    pub backend: BrowserBackendKind,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub loading: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loading_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_age_ms: Option<u64>,
    #[serde(default)]
    pub frame_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_dialog: Option<String>,
    #[serde(default)]
    pub consecutive_cdp_timeouts: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_diagnostics: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_recovery: Option<String>,
    #[serde(default)]
    pub summary: String,
}

impl BrowserHealthReport {
    pub fn healthy_minimal(backend: BrowserBackendKind, url: String, title: String) -> Self {
        Self {
            healthy: true,
            state: BrowserHealthState::Healthy,
            backend,
            url,
            title,
            loading: false,
            loading_ms: None,
            frame_age_ms: None,
            frame_count: 0,
            load_error: None,
            blocking_dialog: None,
            consecutive_cdp_timeouts: 0,
            recent_diagnostics: Vec::new(),
            suggested_recovery: None,
            summary: "Browser tab is healthy and responsive.".to_string(),
        }
    }
}

#[async_trait]
pub trait BrowserSessionBackend: Send + Sync {
    fn backend_kind(&self) -> BrowserBackendKind;

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError>;
    async fn go_back(&self) -> Result<(), BotBrowserError>;
    async fn go_forward(&self) -> Result<(), BotBrowserError>;
    async fn reload(&self) -> Result<(), BotBrowserError>;

    async fn current_url(&self) -> Result<String, BotBrowserError>;
    async fn page_title(&self) -> Result<String, BotBrowserError>;
    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError>;
    async fn eval_js(&self, script: &str) -> Result<Value, BotBrowserError>;

    /// Evaluates an observer script inside the dedicated isolated world (`fabushi_isolated_observer`)
    /// when supported by the backend, preventing webpage main-world script tampering.
    async fn eval_observer_js(&self, script: &str) -> Result<Value, BotBrowserError> {
        self.eval_js(script).await
    }

    /// Returns host-collected CDP `Network.*` / `Log.*` / `Runtime.exceptionThrown` transient
    /// events newer than `since_seq`.
    fn host_observer_events_since(
        &self,
        _since_seq: u64,
        _limit: usize,
    ) -> Vec<BrowserTransientEvent> {
        Vec::new()
    }

    async fn click_locator(&self, locator: &SemanticLocator)
    -> Result<ActionOutcome, BotBrowserError>;

    async fn hover_locator(
        &self,
        locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        if locator.is_empty() {
            return Err(BotBrowserError::LocatorNotFound(
                "empty semantic locator".to_string(),
            ));
        }
        let script = build_resolve_locator_js(locator, true, false)?;
        let val = self.eval_js(&script).await?;
        let resolved: ResolvedLocatorPayload = parse_resolved_value(val, "hover_locator")?;
        if !resolved.found {
            return Err(BotBrowserError::LocatorNotFound(locator.display_label()));
        }
        let rect = resolved.rect.as_ref();
        let cx = resolved
            .center_x
            .or_else(|| rect.map(|r| r.x + r.width / 2.0));
        let cy = resolved
            .center_y
            .or_else(|| rect.map(|r| r.y + r.height / 2.0));
        if let (Some(x), Some(y)) = (cx, cy) {
            self.dispatch_pointer_event(PointerInputEvent {
                kind: PointerEventKind::Move,
                x,
                y,
                button: PointerButton::None,
                click_count: 0,
                delta_x: 0.0,
                delta_y: 0.0,
                modifiers: 0,
            })
            .await?;
        }
        Ok(ActionOutcome {
            ok: true,
            operation: "hover_locator".to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
            matched_strategy: resolved.strategy,
            matched_selector: resolved.selector,
            x: cx,
            y: cy,
            extracted_text: None,
        })
    }

    async fn fill_locator(
        &self,
        locator: &SemanticLocator,
        value: &str,
        is_secret: bool,
    ) -> Result<ActionOutcome, BotBrowserError>;
    async fn press_key(&self, key: &str) -> Result<ActionOutcome, BotBrowserError>;
    async fn scroll(&self, delta_x: f64, delta_y: f64) -> Result<ActionOutcome, BotBrowserError>;
    async fn wait_for_locator(
        &self,
        locator: &SemanticLocator,
        timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError>;

    /// Uploads physically verified sandbox file paths into a `<input type="file">` matched by
    /// `locator` using the backend's dedicated controlled upload channel.
    async fn upload_sandboxed_files(
        &self,
        _locator: &SemanticLocator,
        _verified_paths: &[PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        Err(BotBrowserError::Unsupported(format!(
            "upload_sandboxed_files is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Collects host-authoritative page signals (`has_password_input`, `has_otp_input`,
    /// `has_card_input`, `iframe_origins`) for [`browser_policy::classify_protected_page`].
    async fn inspect_page_protection_signals(
        &self,
    ) -> Result<PageProtectionSignals, BotBrowserError> {
        if let Some(bridge) = self.cdp_bridge() {
            if let Ok(signals) = bridge.inspect_page_protection_signals().await {
                return Ok(signals);
            }
        }
        let snapshot = self.snapshot_dom().await?;
        Ok(PageProtectionSignals::from_snapshot(&snapshot))
    }

    /// Classifies whether the currently loaded page requires mandatory human takeover
    /// (`PAYMENT_REQUIRED` / `AUTH_REQUIRED` / `CAPTCHA_CHALLENGE`).
    async fn classify_protected_page(
        &self,
    ) -> Result<Option<browser_policy::ProtectedPageMatch>, BotBrowserError> {
        let signals = self.inspect_page_protection_signals().await?;
        Ok(signals.classify())
    }

    async fn extract_text_locator(
        &self,
        locator: &SemanticLocator,
    ) -> Result<String, BotBrowserError> {
        if locator.is_empty() {
            return Err(BotBrowserError::LocatorNotFound(
                "empty semantic locator".to_string(),
            ));
        }
        if locator.is_sensitive_hint() {
            return Err(BotBrowserError::Cdp(format!(
                "refusing to extract value from sensitive locator ({})",
                locator.display_label()
            )));
        }
        let script = build_resolve_locator_js(locator, false, false)?;
        let val = self.eval_js(&script).await?;
        let resolved: ResolvedLocatorPayload = parse_resolved_value(val, "extract_text_locator")?;
        if !resolved.found {
            return Err(BotBrowserError::LocatorNotFound(locator.display_label()));
        }
        if resolved.is_sensitive {
            return Err(BotBrowserError::Cdp(format!(
                "refusing to extract value from sensitive field ({})",
                locator.display_label()
            )));
        }
        Ok(resolved.text.unwrap_or_default())
    }

    /// Selects an option on either a native `<select>` element or a custom UI dropdown trigger
    /// (Element UI `.el-select`, Ant Design `.ant-select`, Naive/Arco/TDesign, ARIA `combobox`,
    /// readonly dropdown input). Returns an `ActionOutcome` with `extracted_text` containing the
    /// selected option label, or a detailed error listing available options.
    async fn select_option_locator(
        &self,
        locator: &SemanticLocator,
        option_label: Option<&str>,
        option_value: Option<&str>,
        option_index: Option<usize>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        if locator.is_empty() {
            return Err(BotBrowserError::LocatorNotFound(
                "empty semantic locator".to_string(),
            ));
        }
        let inspect_js = crate::observer::build_native_select_or_inspect_js(
            locator,
            option_label,
            option_value,
            option_index,
        )?;
        let inspect_val = self.eval_js(&inspect_js).await?;
        let parsed: Value = if let Some(s) = inspect_val.as_str() {
            serde_json::from_str(s).unwrap_or(Value::Null)
        } else {
            inspect_val
        };

        let status = parsed
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("");
        match status {
            "selected_native" => {
                let selected_label = parsed
                    .get("selected_label")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                return Ok(ActionOutcome {
                    ok: true,
                    operation: "select_option".to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    matched_strategy: Some("native_select".to_string()),
                    matched_selector: locator.css_selector.clone(),
                    x: None,
                    y: None,
                    extracted_text: selected_label,
                });
            }
            "option_not_found" => {
                let avail = parsed
                    .get("available_options")
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "[]".to_string());
                return Err(BotBrowserError::LocatorNotFound(format!(
                    "option not found on native <select>; available_options={avail}"
                )));
            }
            _ => {}
        }

        // Custom dropdown (Element UI, Ant Design, ARIA combobox, etc.):
        // 1. Click trigger to open overlay options.
        self.click_locator(locator).await?;
        // 2. Wait briefly for dropdown overlay items to mount & animate in (up to 450ms).
        let click_opt_js =
            crate::observer::build_click_overlay_option_js(option_label, option_value, option_index);
        let mut last_overlay_resp = Value::Null;
        for attempt in 0..5 {
            tokio::time::sleep(Duration::from_millis(if attempt == 0 { 100 } else { 80 })).await;
            let Ok(val) = self.eval_js(&click_opt_js).await else {
                continue;
            };
            let res: Value = if let Some(s) = val.as_str() {
                serde_json::from_str(s).unwrap_or(Value::Null)
            } else {
                val
            };
            let st = res.get("status").and_then(Value::as_str).unwrap_or("");
            if st == "selected_overlay" {
                let selected_label = res
                    .get("selected_label")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                return Ok(ActionOutcome {
                    ok: true,
                    operation: "select_option".to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    matched_strategy: Some("custom_dropdown_overlay".to_string()),
                    matched_selector: locator.css_selector.clone(),
                    x: res.get("x").and_then(Value::as_f64),
                    y: res.get("y").and_then(Value::as_f64),
                    extracted_text: selected_label,
                });
            }
            let is_not_found = st == "option_not_found";
            last_overlay_resp = res;
            if is_not_found {
                break;
            }
        }

        let avail = last_overlay_resp
            .get("available_options")
            .map(|v| v.to_string())
            .unwrap_or_else(|| "[]".to_string());
        Err(BotBrowserError::LocatorNotFound(format!(
            "matching dropdown option not found in visible overlay (status={}); available_options={avail}",
            last_overlay_resp
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("none")
        )))
    }

    async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError>;

    /// Decodes PNG screenshot into RGBA8 offscreen frame buffer for GPUI `RenderImage`
    /// on a blocking Tokio worker (`spawn_blocking`) so async executors never stall.
    async fn capture_frame_rgba(&self) -> Result<OffscreenFrameBuffer, BotBrowserError> {
        let png = self.capture_screenshot().await?;
        tokio::task::spawn_blocking(move || decode_png_to_rgba(&png))
            .await
            .map_err(|e| BotBrowserError::Io(format!("frame decode task failed: {e}")))?
    }

    async fn export_cookies(
        &self,
        domain_filter: Option<&str>,
    ) -> Result<Vec<BrowserCookie>, BotBrowserError>;
    async fn import_cookies(&self, cookies: &[BrowserCookie]) -> Result<usize, BotBrowserError>;

    async fn dispatch_pointer_event(&self, event: PointerInputEvent)
    -> Result<(), BotBrowserError>;
    async fn dispatch_key_event(&self, event: KeyInputEvent) -> Result<(), BotBrowserError>;

    fn performance_metrics(&self) -> BrowserPerformanceMetrics {
        BrowserPerformanceMetrics {
            backend: Some(self.backend_kind()),
            ..Default::default()
        }
    }

    fn cdp_bridge(&self) -> Option<&Arc<CdpBridge>> {
        None
    }

    /// Resizes the live browser viewport (CSS pixels + device scale factor) to match the host UI
    /// container edge-to-edge. Returns `Ok(true)` when a real viewport was resized (signaling that
    /// the caller should capture a fresh frame), or `Ok(false)` for no-op/mock backends.
    async fn set_viewport(
        &self,
        _width: u32,
        _height: u32,
        _device_scale_factor: f64,
    ) -> Result<bool, BotBrowserError> {
        Ok(false)
    }

    /// If backed by a live out-of-process `CefEngineHost` tab, returns `(host, tab_id)` so GPUI
    /// can render the native BGRA8 `CefEngineSurface` directly instead of polling PNG screenshots.
    fn cef_surface_target(&self) -> Option<(Arc<crate::engine::CefEngineHost>, u64)> {
        None
    }

    /// Inspects live browser tab & engine health (renderer crashes, load errors, paint/frame stalls,
    /// blocking JS dialogs, or hung CEF UI thread) so autonomous bots can detect anomalies and recover.
    async fn health_report(&self) -> BrowserHealthReport {
        let url = self.current_url().await.unwrap_or_default();
        let title = self.page_title().await.unwrap_or_default();
        BrowserHealthReport::healthy_minimal(self.backend_kind(), url, title)
    }

    /// Performs a self-healing recovery action (`reload`, `hard_reload`, `dismiss_dialog`,
    /// `restart_tab`, `restart_engine`) when browser anomalies or freezes are detected.
    async fn recover(&self, action: &str) -> Result<String, BotBrowserError> {
        match action.trim().to_ascii_lowercase().as_str() {
            "reload" | "hard_reload" => {
                self.reload().await?;
                Ok("Reloaded browser tab.".to_string())
            }
            "inspect" | "" => Ok("Inspected browser tab health.".to_string()),
            other => Err(BotBrowserError::Cdp(format!(
                "recovery action '{other}' is not supported by {:?} backend",
                self.backend_kind()
            ))),
        }
    }

    async fn close(&self) -> Result<(), BotBrowserError> {
        Ok(())
    }
}

struct TelemetryRecorder {
    backend: BrowserBackendKind,
    total_operations: u64,
    failed_operations: u64,
    total_duration_ms: u64,
    max_duration_ms: u64,
    recent_steps: VecDeque<StepTimingMetric>,
}

impl TelemetryRecorder {
    fn new(backend: BrowserBackendKind) -> Self {
        Self {
            backend,
            total_operations: 0,
            failed_operations: 0,
            total_duration_ms: 0,
            max_duration_ms: 0,
            recent_steps: VecDeque::with_capacity(MAX_RECENT_STEP_METRICS),
        }
    }

    fn record(&mut self, mut metric: StepTimingMetric) {
        if metric.backend.is_none() {
            metric.backend = Some(self.backend);
        }
        if metric.timestamp_ms == 0 {
            metric.timestamp_ms = Utc::now().timestamp_millis();
        }
        self.total_operations = self.total_operations.saturating_add(1);
        if !metric.success {
            self.failed_operations = self.failed_operations.saturating_add(1);
        }
        self.total_duration_ms = self.total_duration_ms.saturating_add(metric.duration_ms);
        self.max_duration_ms = self.max_duration_ms.max(metric.duration_ms);
        if self.recent_steps.len() >= MAX_RECENT_STEP_METRICS {
            self.recent_steps.pop_front();
        }
        self.recent_steps.push_back(metric);
    }

    fn snapshot(&self) -> BrowserPerformanceMetrics {
        let avg_duration_ms = if self.total_operations > 0 {
            self.total_duration_ms / self.total_operations
        } else {
            0
        };
        let p95_duration_ms = if self.recent_steps.is_empty() {
            0
        } else {
            let mut sorted: Vec<u64> = self.recent_steps.iter().map(|s| s.duration_ms).collect();
            let idx = ((sorted.len() as f64) * 0.95).ceil() as usize;
            let clamped = idx.saturating_sub(1).min(sorted.len() - 1);
            let (_, nth, _) = sorted.select_nth_unstable(clamped);
            *nth
        };
        BrowserPerformanceMetrics {
            backend: Some(self.backend),
            total_operations: self.total_operations,
            failed_operations: self.failed_operations,
            total_duration_ms: self.total_duration_ms,
            avg_duration_ms,
            max_duration_ms: self.max_duration_ms,
            p95_duration_ms,
            recent_steps: self.recent_steps.iter().cloned().collect(),
        }
    }

    fn reset(&mut self) {
        self.total_operations = 0;
        self.failed_operations = 0;
        self.total_duration_ms = 0;
        self.max_duration_ms = 0;
        self.recent_steps.clear();
    }
}

enum BackendLifecycle {
    Chrome {
        child: Option<Child>,
    },
}

impl Drop for BackendLifecycle {
    fn drop(&mut self) {
        match self {
            Self::Chrome { child } => {
                if let Some(mut proc_child) = child.take() {
                    terminate_chrome_child_now(&mut proc_child);
                }
            }
        }
    }
}

pub struct CdpBrowserBackend {
    kind: BrowserBackendKind,
    bridge: Arc<CdpBridge>,
    telemetry: Arc<Mutex<TelemetryRecorder>>,
    lifecycle: tokio::sync::Mutex<Option<BackendLifecycle>>,
    navigate_settle_timeout: Duration,
    origin_policy: Arc<parking_lot::RwLock<Option<browser_policy::OriginPolicyConfig>>>,
    session_allowed_origins: Arc<parking_lot::RwLock<Vec<String>>>,
    sandbox: Arc<parking_lot::RwLock<Option<Arc<SessionSandbox>>>>,
    sandbox_download_configured: Arc<AtomicBool>,
    host_facts: Arc<parking_lot::RwLock<Option<Arc<HostFactsCollector>>>>,
}

impl CdpBrowserBackend {
    pub fn from_bridge(kind: BrowserBackendKind, bridge: Arc<CdpBridge>) -> Self {
        Self {
            kind,
            bridge,
            telemetry: Arc::new(Mutex::new(TelemetryRecorder::new(kind))),
            lifecycle: tokio::sync::Mutex::new(None),
            navigate_settle_timeout: DEFAULT_NAVIGATE_SETTLE_TIMEOUT,
            origin_policy: Arc::new(parking_lot::RwLock::new(None)),
            session_allowed_origins: Arc::new(parking_lot::RwLock::new(Vec::new())),
            sandbox: Arc::new(parking_lot::RwLock::new(None)),
            sandbox_download_configured: Arc::new(AtomicBool::new(false)),
            host_facts: Arc::new(parking_lot::RwLock::new(None)),
        }
    }

    pub fn from_transport(kind: BrowserBackendKind, transport: Arc<dyn CdpTransport>) -> Self {
        Self::from_bridge(kind, Arc::new(CdpBridge::new(transport)))
    }

    pub fn new_mock(transport: Arc<dyn CdpTransport>) -> Self {
        Self::from_transport(BrowserBackendKind::MockCdp, transport)
    }

    pub fn connect_cdp(
        kind: BrowserBackendKind,
        endpoint: impl Into<String>,
        command_timeout: Duration,
    ) -> Self {
        let transport = Arc::new(WsCdpTransport::with_timeout(endpoint, command_timeout));
        Self::from_transport(kind, transport)
    }

    pub async fn launch_chrome(config: ChromeLaunchConfig) -> Result<Self, BotBrowserError> {
        let (child, ws_endpoint) = spawn_chrome_cdp_process(&config).await?;
        let backend = Self::connect_cdp(
            BrowserBackendKind::ChromeCdp,
            ws_endpoint,
            config.command_timeout,
        );
        *backend.lifecycle.lock().await = Some(BackendLifecycle::Chrome { child: Some(child) });
        backend
            .bridge
            .configure_desktop_viewport_and_locale(1280, 800, "zh-CN")
            .await;
        Ok(backend)
    }

    pub fn with_navigate_settle_timeout(mut self, timeout: Duration) -> Self {
        self.navigate_settle_timeout = timeout;
        self
    }

    pub fn with_origin_policy(self, config: browser_policy::OriginPolicyConfig) -> Self {
        *self.origin_policy.write() = Some(config);
        self
    }

    pub fn set_origin_policy(&self, config: Option<browser_policy::OriginPolicyConfig>) {
        *self.origin_policy.write() = config;
    }

    pub fn origin_policy(&self) -> Option<browser_policy::OriginPolicyConfig> {
        self.origin_policy.read().clone()
    }

    pub fn allow_session_origin(&self, origin: impl Into<String>) {
        let raw = origin.into();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut guard = self.session_allowed_origins.write();
        if !guard.iter().any(|existing| existing == trimmed) {
            guard.push(trimmed.to_string());
        }
    }

    pub fn session_allowed_origins(&self) -> Vec<String> {
        self.session_allowed_origins.read().clone()
    }

    pub fn with_sandbox(self, sandbox: Arc<SessionSandbox>) -> Self {
        self.set_sandbox(Some(sandbox));
        self
    }

    pub fn set_sandbox(&self, sandbox: Option<Arc<SessionSandbox>>) {
        if let Some((host, tab_id)) = self.bridge.transport().cef_surface_target() {
            match sandbox.as_ref() {
                Some(sb) => host.bind_tab_sandbox(tab_id, Arc::clone(sb)),
                None => host.unbind_tab_sandbox(tab_id),
            }
        }
        *self.sandbox.write() = sandbox;
        self.sandbox_download_configured.store(false, Ordering::Release);
    }

    pub fn sandbox(&self) -> Option<Arc<SessionSandbox>> {
        self.sandbox.read().clone()
    }

    pub fn with_host_facts(self, collector: Arc<HostFactsCollector>) -> Self {
        *self.host_facts.write() = Some(collector);
        self
    }

    pub fn set_host_facts(&self, collector: Option<Arc<HostFactsCollector>>) {
        *self.host_facts.write() = collector;
    }

    pub fn host_facts(&self) -> Option<Arc<HostFactsCollector>> {
        self.host_facts.read().clone()
    }

    /// Configures the underlying CDP transport (e.g. Chrome fallback `Browser.setDownloadBehavior`)
    /// to write downloads into the bound [`SessionSandbox::downloads_dir`].
    pub async fn configure_sandbox_download_dir(&self) -> Result<(), BotBrowserError> {
        if let Some(sandbox) = self.sandbox() {
            self.bridge
                .transport()
                .configure_sandbox_download_dir(&sandbox.downloads_dir())
                .await?;
            self.sandbox_download_configured.store(true, Ordering::Release);
        }
        Ok(())
    }

    pub(crate) fn validate_and_canonicalize_target_url(
        &self,
        url: &str,
    ) -> Result<(String, Option<NormalizedOrigin>), BotBrowserError> {
        let policy_opt = self.origin_policy.read().clone();
        let allows = self.session_allowed_origins.read().clone();
        validate_and_canonicalize_navigation_url(url, policy_opt.as_ref(), &allows)
    }

    pub(crate) fn record_blocked_if_facts(&self, attempted_url: &str, err: &BotBrowserError) {
        if let BotBrowserError::OriginDenied { code, reason } = err {
            if let Some(facts) = self.host_facts() {
                let origin = browser_policy::destination_origin(attempted_url);
                facts.record_blocked_origin(attempted_url, origin, code.clone(), reason.clone());
            }
        }
    }

    pub(crate) fn record_post_action_block_if_facts(
        &self,
        attempted_url: &str,
        action: &str,
        err: &BotBrowserError,
    ) {
        let Some(facts) = self.host_facts() else {
            return;
        };
        match err {
            BotBrowserError::OriginDenied { code, reason } => {
                let origin = browser_policy::destination_origin(attempted_url);
                facts.record_blocked_origin(attempted_url, origin, code.clone(), reason.clone());
            }
            BotBrowserError::OriginApprovalRequired { origin, host, .. } => {
                facts.record_blocked_origin(
                    attempted_url,
                    Some(origin.clone()),
                    "origin_approval_required",
                    format!(
                        "post-{action} transition to unapproved origin '{host}' reset to about:blank"
                    ),
                );
            }
            _ => {}
        }
    }

    pub(crate) fn clear_sandbox_uploads_and_record(&self) {
        if let Some(sandbox) = self.sandbox() {
            if let Ok(report) = sandbox.clear_uploads() {
                if report.removed_files > 0 {
                    if let Some(facts) = self.host_facts() {
                        facts.record_uploads_cleaned(report.removed_files);
                    }
                }
            }
        }
    }

    pub(crate) fn ingest_sandbox_downloads(&self, source_origin: Option<&str>) {
        if let Some(sandbox) = self.sandbox() {
            if let Ok(new_downloads) = sandbox.ingest_downloads_dir(source_origin) {
                if let Some(facts) = self.host_facts() {
                    for rec in new_downloads {
                        facts.record_download(rec);
                    }
                }
            }
        }
    }

    /// Synchronizes the bound [`SessionSandbox`] against a known browser-process authoritative
    /// main-frame URL (avoiding redundant `Page.getFrameTree` CDP round-trips when the caller
    /// already retrieved it).
    pub(crate) fn sync_origin_with_url(
        &self,
        auth_url: &str,
    ) -> Result<(Option<String>, bool), BotBrowserError> {
        let origin = if auth_url.trim().eq_ignore_ascii_case("about:blank") {
            "about:blank".to_string()
        } else {
            NormalizedOrigin::parse(auth_url)?.as_str().to_string()
        };
        let mut origin_changed = false;
        if let Some(sandbox) = self.sandbox() {
            let report = sandbox.on_origin_changed(&origin)?;
            origin_changed = report.origin_changed;
            if report.removed_files > 0 {
                if let Some(facts) = self.host_facts() {
                    facts.record_uploads_cleaned(report.removed_files);
                }
            }
            self.ingest_sandbox_downloads(Some(&origin));
        }
        Ok((Some(origin), origin_changed))
    }

    /// Synchronizes the bound [`SessionSandbox`] against the browser-process authoritative main-frame
    /// origin (wiping `uploads/` on any cross-origin transition) and ingests any newly completed
    /// sandbox downloads (deleting dangerous executables and recording SHA-256 for safe files).
    pub(crate) async fn sync_origin_and_cleanup_uploads(
        &self,
    ) -> Result<(Option<String>, bool), BotBrowserError> {
        let auth_url = self.bridge.authoritative_main_frame_url().await?;
        self.sync_origin_with_url(&auth_url)
    }

    /// Re-verifies the browser-process authoritative main-frame URL after any action capable of
    /// triggering navigation or cross-origin transitions (`click_locator`, `go_back`, `go_forward`,
    /// `reload`, `browser_click`, `human_assist_click`).
    ///
    /// If the landed URL violates `OriginPolicyConfig`, resolves to a non-public/SSRF IP on a real
    /// transport, or lands on an unapproved origin, this immediately resets the tab to
    /// `about:blank`, wipes sandbox `uploads/`, records the violation in [`HostFactsCollector`],
    /// and returns the policy error (Fail-Closed).
    pub(crate) async fn enforce_post_action_origin_policy(
        &self,
        action: &str,
    ) -> Result<(Option<String>, bool), BotBrowserError> {
        let is_real_transport = self.bridge.transport().is_real_browser_transport();
        let auth_url = match self.bridge.authoritative_main_frame_url().await {
            Ok(url) => url,
            Err(origin_err) => {
                if is_real_transport {
                    tracing::warn!(
                        phase = "post_action_origin_policy",
                        action,
                        error = %origin_err,
                        "authoritative origin unavailable after action; resetting tab to about:blank"
                    );
                    let _ = self.bridge.navigate_about_blank().await;
                    self.clear_sandbox_uploads_and_record();
                    let deny = BotBrowserError::OriginDenied {
                        code: "authoritative_origin_unavailable".to_string(),
                        reason: format!(
                            "unable to verify authoritative main-frame URL after {action}: {origin_err}"
                        ),
                    };
                    self.record_post_action_block_if_facts("about:blank", action, &deny);
                    if let Some(facts) = self.host_facts() {
                        facts.update_current_page(
                            "about:blank",
                            Some("about:blank".to_string()),
                            "",
                        );
                    }
                    return Err(deny);
                }
                return Ok((None, false));
            }
        };

        let trimmed = auth_url.trim();
        if !trimmed.eq_ignore_ascii_case("about:blank") {
            let policy_opt = self.origin_policy();
            let check_res: Result<String, BotBrowserError> =
                match self.validate_and_canonicalize_target_url(trimmed) {
                    Ok((canon, _)) => {
                        if is_real_transport {
                            match validate_navigation_dns_ips(&canon, policy_opt.as_ref()).await {
                                Ok(()) => Ok(canon),
                                Err(dns_err) => Err(dns_err),
                            }
                        } else {
                            Ok(canon)
                        }
                    }
                    Err(err) => Err(err),
                };

            if let Err(err) = check_res {
                tracing::warn!(
                    phase = "post_action_origin_policy",
                    action,
                    error = %err,
                    "post-action destination violated origin/SSRF policy; resetting tab to about:blank"
                );
                let _ = self.bridge.navigate_about_blank().await;
                self.clear_sandbox_uploads_and_record();
                if let Some(sandbox) = self.sandbox() {
                    let _ = sandbox.on_origin_changed("about:blank");
                }
                self.record_post_action_block_if_facts(trimmed, action, &err);
                if let Some(facts) = self.host_facts() {
                    facts.update_current_page("about:blank", Some("about:blank".to_string()), "");
                }
                return Err(err);
            }
        }

        let origin = if trimmed.eq_ignore_ascii_case("about:blank") {
            "about:blank".to_string()
        } else {
            match NormalizedOrigin::parse(trimmed) {
                Ok(o) => o.as_str().to_string(),
                Err(parse_err) => {
                    let _ = self.bridge.navigate_about_blank().await;
                    self.clear_sandbox_uploads_and_record();
                    let deny = BotBrowserError::OriginDenied {
                        code: "invalid_final_origin".to_string(),
                        reason: format!(
                            "unparseable authoritative URL '{trimmed}' after {action}: {parse_err}"
                        ),
                    };
                    self.record_post_action_block_if_facts(trimmed, action, &deny);
                    if let Some(facts) = self.host_facts() {
                        facts.update_current_page(
                            "about:blank",
                            Some("about:blank".to_string()),
                            "",
                        );
                    }
                    return Err(deny);
                }
            }
        };

        let mut origin_changed = false;
        if let Some(sandbox) = self.sandbox() {
            let report = sandbox.on_origin_changed(&origin)?;
            origin_changed = report.origin_changed;
            if report.removed_files > 0 {
                if let Some(facts) = self.host_facts() {
                    facts.record_uploads_cleaned(report.removed_files);
                }
            }
            self.ingest_sandbox_downloads(Some(&origin));
        }

        if let Some(facts) = self.host_facts() {
            let previous_origin = facts.current_origin();
            if origin_changed || previous_origin.as_deref() != Some(origin.as_str()) {
                facts.record_origin_observation(action, &origin, trimmed);
            }
        }

        Ok((Some(origin), origin_changed))
    }

    pub fn bridge(&self) -> &Arc<CdpBridge> {
        &self.bridge
    }

    pub fn record_step_metric(&self, metric: StepTimingMetric) {
        self.telemetry.lock().record(metric);
    }

    pub fn reset_metrics(&self) {
        self.telemetry.lock().reset();
    }

    pub async fn read_locator_text(
        &self,
        locator: &SemanticLocator,
    ) -> Result<Option<String>, BotBrowserError> {
        match self.extract_text_locator(locator).await {
            Ok(txt) => Ok(Some(txt)),
            Err(BotBrowserError::LocatorNotFound(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn record_op(
        &self,
        operation: &str,
        label: impl Into<String>,
        started: Instant,
        success: bool,
        detail: Option<String>,
    ) -> u64 {
        let duration_ms = started.elapsed().as_millis() as u64;
        self.telemetry.lock().record(StepTimingMetric {
            step_index: None,
            operation: operation.to_string(),
            label: label.into(),
            backend: Some(self.kind),
            duration_ms,
            success,
            timestamp_ms: Utc::now().timestamp_millis(),
            detail,
        });
        duration_ms
    }

    async fn resolve_locator_internal(
        &self,
        locator: &SemanticLocator,
        scroll_into_view: bool,
        focus: bool,
    ) -> Result<ResolvedLocatorPayload, BotBrowserError> {
        if locator.is_empty() {
            return Err(BotBrowserError::LocatorNotFound(
                "empty semantic locator".to_string(),
            ));
        }
        let script = build_resolve_locator_js(locator, scroll_into_view, focus)?;
        let res = self.bridge.evaluate_script(&script).await?;
        let resolved: ResolvedLocatorPayload = parse_eval_json(&res, "resolve_locator")?;
        if !resolved.found {
            return Err(BotBrowserError::LocatorNotFound(locator.display_label()));
        }
        Ok(resolved)
    }

    async fn clear_focused_input_internal(&self) -> Result<(), BotBrowserError> {
        let _ = self
            .bridge
            .evaluate_script(crate::cdp::CLEAR_FOCUSED_INPUT_JS)
            .await?;
        Ok(())
    }

    async fn wait_for_document_settled(&self) {
        let deadline = tokio::time::Instant::now() + self.navigate_settle_timeout;
        loop {
            let Ok(res) = self
                .bridge
                .evaluate_script("String(document.readyState || '')")
                .await
            else {
                break;
            };
            let state = extract_eval_value(&res).and_then(|v| v.as_str()).unwrap_or("");
            if state != "loading" {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

const WAIT_FOR_POLL_INTERVAL: Duration = Duration::from_millis(50);
const WAIT_FOR_TRANSIENT_CDP_BACKOFF: Duration = Duration::from_millis(25);
const MAX_CONSECUTIVE_TRANSIENT_CDP_RETRIES: u32 = 20;

fn is_transient_navigation_cdp_error(err: &BotBrowserError) -> bool {
    let BotBrowserError::Cdp(msg) = err else {
        return false;
    };
    let lower = msg.to_ascii_lowercase();
    [
        "inspected target navigated or closed",
        "execution context was destroyed",
        "execution context destroyed",
        "cannot find context with specified id",
        "cannot find default execution context",
        "document was destroyed",
        "no frame for given id found",
        "frame with the given id was not found",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern))
}

#[async_trait]
impl BrowserSessionBackend for CdpBrowserBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        self.kind
    }

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        let started = Instant::now();
        let (canonical_url, origin_opt) = match self.validate_and_canonicalize_target_url(url) {
            Ok(pair) => pair,
            Err(e) => {
                self.record_blocked_if_facts(url, &e);
                self.record_op("navigate", url, started, false, Some(e.to_string()));
                return Err(e);
            }
        };

        if self.bridge.transport().is_real_browser_transport()
            && !canonical_url.eq_ignore_ascii_case("about:blank")
        {
            let policy_opt = self.origin_policy();
            if let Err(e) =
                validate_navigation_dns_ips(&canonical_url, policy_opt.as_ref()).await
            {
                tracing::warn!(
                    phase = "navigate_pre_dns",
                    error = %e,
                    "blocked navigation due to DNS SSRF/origin check"
                );
                self.record_blocked_if_facts(&canonical_url, &e);
                self.record_op("navigate", &canonical_url, started, false, Some(e.to_string()));
                return Err(e);
            }
        }

        // Ensure Chrome CDP fallback transports direct downloads into the isolated sandbox
        // directory before any navigation can trigger a download.
        if self.sandbox().is_some() && !self.sandbox_download_configured.load(Ordering::Acquire) {
            let _ = self.configure_sandbox_download_dir().await;
        }

        let nav_res = if canonical_url.eq_ignore_ascii_case("about:blank") {
            self.bridge.navigate_about_blank().await
        } else if let Some(policy) = self.origin_policy() {
            let allows = self.session_allowed_origins();
            self.bridge
                .navigate_with_policy(&canonical_url, &policy, &allows)
                .await
        } else {
            self.bridge.navigate(&canonical_url).await
        };
        if let Err(e) = nav_res {
            if matches!(
                e,
                BotBrowserError::OriginDenied { .. } | BotBrowserError::OriginApprovalRequired { .. }
            ) {
                self.clear_sandbox_uploads_and_record();
                self.record_blocked_if_facts(&canonical_url, &e);
            }
            self.record_op("navigate", &canonical_url, started, false, Some(e.to_string()));
            return Err(e);
        }

        self.wait_for_document_settled().await;

        // Fail-Closed authoritative main-frame URL inspection via browser-process `Page.getFrameTree`
        // (never trusts spoofable webpage `JSON.stringify`, and never falls back to requested `url`).
        let final_url = match self.bridge.authoritative_main_frame_url().await {
            Ok(authoritative) => authoritative,
            Err(origin_err) => {
                tracing::warn!(
                    phase = "navigate_post_origin",
                    error = %origin_err,
                    "authoritative main-frame URL unavailable after navigate; resetting to about:blank"
                );
                let _ = self.bridge.navigate_about_blank().await;
                self.clear_sandbox_uploads_and_record();
                let deny = BotBrowserError::OriginDenied {
                    code: "authoritative_origin_unavailable".to_string(),
                    reason: format!(
                        "unable to verify authoritative main-frame URL after navigation: {origin_err}"
                    ),
                };
                self.record_blocked_if_facts(&canonical_url, &deny);
                self.record_op("navigate", &canonical_url, started, false, Some(deny.to_string()));
                return Err(deny);
            }
        };

        let title = match self
            .bridge
            .evaluate_script("String(document.title || '')")
            .await
        {
            Ok(val) => extract_eval_value(&val)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            Err(_) => String::new(),
        };

        if final_url.starts_with("chrome-error://") {
            self.clear_sandbox_uploads_and_record();
            let err = BotBrowserError::Cdp(format!(
                "navigation failed: landed on browser error page ({final_url})"
            ));
            self.record_op("navigate", &final_url, started, false, Some(err.to_string()));
            return Err(err);
        }

        // Secondary post-redirect origin verification prevents allowlisted open-redirect escapes
        // and post-redirect DNS rebinding to private/loopback/metadata IPs.
        if !final_url.trim().eq_ignore_ascii_case("about:blank") {
            let post_check: Result<(), BotBrowserError> =
                match self.validate_and_canonicalize_target_url(&final_url) {
                    Ok((final_canon, _)) => {
                        if self.bridge.transport().is_real_browser_transport() {
                            let policy_opt = self.origin_policy();
                            validate_navigation_dns_ips(&final_canon, policy_opt.as_ref()).await
                        } else {
                            Ok(())
                        }
                    }
                    Err(err) => Err(err),
                };
            if let Err(err) = post_check {
                tracing::warn!(
                    phase = "navigate_post_redirect",
                    error = %err,
                    "post-redirect destination violated origin/SSRF policy; resetting to about:blank"
                );
                let _ = self.bridge.navigate_about_blank().await;
                self.clear_sandbox_uploads_and_record();
                self.record_blocked_if_facts(&final_url, &err);
                self.record_op("navigate", &final_url, started, false, Some(err.to_string()));
                return Err(err);
            }
        }

        let final_origin = if final_url.trim().eq_ignore_ascii_case("about:blank") {
            "about:blank".to_string()
        } else {
            match NormalizedOrigin::parse(&final_url) {
                Ok(o) => o.as_str().to_string(),
                Err(parse_err) => {
                    let _ = self.bridge.navigate_about_blank().await;
                    self.clear_sandbox_uploads_and_record();
                    let deny = BotBrowserError::OriginDenied {
                        code: "invalid_final_origin".to_string(),
                        reason: format!(
                            "unparseable authoritative final URL '{final_url}': {parse_err}"
                        ),
                    };
                    self.record_blocked_if_facts(&final_url, &deny);
                    self.record_op("navigate", &final_url, started, false, Some(deny.to_string()));
                    return Err(deny);
                }
            }
        };
        let _ = origin_opt;

        if let Some(sandbox) = self.sandbox() {
            if let Ok(report) = sandbox.on_origin_changed(&final_origin) {
                if report.removed_files > 0 {
                    if let Some(facts) = self.host_facts() {
                        facts.record_uploads_cleaned(report.removed_files);
                    }
                }
            }
            self.ingest_sandbox_downloads(Some(&final_origin));
        }
        if let Some(facts) = self.host_facts() {
            facts.record_navigation_observation(
                "navigate",
                &final_origin,
                &final_url,
                Some(&title),
            );
        }

        let duration_ms = self.record_op("navigate", &final_url, started, true, None);
        Ok(NavigationResult {
            url: final_url,
            origin: final_origin,
            title,
            duration_ms,
            backend: self.kind,
        })
    }

    async fn go_back(&self) -> Result<(), BotBrowserError> {
        let started = Instant::now();
        let res = match self.bridge.get_navigation_history().await {
            Ok(hist) => {
                let current_idx = hist
                    .get("currentIndex")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(-1);
                let entries = hist.get("entries").and_then(|v| v.as_array());
                if let (true, Some(arr)) = (current_idx > 0, entries) {
                    let target_idx = (current_idx - 1) as usize;
                    if let Some(entry_id) = arr
                        .get(target_idx)
                        .and_then(|e| e.get("id"))
                        .and_then(|v| v.as_i64())
                    {
                        self.bridge
                            .navigate_to_history_entry(entry_id)
                            .await
                            .map(|_| ())
                    } else {
                        self.bridge
                            .evaluate_script("window.history.back(); true")
                            .await
                            .map(|_| ())
                    }
                } else if entries.is_some_and(|a| !a.is_empty()) && current_idx == 0 {
                    Err(BotBrowserError::Cdp(
                        "no previous navigation history entry".to_string(),
                    ))
                } else {
                    self.bridge
                        .evaluate_script("window.history.back(); true")
                        .await
                        .map(|_| ())
                }
            }
            Err(BotBrowserError::Cdp(_)) => self
                .bridge
                .evaluate_script("window.history.back(); true")
                .await
                .map(|_| ()),
            Err(e) => Err(e),
        };
        let res = match res {
            Ok(()) => {
                self.wait_for_document_settled().await;
                self.enforce_post_action_origin_policy("go_back")
                    .await
                    .map(|_| ())
            }
            Err(e) => Err(e),
        };
        self.record_op(
            "go_back",
            "history.back",
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
    }

    async fn go_forward(&self) -> Result<(), BotBrowserError> {
        let started = Instant::now();
        let res = match self.bridge.get_navigation_history().await {
            Ok(hist) => {
                let current_idx = hist
                    .get("currentIndex")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(-1);
                let entries = hist.get("entries").and_then(|v| v.as_array());
                if let (true, Some(arr)) = (current_idx >= 0, entries) {
                    let target_idx = (current_idx + 1) as usize;
                    if let Some(entry_id) = arr
                        .get(target_idx)
                        .and_then(|e| e.get("id"))
                        .and_then(|v| v.as_i64())
                    {
                        self.bridge
                            .navigate_to_history_entry(entry_id)
                            .await
                            .map(|_| ())
                    } else {
                        Err(BotBrowserError::Cdp(
                            "no forward navigation history entry".to_string(),
                        ))
                    }
                } else {
                    self.bridge
                        .evaluate_script("window.history.forward(); true")
                        .await
                        .map(|_| ())
                }
            }
            Err(BotBrowserError::Cdp(_)) => self
                .bridge
                .evaluate_script("window.history.forward(); true")
                .await
                .map(|_| ()),
            Err(e) => Err(e),
        };
        let res = match res {
            Ok(()) => {
                self.wait_for_document_settled().await;
                self.enforce_post_action_origin_policy("go_forward")
                    .await
                    .map(|_| ())
            }
            Err(e) => Err(e),
        };
        self.record_op(
            "go_forward",
            "history.forward",
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
    }

    async fn reload(&self) -> Result<(), BotBrowserError> {
        let started = Instant::now();
        let res = match self.bridge.reload_page(false).await.map(|_| ()) {
            Ok(()) => {
                self.wait_for_document_settled().await;
                self.enforce_post_action_origin_policy("reload")
                    .await
                    .map(|_| ())
            }
            Err(e) => Err(e),
        };
        self.record_op(
            "reload",
            "reload",
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
    }

    async fn current_url(&self) -> Result<String, BotBrowserError> {
        if let Ok(auth_url) = self.bridge.authoritative_main_frame_url().await {
            return Ok(auth_url);
        }
        let res = self
            .bridge
            .evaluate_script("String(window.location.href || '')")
            .await?;
        check_eval_exception(&res, "current_url")?;
        Ok(extract_eval_value(&res)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string())
    }

    async fn page_title(&self) -> Result<String, BotBrowserError> {
        let res = self
            .bridge
            .evaluate_script("String(document.title || '')")
            .await?;
        check_eval_exception(&res, "page_title")?;
        Ok(extract_eval_value(&res)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string())
    }

    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
        let started = Instant::now();
        let mut res = self.bridge.capture_redacted_snapshot(None).await;
        if let Ok(ref mut snapshot) = res {
            if !snapshot.url.trim().is_empty() {
                let _ = self.sync_origin_with_url(&snapshot.url);
            } else if let Ok(auth_url) = self.bridge.authoritative_main_frame_url().await {
                let trimmed = auth_url.trim();
                if !trimmed.is_empty() {
                    snapshot.url = trimmed.to_string();
                    if trimmed.eq_ignore_ascii_case("about:blank") {
                        snapshot.origin = "about:blank".to_string();
                    } else if let Ok(norm) = NormalizedOrigin::parse(trimmed) {
                        snapshot.origin = norm.as_str().to_string();
                    }
                    let _ = self.sync_origin_with_url(trimmed);
                }
            }
        }
        self.record_op(
            "snapshot_dom",
            "snapshot_dom",
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
    }

    async fn eval_js(&self, script: &str) -> Result<Value, BotBrowserError> {
        let started = Instant::now();
        let raw = self.bridge.evaluate_script(script).await;
        match raw {
            Ok(val) => {
                if let Err(err) = check_eval_exception(&val, "eval_js") {
                    self.record_op("eval_js", "eval_js", started, false, Some(err.to_string()));
                    return Err(err);
                }
                self.record_op("eval_js", "eval_js", started, true, None);
                Ok(extract_eval_value(&val).cloned().unwrap_or(Value::Null))
            }
            Err(err) => {
                self.record_op("eval_js", "eval_js", started, false, Some(err.to_string()));
                Err(err)
            }
        }
    }

    async fn eval_observer_js(&self, script: &str) -> Result<Value, BotBrowserError> {
        let raw = self.bridge.evaluate_in_observer_world(script).await?;
        check_eval_exception(&raw, "eval_observer_js")?;
        Ok(extract_eval_value(&raw).cloned().unwrap_or(Value::Null))
    }

    fn host_observer_events_since(
        &self,
        since_seq: u64,
        limit: usize,
    ) -> Vec<BrowserTransientEvent> {
        self.bridge.host_observer_events_since(since_seq, limit)
    }

    async fn click_locator(
        &self,
        locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = locator.display_label();
        let resolved = match self.resolve_locator_internal(locator, true, false).await {
            Ok(r) => r,
            Err(e) => {
                self.record_op("click_locator", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        };

        let mut clicked_x = None;
        let mut clicked_y = None;
        let rect = resolved.rect.as_ref();
        let has_box = rect.is_some_and(|r| r.width > 0.0 && r.height > 0.0);
        let use_coords = has_box && resolved.hit_verified != Some(false);
        let click_res = if use_coords {
            let cx = resolved
                .center_x
                .unwrap_or_else(|| rect.map_or(0.0, |r| r.x + r.width / 2.0));
            let cy = resolved
                .center_y
                .unwrap_or_else(|| rect.map_or(0.0, |r| r.y + r.height / 2.0));
            clicked_x = Some(cx);
            clicked_y = Some(cy);
            self.bridge.click_coords(cx, cy).await.map(|_| ())
        } else {
            // Element has zero-size box or center point was obscured/in nested shadow DOM:
            // dispatch synthetic pointer+mouse+click directly on the resolved element reference.
            let dom_click_js = r####"(() => {
  const el = window.__fabushiLastResolved;
  if (!el || !el.isConnected) return "MISSING";
  if (String(el.tagName || "").toUpperCase() === "OPTION") {
    const sel = el.closest ? el.closest("select") : el.parentElement;
    if (sel && String(sel.tagName || "").toUpperCase() === "SELECT") {
      el.selected = true;
      sel.value = el.value;
      sel.dispatchEvent(new Event("input", { bubbles: true }));
      sel.dispatchEvent(new Event("change", { bubbles: true }));
      return "CLICKED";
    }
  }
  const r = typeof el.getBoundingClientRect === "function" ? el.getBoundingClientRect() : null;
  const cx = r ? r.x + r.width / 2 : 0;
  const cy = r ? r.y + r.height / 2 : 0;
  const opts = { bubbles: true, cancelable: true, composed: true, clientX: cx, clientY: cy, button: 0 };
  try {
    if (typeof PointerEvent === "function") {
      el.dispatchEvent(new PointerEvent("pointerover", opts));
      el.dispatchEvent(new PointerEvent("pointerenter", Object.assign({}, opts, { bubbles: false })));
      el.dispatchEvent(new PointerEvent("pointerdown", Object.assign({}, opts, { buttons: 1 })));
    }
    el.dispatchEvent(new MouseEvent("mouseover", opts));
    el.dispatchEvent(new MouseEvent("mouseenter", Object.assign({}, opts, { bubbles: false })));
    el.dispatchEvent(new MouseEvent("mousedown", Object.assign({}, opts, { buttons: 1 })));
    if (typeof PointerEvent === "function") {
      el.dispatchEvent(new PointerEvent("pointerup", opts));
    }
    el.dispatchEvent(new MouseEvent("mouseup", opts));
  } catch (_) {}
  if (typeof el.click === "function") {
    el.click();
  } else {
    el.dispatchEvent(new MouseEvent("click", opts));
  }
  return "CLICKED";
})()"####;
            let eval_res = self.bridge.evaluate_script(dom_click_js).await;
            let dom_ok = eval_res
                .as_ref()
                .ok()
                .and_then(extract_eval_value)
                .and_then(|v| v.as_str())
                == Some("CLICKED");
            if dom_ok {
                clicked_x = resolved.center_x;
                clicked_y = resolved.center_y;
                Ok(())
            } else if let Some(sel) = resolved.selector.as_deref() {
                self.bridge.click_selector(sel).await.map(|_| ())
            } else {
                Err(BotBrowserError::LocatorNotFound(label.clone()))
            }
        };

        if let Err(e) = click_res {
            self.record_op("click_locator", &label, started, false, Some(e.to_string()));
            return Err(e);
        }

        // Clicks can trigger link/JS cross-origin navigation; re-check Origin Policy and
        // synchronize authoritative origin so forbidden transitions reset to `about:blank`
        // and staged `uploads/` files are wiped immediately on cross-origin transitions.
        if let Err(e) = self.enforce_post_action_origin_policy("click_locator").await {
            self.record_op("click_locator", &label, started, false, Some(e.to_string()));
            return Err(e);
        }

        let duration_ms = self.record_op("click_locator", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "click_locator".to_string(),
            duration_ms,
            matched_strategy: resolved.strategy,
            matched_selector: resolved.selector,
            x: clicked_x,
            y: clicked_y,
            extracted_text: None,
        })
    }

    async fn hover_locator(
        &self,
        locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = locator.display_label();
        let resolved = match self.resolve_locator_internal(locator, true, false).await {
            Ok(r) => r,
            Err(e) => {
                self.record_op("hover_locator", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        };

        let rect = resolved.rect.as_ref();
        let has_box = rect.is_some_and(|r| r.width > 0.0 && r.height > 0.0);
        let hover_x = resolved
            .center_x
            .or_else(|| rect.map(|r| r.x + r.width / 2.0));
        let hover_y = resolved
            .center_y
            .or_else(|| rect.map(|r| r.y + r.height / 2.0));

        let hover_res = if has_box {
            let cx = hover_x.unwrap_or(0.0);
            let cy = hover_y.unwrap_or(0.0);
            self.bridge.hover_coords(cx, cy).await.map(|_| ())
        } else {
            let dom_hover_js = r####"(() => {
  const el = window.__fabushiLastResolved;
  if (!el || !el.isConnected) return "MISSING";
  const opts = { bubbles: true, cancelable: true, composed: true };
  try {
    if (typeof PointerEvent === "function") {
      el.dispatchEvent(new PointerEvent("pointerover", opts));
      el.dispatchEvent(new PointerEvent("pointerenter", Object.assign({}, opts, { bubbles: false })));
      el.dispatchEvent(new PointerEvent("pointermove", opts));
    }
    el.dispatchEvent(new MouseEvent("mouseover", opts));
    el.dispatchEvent(new MouseEvent("mouseenter", Object.assign({}, opts, { bubbles: false })));
    el.dispatchEvent(new MouseEvent("mousemove", opts));
  } catch (_) {}
  return "HOVERED";
})()"####;
            self.bridge.evaluate_script(dom_hover_js).await.map(|_| ())
        };

        if let Err(e) = hover_res {
            self.record_op("hover_locator", &label, started, false, Some(e.to_string()));
            return Err(e);
        }

        let duration_ms = self.record_op("hover_locator", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "hover_locator".to_string(),
            duration_ms,
            matched_strategy: resolved.strategy,
            matched_selector: resolved.selector,
            x: hover_x,
            y: hover_y,
            extracted_text: None,
        })
    }

    async fn fill_locator(
        &self,
        locator: &SemanticLocator,
        value: &str,
        is_secret: bool,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = locator.display_label();

        if !is_secret && locator.is_sensitive_hint() {
            let err = BotBrowserError::Cdp(format!(
                "refusing non-secret fill into sensitive locator ({label})"
            ));
            self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        let resolved = match self.resolve_locator_internal(locator, true, true).await {
            Ok(r) => r,
            Err(e) => {
                self.record_op("fill_locator", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        };

        if !is_secret && resolved.is_sensitive {
            let err = BotBrowserError::Cdp(format!(
                "refusing non-secret fill into sensitive/password element ({label})"
            ));
            self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        if let Err(e) = self.clear_focused_input_internal().await {
            self.record_op("fill_locator", &label, started, false, Some(e.to_string()));
            return Err(e);
        }

        // Secrets must ONLY travel via Input.insertText, never Runtime.evaluate.
        if let Err(e) = self.bridge.insert_text(value).await {
            self.record_op("fill_locator", &label, started, false, Some(e.to_string()));
            return Err(e);
        }

        let detail = if is_secret {
            Some("secret_filled".to_string())
        } else {
            None
        };
        let duration_ms = self.record_op("fill_locator", &label, started, true, detail);
        Ok(ActionOutcome {
            ok: true,
            operation: "fill_locator".to_string(),
            duration_ms,
            matched_strategy: resolved.strategy,
            matched_selector: resolved.selector,
            x: resolved.center_x,
            y: resolved.center_y,
            extracted_text: None,
        })
    }

    async fn press_key(&self, key: &str) -> Result<ActionOutcome, BotBrowserError> {
        if key.is_empty() {
            return Err(BotBrowserError::Cdp(
                "press_key requires a non-empty key name (e.g. 'Enter', 'Tab', 'Escape', ' ')"
                    .to_string(),
            ));
        }
        let started = Instant::now();
        let (key_name, code, text, vk) = map_named_key(key);

        let down_res = self
            .dispatch_key_event(KeyInputEvent {
                kind: KeyEventKind::KeyDown,
                key: key_name.clone(),
                code: Some(code.clone()),
                text: text.clone(),
                windows_virtual_key_code: vk,
                modifiers: 0,
            })
            .await;

        let res = match down_res {
            Ok(()) => {
                self.dispatch_key_event(KeyInputEvent {
                    kind: KeyEventKind::KeyUp,
                    key: key_name,
                    code: Some(code),
                    text: None,
                    windows_virtual_key_code: vk,
                    modifiers: 0,
                })
                .await
            }
            Err(e) => Err(e),
        };

        if let Err(e) = res {
            self.record_op("press_key", key, started, false, Some(e.to_string()));
            return Err(e);
        }
        let duration_ms = self.record_op("press_key", key, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "press_key".to_string(),
            duration_ms,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn scroll(&self, delta_x: f64, delta_y: f64) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        if !delta_x.is_finite() || !delta_y.is_finite() {
            let err = BotBrowserError::Cdp(format!(
                "scroll requires finite delta_x and delta_y, got ({delta_x}, {delta_y})"
            ));
            self.record_op(
                "scroll",
                format!("({delta_x}, {delta_y})"),
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        }
        let wheel_res = self
            .dispatch_pointer_event(PointerInputEvent {
                kind: PointerEventKind::Wheel,
                x: 100.0,
                y: 100.0,
                button: PointerButton::None,
                click_count: 0,
                delta_x,
                delta_y,
                modifiers: 0,
            })
            .await;

        let res = match wheel_res {
            Ok(()) => Ok(()),
            Err(BotBrowserError::Cdp(_)) => {
                match self
                    .bridge
                    .evaluate_script(&format!(
                        "window.scrollBy({delta_x}, {delta_y}); true"
                    ))
                    .await
                {
                    Ok(eval_res) => check_eval_exception(&eval_res, "scroll"),
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        };

        if let Err(e) = res {
            self.record_op(
                "scroll",
                format!("({delta_x}, {delta_y})"),
                started,
                false,
                Some(e.to_string()),
            );
            return Err(e);
        }
        let duration_ms =
            self.record_op("scroll", format!("({delta_x}, {delta_y})"), started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "scroll".to_string(),
            duration_ms,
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
        let started = Instant::now();
        let label = locator.display_label();
        if locator.is_empty() {
            let err = BotBrowserError::LocatorNotFound("empty semantic locator".to_string());
            self.record_op(
                "wait_for_locator",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        }

        let deadline = tokio::time::Instant::now()
            .checked_add(Duration::from_millis(timeout_ms.max(1)));
        let mut consecutive_transient_cdp: u32 = 0;
        loop {
            match self.resolve_locator_internal(locator, false, false).await {
                Ok(resolved) => {
                    let duration_ms =
                        self.record_op("wait_for_locator", &label, started, true, None);
                    return Ok(ActionOutcome {
                        ok: true,
                        operation: "wait_for_locator".to_string(),
                        duration_ms,
                        matched_strategy: resolved.strategy,
                        matched_selector: resolved.selector,
                        x: resolved.center_x,
                        y: resolved.center_y,
                        extracted_text: None,
                    });
                }
                Err(BotBrowserError::LocatorNotFound(_)) => {
                    consecutive_transient_cdp = 0;
                    if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                        let err = BotBrowserError::LocatorNotFound(format!(
                            "timed out after {timeout_ms}ms waiting for {label}"
                        ));
                        self.record_op(
                            "wait_for_locator",
                            &label,
                            started,
                            false,
                            Some(err.to_string()),
                        );
                        return Err(err);
                    }
                    tokio::time::sleep(WAIT_FOR_POLL_INTERVAL).await;
                }
                Err(err)
                    if is_transient_navigation_cdp_error(&err)
                        && consecutive_transient_cdp < MAX_CONSECUTIVE_TRANSIENT_CDP_RETRIES =>
                {
                    let now = tokio::time::Instant::now();
                    if deadline.is_some_and(|d| now >= d) {
                        self.record_op(
                            "wait_for_locator",
                            &label,
                            started,
                            false,
                            Some(err.to_string()),
                        );
                        return Err(err);
                    }
                    consecutive_transient_cdp += 1;
                    let sleep_for = match deadline {
                        Some(d) => d
                            .saturating_duration_since(now)
                            .min(WAIT_FOR_TRANSIENT_CDP_BACKOFF),
                        None => WAIT_FOR_TRANSIENT_CDP_BACKOFF,
                    };
                    if !sleep_for.is_zero() {
                        tokio::time::sleep(sleep_for).await;
                    }
                }
                Err(err) => {
                    self.record_op(
                        "wait_for_locator",
                        &label,
                        started,
                        false,
                        Some(err.to_string()),
                    );
                    return Err(err);
                }
            }
        }
    }

    async fn upload_sandboxed_files(
        &self,
        locator: &SemanticLocator,
        verified_paths: &[PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = locator.display_label();

        // Fail-Closed: refuse any file upload unless a SessionSandbox is bound to this backend.
        let Some(sandbox) = self.sandbox() else {
            let err = BotBrowserError::Sandbox(
                "refusing file upload: no SessionSandbox is bound to this backend".to_string(),
            );
            self.record_op(
                "upload_sandboxed_files",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        };

        // Fail-Closed pre-upload authoritative origin verification: detect any click/JS/history
        // cross-origin transition and wipe `uploads/` immediately before sending files.
        match self.sync_origin_and_cleanup_uploads().await {
            Ok((_, true)) => {
                let err = BotBrowserError::Sandbox(
                    "refusing file upload: cross-origin transition detected before upload; sandbox uploads/ cleared"
                        .to_string(),
                );
                self.record_op(
                    "upload_sandboxed_files",
                    &label,
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
            Ok((_, false)) => {}
            Err(origin_err) => {
                if let Ok(report) = sandbox.clear_uploads() {
                    if let Some(facts) = self.host_facts() {
                        facts.record_uploads_cleaned(report.removed_files);
                    }
                }
                let err = BotBrowserError::Sandbox(format!(
                    "refusing file upload: unable to verify authoritative page origin before upload ({origin_err})"
                ));
                self.record_op(
                    "upload_sandboxed_files",
                    &label,
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
        }

        // Verify every path is physically contained inside `sandbox.uploads_dir()` (flat non-symlink leaf).
        let canonical_paths = match verify_sandboxed_upload_paths(&sandbox, verified_paths) {
            Ok(paths) => paths,
            Err(err) => {
                self.record_op(
                    "upload_sandboxed_files",
                    &label,
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
        };

        let (matched_strategy, selector) = match self.resolve_locator_internal(locator, true, false).await {
            Ok(resolved) => {
                if let Some(ref tag) = resolved.tag {
                    if !tag.eq_ignore_ascii_case("input") {
                        let err = BotBrowserError::PermissionDenied(format!(
                            "upload target ({label}) resolved to <{tag}>, expected <input type=\"file\">"
                        ));
                        self.record_op(
                            "upload_sandboxed_files",
                            &label,
                            started,
                            false,
                            Some(err.to_string()),
                        );
                        return Err(err);
                    }
                }
                let sel = resolved
                    .selector
                    .or_else(|| locator.css_selector.clone())
                    .ok_or_else(|| BotBrowserError::LocatorNotFound(label.clone()))?;
                (resolved.strategy, sel)
            }
            Err(err) => {
                if let Some(css) = locator
                    .css_selector
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    (Some("css_selector".to_string()), css.to_string())
                } else {
                    self.record_op(
                        "upload_sandboxed_files",
                        &label,
                        started,
                        false,
                        Some(err.to_string()),
                    );
                    return Err(err);
                }
            }
        };

        if let Err(err) = self
            .bridge
            .upload_sandboxed_files(&sandbox, &selector, &canonical_paths)
            .await
        {
            self.record_op(
                "upload_sandboxed_files",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        }

        let duration_ms = self.record_op(
            "upload_sandboxed_files",
            &label,
            started,
            true,
            Some(format!("files={}", canonical_paths.len())),
        );
        Ok(ActionOutcome {
            ok: true,
            operation: "upload_sandboxed_files".to_string(),
            duration_ms,
            matched_strategy,
            matched_selector: Some(selector),
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn extract_text_locator(
        &self,
        locator: &SemanticLocator,
    ) -> Result<String, BotBrowserError> {
        let started = Instant::now();
        let label = locator.display_label();
        if locator.is_sensitive_hint() {
            let err = BotBrowserError::Cdp(format!(
                "refusing to extract value from sensitive locator ({label})"
            ));
            self.record_op(
                "extract_text_locator",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        }
        let resolved = match self.resolve_locator_internal(locator, false, false).await {
            Ok(r) => r,
            Err(e) => {
                self.record_op(
                    "extract_text_locator",
                    &label,
                    started,
                    false,
                    Some(e.to_string()),
                );
                return Err(e);
            }
        };

        if resolved.is_sensitive {
            let err = BotBrowserError::Cdp(format!(
                "refusing to extract value from sensitive field ({label})"
            ));
            self.record_op(
                "extract_text_locator",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        }

        self.record_op("extract_text_locator", &label, started, true, None);
        Ok(resolved.text.unwrap_or_default())
    }

    async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
        let started = Instant::now();
        let res = self.bridge.capture_screenshot_png(false).await;
        self.record_op(
            "capture_screenshot",
            "viewport",
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
    }

    async fn export_cookies(
        &self,
        domain_filter: Option<&str>,
    ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        let started = Instant::now();
        let res = self.bridge.get_browser_cookies(domain_filter).await;
        self.record_op(
            "export_cookies",
            domain_filter.unwrap_or("*"),
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
    }

    async fn import_cookies(&self, cookies: &[BrowserCookie]) -> Result<usize, BotBrowserError> {
        let started = Instant::now();
        let mut valid: Vec<BrowserCookie> = Vec::with_capacity(cookies.len());
        for cookie in cookies {
            let has_disallowed = |s: &str| {
                s.chars()
                    .any(|c| c.is_ascii_control() || matches!(c, '\r' | '\n' | '\0' | ';'))
            };
            if has_disallowed(&cookie.name)
                || has_disallowed(&cookie.value)
                || has_disallowed(&cookie.domain)
                || has_disallowed(&cookie.path)
            {
                let err = BotBrowserError::CookieImport(
                    "cookie contains disallowed control characters or ';'".to_string(),
                );
                self.record_op(
                    "import_cookies",
                    format!("{} cookies", cookies.len()),
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
            if cookie.name.trim().is_empty() {
                continue;
            }
            let mut normalized = cookie.clone();
            if let Err(err) = crate::session_import::validate_and_normalize_cookie(&mut normalized) {
                self.record_op(
                    "import_cookies",
                    format!("{} cookies", cookies.len()),
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
            valid.push(normalized);
        }
        let res = self.bridge.set_browser_cookies(&valid).await;
        self.record_op(
            "import_cookies",
            format!("{} cookies", valid.len()),
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
    }

    async fn dispatch_pointer_event(&self, event: PointerInputEvent) -> Result<(), BotBrowserError> {
        if !event.x.is_finite()
            || !event.y.is_finite()
            || !event.delta_x.is_finite()
            || !event.delta_y.is_finite()
        {
            return Err(BotBrowserError::Cdp(format!(
                "dispatch_pointer_event requires finite coordinates and deltas, got x={}, y={}, delta_x={}, delta_y={}",
                event.x, event.y, event.delta_x, event.delta_y
            )));
        }
        let cdp_type = match event.kind {
            PointerEventKind::Move => "mouseMoved",
            PointerEventKind::Down => "mousePressed",
            PointerEventKind::Up => "mouseReleased",
            PointerEventKind::Wheel => "mouseWheel",
        };
        let mut params = json!({
            "type": cdp_type,
            "x": event.x,
            "y": event.y,
            "button": event.button.as_cdp_str(),
            "modifiers": event.modifiers,
        });
        if matches!(event.kind, PointerEventKind::Down | PointerEventKind::Up) {
            if let Some(obj) = params.as_object_mut() {
                obj.insert("clickCount".to_string(), json!(event.click_count.max(1)));
            }
        }
        if event.kind == PointerEventKind::Wheel {
            if let Some(obj) = params.as_object_mut() {
                obj.insert("deltaX".to_string(), json!(event.delta_x));
                obj.insert("deltaY".to_string(), json!(event.delta_y));
            }
        }
        self.bridge
            .send_guarded_command("Input.dispatchMouseEvent", params)
            .await
            .map(|_| ())
    }

    async fn dispatch_key_event(&self, event: KeyInputEvent) -> Result<(), BotBrowserError> {
        if event.kind == KeyEventKind::Char {
            if let Some(text) = event.text.as_deref().filter(|t| !t.is_empty()) {
                let use_insert_text =
                    event.key == "Unidentified" || text.chars().count() > 1 || !text.is_ascii();
                if use_insert_text {
                    return self.bridge.insert_text(text).await.map(|_| ());
                }
            }
        }

        let cdp_type = match event.kind {
            KeyEventKind::KeyDown => "keyDown",
            KeyEventKind::KeyUp => "keyUp",
            KeyEventKind::Char => "char",
        };
        let mut params = json!({
            "type": cdp_type,
            "key": event.key,
            "modifiers": event.modifiers,
        });
        if let Some(obj) = params.as_object_mut() {
            if let Some(code) = event.code {
                obj.insert("code".to_string(), Value::String(code));
            }
            if let Some(text) = event.text {
                obj.insert("text".to_string(), Value::String(text));
            }
            if let Some(vk) = event.windows_virtual_key_code {
                obj.insert("windowsVirtualKeyCode".to_string(), json!(vk));
            }
        }
        self.bridge
            .send_guarded_command("Input.dispatchKeyEvent", params)
            .await
            .map(|_| ())
    }

    fn performance_metrics(&self) -> BrowserPerformanceMetrics {
        self.telemetry.lock().snapshot()
    }

    fn cdp_bridge(&self) -> Option<&Arc<CdpBridge>> {
        Some(&self.bridge)
    }

    async fn set_viewport(
        &self,
        width: u32,
        height: u32,
        device_scale_factor: f64,
    ) -> Result<bool, BotBrowserError> {
        if let Some((host, tab_id)) = self.bridge.transport().cef_surface_target() {
            if host.ui_viewport().is_some() {
                return Ok(true);
            }
            let dpr = if device_scale_factor.is_finite() {
                device_scale_factor.clamp(1.0, 4.0) as f32
            } else {
                1.0
            };
            host.resize(
                tab_id,
                width.clamp(240, 4096) as f32,
                height.clamp(200, 4096) as f32,
                dpr,
            );
            return Ok(true);
        }
        match self.bridge.set_viewport(width, height, device_scale_factor).await {
            Ok(()) => Ok(true),
            // Lightweight mock transports may not implement Emulation.setDeviceMetricsOverride,
            // but transport disconnects, timeouts, and secret-fill locks must propagate.
            Err(err @ (BotBrowserError::Cdp(_) | BotBrowserError::Unsupported(_))) => {
                tracing::debug!(
                    phase = "set_viewport",
                    width,
                    height,
                    error = %err,
                    "viewport override unsupported by CDP transport; continuing with default viewport"
                );
                Ok(false)
            }
            Err(fatal) => Err(fatal),
        }
    }

    fn cef_surface_target(&self) -> Option<(Arc<crate::engine::CefEngineHost>, u64)> {
        self.bridge.transport().cef_surface_target()
    }

    async fn health_report(&self) -> BrowserHealthReport {
        if let Some((host, tab_id)) = self.cef_surface_target() {
            return crate::engine::backend_bridge::cef_tab_health_report(&host, tab_id).await;
        }
        let url = self.current_url().await.unwrap_or_default();
        let title = self.page_title().await.unwrap_or_default();
        BrowserHealthReport::healthy_minimal(self.backend_kind(), url, title)
    }

    async fn recover(&self, action: &str) -> Result<String, BotBrowserError> {
        if let Some((host, tab_id)) = self.cef_surface_target() {
            return crate::engine::backend_bridge::cef_tab_recover(&host, tab_id, action).await;
        }
        match action.trim().to_ascii_lowercase().as_str() {
            "" | "inspect" => Ok("Inspected browser tab health.".to_owned()),
            "reload" | "hard_reload" => {
                self.reload().await?;
                Ok("Reloaded browser tab.".to_owned())
            }
            other => Err(BotBrowserError::Cdp(format!(
                "recovery action '{other}' is not supported by {:?} backend",
                self.backend_kind()
            ))),
        }
    }

    async fn close(&self) -> Result<(), BotBrowserError> {
        let mut lifecycle = self.lifecycle.lock().await.take();
        if let Some(ref mut lc) = lifecycle {
            match lc {
                BackendLifecycle::Chrome { child } => {
                    let _ = tokio::time::timeout(
                        Duration::from_millis(250),
                        self.bridge.close_transport(),
                    )
                    .await;
                    if let Some(mut proc_child) = child.take() {
                        terminate_chrome_child_now(&mut proc_child);
                        if tokio::time::timeout(Duration::from_secs(3), proc_child.wait())
                            .await
                            .is_err()
                        {
                            tracing::warn!(
                                phase = "chrome_backend_close",
                                "Chrome child process did not exit within 3s after kill signal"
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct ResolvedLocatorPayload {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    strategy: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    is_sensitive: bool,
    #[serde(default)]
    selector: Option<String>,
    #[serde(default)]
    rect: Option<ElementRect>,
    #[serde(default)]
    center_x: Option<f64>,
    #[serde(default)]
    center_y: Option<f64>,
    #[serde(default)]
    hit_verified: Option<bool>,
    #[serde(default)]
    text: Option<String>,
}

fn parse_resolved_value<T: for<'de> Deserialize<'de>>(
    val: Value,
    op_name: &str,
) -> Result<T, BotBrowserError> {
    if let Some(json_str) = val.as_str() {
        serde_json::from_str::<T>(json_str)
            .map_err(|e| BotBrowserError::Cdp(format!("{op_name}: invalid JSON payload: {e}")))
    } else {
        serde_json::from_value::<T>(val)
            .map_err(|e| BotBrowserError::Cdp(format!("{op_name}: unexpected result shape: {e}")))
    }
}

fn extract_eval_value(res: &Value) -> Option<&Value> {
    crate::cdp::extract_eval_value(res)
}

fn parse_eval_json<T: for<'de> Deserialize<'de>>(
    res: &Value,
    op_name: &str,
) -> Result<T, BotBrowserError> {
    crate::cdp::parse_eval_json(res, op_name)
}

pub fn build_resolve_locator_js(
    locator: &SemanticLocator,
    scroll_into_view: bool,
    focus: bool,
) -> Result<String, BotBrowserError> {
    let loc_json = serde_json::to_string(locator)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing SemanticLocator: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let scroll_flag = if scroll_into_view { "true" } else { "false" };
    let focus_flag = if focus { "true" } else { "false" };

    let template = r####"(() => {
  const loc = __LOC_JSON__;
  const shouldScroll = __SCROLL_FLAG__;
  const shouldFocus = __FOCUS_FLAG__;
  const vw = Number(window.innerWidth || document.documentElement.clientWidth || 0);
  const vh = Number(window.innerHeight || document.documentElement.clientHeight || 0);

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

  function isVisible(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.hidden || el.getAttribute("aria-hidden") === "true" || el.hasAttribute("inert")) return false;
    try {
      const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
      const style = win.getComputedStyle(el);
      if (style && (style.display === "none" || style.visibility === "hidden" || style.visibility === "collapse" || style.opacity === "0")) {
        return false;
      }
    } catch (_) {}
    if (typeof el.getBoundingClientRect === "function") {
      const r = el.getBoundingClientRect();
      if (r && (r.width > 0 || r.height > 0)) return true;
    }
    return (el.offsetWidth || 0) > 0 || (el.offsetHeight || 0) > 0 || (typeof el.getClientRects === "function" && el.getClientRects().length > 0);
  }

  const OVERLAY_CONTAINER_MATCH =
    ".cdk-overlay-pane, .cdk-overlay-container, [data-radix-popper-content-wrapper], [data-floating-ui-portal], .MuiPopover-root, .MuiMenu-paper, .ant-dropdown, .ant-select-dropdown, .ant-popover, .ant-modal, .ant-drawer, .ant-picker-dropdown, .ant-cascader-menus, .el-select-dropdown, .el-autocomplete-suggestion, .el-cascader__dropdown, .el-dropdown-menu, .el-popper, .el-dialog, .el-message-box, .el-drawer, .el-picker-panel, .el-popover, .n-popover, .n-modal, .n-base-select-menu, .arco-select-popup, .arco-trigger-popup, .t-popup, .ivu-select-dropdown, .layui-layer, .v-overlay__content, .tippy-box, [popover]:popover-open";
  const ENTERPRISE_ITEM_MATCH =
    ".el-select-dropdown__item, .el-dropdown-menu__item, .el-autocomplete-suggestion li, .el-cascader-node, .el-menu-item, .el-submenu__title, .el-sub-menu__title, .el-tabs__item, .el-radio, .el-checkbox, .el-switch, .el-tree-node__content, .el-date-table td.available, .ant-select-item-option, .ant-dropdown-menu-item, .ant-menu-item, .ant-tabs-tab, .ant-cascader-menu-item, .ant-tree-node-content-wrapper, .n-base-select-option, .arco-select-option, .t-select-option, .ivu-select-item";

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

  function isInViewport(el, ox, oy) {
    if (vw <= 0 || vh <= 0 || typeof el.getBoundingClientRect !== "function") return true;
    const r = el.getBoundingClientRect();
    if (!r) return false;
    const x = Number(r.x || 0) + ox;
    const y = Number(r.y || 0) + oy;
    return (x + Number(r.width || 0) > 0) && (x < vw) && (y + Number(r.height || 0) > 0) && (y < vh);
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

  function elementText(el) {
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

  function isActionableInteractive(el) {
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || "").toLowerCase();
    const role = String(el.getAttribute("role") || "").toLowerCase();
    if (tag === "button" || tag === "a" || tag === "input" || tag === "select" || tag === "textarea" || tag === "summary" || tag === "label") {
      return true;
    }
    const ce = el.getAttribute("contenteditable");
    if (ce !== null && ce !== "false") return true;
    if (ACTIONABLE_ROLES.has(role)) return true;
    try {
      if (typeof el.matches === "function" && el.matches(ENTERPRISE_ITEM_MATCH)) return true;
    } catch (_) {}
    if (role && CONTAINER_ROLES.has(role)) return false;
    if (el.hasAttribute("aria-haspopup") || el.hasAttribute("aria-expanded") || el.hasAttribute("onclick") || el.hasAttribute("ng-click")) return true;
    const ti = el.getAttribute("tabindex");
    if (ti !== null && ti !== "-1") return true;
    return false;
  }

  function getFrameOffset(el) {
    let ox = 0;
    let oy = 0;
    let curDoc = el && el.ownerDocument;
    let guard = 0;
    while (curDoc && curDoc !== document && guard < 6) {
      guard++;
      const win = curDoc.defaultView;
      const frameEl = win && win.frameElement;
      if (!frameEl || typeof frameEl.getBoundingClientRect !== "function") break;
      const fr = frameEl.getBoundingClientRect();
      ox += Number(fr.x || 0);
      oy += Number(fr.y || 0);
      curDoc = frameEl.ownerDocument;
    }
    return { ox, oy };
  }

  function pickPreferred(candidates, anchorLower) {
    if (!candidates || candidates.length === 0) return null;
    const scored = candidates.map((el, idx) => {
      const vis = isVisible(el) ? 1 : 0;
      const ov = isInActiveOverlay(el) ? 1 : 0;
      const off = getFrameOffset(el);
      const vp = isInViewport(el, off.ox, off.oy) ? 1 : 0;
      const txt = elementText(el);
      const txtLower = txt.toLowerCase();
      const exact = anchorLower ? (txtLower === anchorLower ? 1 : 0) : 0;
      const act = isActionableInteractive(el) ? 1 : 0;
      const len = txt.length || 9999;
      return { el, idx, vis, ov, vp, exact, act, len };
    });
    scored.sort((a, b) =>
      (b.vis - a.vis) ||
      (b.ov - a.ov) ||
      (b.exact - a.exact) ||
      (b.act - a.act) ||
      (b.vp - a.vp) ||
      (a.len - b.len) ||
      (a.idx - b.idx)
    );
    return scored[0].el;
  }

  function isSensitive(el) {
    const t = String((typeof el.getAttribute === "function" ? el.getAttribute("type") : "") || el.type || "").toLowerCase();
    const ac = String((typeof el.getAttribute === "function" ? el.getAttribute("autocomplete") : "") || "").toLowerCase();
    const nm = String((typeof el.getAttribute === "function" ? el.getAttribute("name") : "") || "").toLowerCase();
    const eid = String((typeof el.getAttribute === "function" ? el.getAttribute("id") : "") || "").toLowerCase();
    const aria = String((typeof el.getAttribute === "function" ? el.getAttribute("aria-label") : "") || "").toLowerCase();
    const ph = String((typeof el.getAttribute === "function" ? el.getAttribute("placeholder") : "") || "").toLowerCase();
    const tid = String((typeof el.getAttribute === "function" ? el.getAttribute("data-testid") : "") || "").toLowerCase();
    const hay = [ac, nm, eid, aria, ph, tid].join(" ");
    return (
      t === "password" ||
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
      hay.includes("ct0") ||
      /(?:^|[^a-z0-9])(otp|token|pin)(?:[^a-z0-9]|$)/.test(hay)
    );
  }

  function cssPath(el) {
    if (el.id) {
      try { return "#" + CSS.escape(el.id); } catch (_) { return "#" + el.id; }
    }
    const tid = el.getAttribute("data-testid");
    if (tid) {
      return '[data-testid="' + String(tid).replace(/"/g, '\\"') + '"]';
    }
    const nm = el.getAttribute("name");
    const tag = (el.tagName || "div").toLowerCase();
    if (nm) {
      return tag + '[name="' + String(nm).replace(/"/g, '\\"') + '"]';
    }
    return tag;
  }

  function implicitRole(el) {
    const explicit = el.getAttribute("role");
    if (explicit) return String(explicit).toLowerCase();
    const tag = String(el.tagName || "").toLowerCase();
    if (tag === "a" && el.hasAttribute("href")) return "link";
    if (tag === "button") return "button";
    if (tag === "textarea") return "textbox";
    if (tag === "select") return "combobox";
    if (tag === "summary") return "button";
    if (tag === "input") {
      const tp = String(el.getAttribute("type") || "text").toLowerCase();
      if (tp === "submit" || tp === "button" || tp === "reset") return "button";
      if (tp === "checkbox") return "checkbox";
      if (tp === "radio") return "radio";
      if (tp !== "hidden") return "textbox";
    }
    if (/^h[1-6]$/.test(tag)) return "heading";
    return "";
  }

  let cachedDeepRoots = null;
  function getDeepRoots() {
    if (cachedDeepRoots) return cachedDeepRoots;
    const roots = [document];
    const queue = [document];
    let guard = 0;
    while (queue.length > 0 && guard < 64) {
      guard++;
      const cur = queue.shift();
      let all = [];
      try { all = Array.from(cur.querySelectorAll("*")); } catch (_) {}
      for (const el of all) {
        if (el.shadowRoot) {
          roots.push(el.shadowRoot);
          queue.push(el.shadowRoot);
        }
        if (String(el.tagName || "").toLowerCase() === "iframe") {
          try {
            if (el.contentDocument) {
              roots.push(el.contentDocument);
              queue.push(el.contentDocument);
            }
          } catch (_) {}
        }
      }
    }
    cachedDeepRoots = roots;
    return roots;
  }

  function deepQueryAll(sel) {
    const out = [];
    for (const r of getDeepRoots()) {
      try {
        const list = r.querySelectorAll(sel);
        for (const el of list) out.push(el);
      } catch (_) {}
    }
    return out;
  }

  let cachedAllEls = null;
  function getAllEls() {
    if (!cachedAllEls) {
      cachedAllEls = deepQueryAll("*");
    }
    return cachedAllEls;
  }

  function escapeAttrVal(v) {
    return String(v).replace(/\\/g, "\\\\").replace(/"/g, '\\"');
  }

  function normalizeRefId(raw) {
    const s = String(raw || "").trim().replace(/^@/, "");
    if (/^el_\d+$/.test(s)) return s;
    const m = /^e(\d+)$/i.exec(s);
    if (m) return "el_" + m[1];
    if (/^\d+$/.test(s)) return "el_" + s;
    return s;
  }

  let matched = null;
  let strategy = null;

  // 0. Direct O(1) ref_id lookup from latest snapshot (supports el_1, e1, @e1, @el_1)
  if (loc.ref_id && window.__fabushiSnapshot && window.__fabushiSnapshot.refs) {
    const refs = window.__fabushiSnapshot.refs;
    const entry = refs.get(String(loc.ref_id)) || refs.get(normalizeRefId(loc.ref_id));
    if (entry && entry.el && entry.el.isConnected) {
      matched = entry.el;
      strategy = "ref_id";
    }
  }

  if (!matched && loc.test_id) {
    let cands = deepQueryAll('[data-testid="' + escapeAttrVal(loc.test_id) + '"]');
    if (cands.length === 0) {
      cands = getAllEls().filter(el => el.getAttribute && el.getAttribute("data-testid") === loc.test_id);
    }
    matched = pickPreferred(cands, null);
    if (matched) strategy = "test_id";
  }

  if (!matched && loc.aria_label) {
    const roleWant = loc.role ? String(loc.role).toLowerCase() : null;
    let cands = deepQueryAll('[aria-label="' + escapeAttrVal(loc.aria_label) + '"]');
    if (cands.length === 0) {
      const wantLower = String(loc.aria_label).trim().toLowerCase();
      cands = getAllEls().filter(el => {
        const al = el.getAttribute && el.getAttribute("aria-label");
        return al && String(al).trim().toLowerCase() === wantLower;
      });
    }
    if (roleWant) {
      matched = pickPreferred(cands.filter(el => implicitRole(el) === roleWant), null);
    }
    if (!matched) matched = pickPreferred(cands, null);
    if (matched) strategy = "aria_label";
  }

  if (!matched && loc.name_attr) {
    let cands = deepQueryAll('[name="' + escapeAttrVal(loc.name_attr) + '"]');
    if (cands.length === 0) {
      cands = getAllEls().filter(el => el.getAttribute && el.getAttribute("name") === loc.name_attr);
    }
    matched = pickPreferred(cands, null);
    if (matched) strategy = "name_attr";
  }

  if (!matched && loc.role && loc.text_anchor) {
    const roleWant = String(loc.role).toLowerCase();
    const anchor = String(loc.text_anchor).replace(/\s+/g, " ").trim().toLowerCase();
    const targeted = deepQueryAll('a, button, input, select, textarea, summary, h1, h2, h3, h4, h5, h6, [role], [contenteditable]:not([contenteditable="false"])');
    const roleCands = targeted.filter(el => implicitRole(el) === roleWant);
    const exact = roleCands.filter(el => elementText(el).toLowerCase() === anchor);
    const partial = exact.length > 0 ? exact : roleCands.filter(el => elementText(el).toLowerCase().includes(anchor));
    matched = pickPreferred(partial, anchor);
    if (matched) strategy = "role_and_text";
  }

  function filterLeafElements(cands) {
    if (cands.length <= 1) return cands;
    const candSet = new Set(cands);
    const hasDescendant = new Set();
    for (const el of cands) {
      let cur = el.parentElement || (el.getRootNode && el.getRootNode().host) || null;
      let guard = 0;
      while (cur && guard < 64) {
        guard++;
        if (candSet.has(cur)) hasDescendant.add(cur);
        cur = cur.parentElement || (cur.getRootNode && cur.getRootNode().host) || null;
      }
    }
    return cands.filter(el => !hasDescendant.has(el));
  }

  if (!matched && loc.text_anchor) {
    const anchor = String(loc.text_anchor).replace(/\s+/g, " ").trim().toLowerCase();
    // Exclude container roles (menu, listbox, dialog, region, group, etc.) so partial matches
    // never snap to an outer popup container instead of the specific menuitem/button inside it.
    const rawInteractive = deepQueryAll('a, button, input, select, textarea, summary, [role], label, [tabindex]:not([tabindex="-1"]), [aria-haspopup], [contenteditable]:not([contenteditable="false"])');
    const interactive = rawInteractive.filter(isActionableInteractive);
    const iExact = interactive.filter(el => elementText(el).toLowerCase() === anchor);
    const iPart = iExact.length > 0 ? iExact : interactive.filter(el => elementText(el).toLowerCase().includes(anchor));
    // Prefer leaf interactive controls over outer interactive wrappers when both match (O(N * depth))
    const leafInteractive = filterLeafElements(iPart);
    matched = pickPreferred(leafInteractive.length > 0 ? leafInteractive : iPart, anchor);
    if (!matched) {
      const leafCands = getAllEls().filter(el => {
        const tag = String(el.tagName || "").toLowerCase();
        if (tag === "html" || tag === "body" || tag === "script" || tag === "style" || tag === "svg") return false;
        const r = String(el.getAttribute("role") || "").toLowerCase();
        if (r && CONTAINER_ROLES.has(r)) return false;
        return elementText(el).toLowerCase().includes(anchor);
      });
      const deepest = filterLeafElements(leafCands);
      matched = pickPreferred((deepest.length > 0 ? deepest : leafCands).slice(0, 64), anchor);
    }
    if (matched) strategy = "text_anchor";
  }

  if (!matched && loc.css_selector) {
    const cands = deepQueryAll(loc.css_selector);
    matched = pickPreferred(cands, null);
    if (matched) strategy = "css_selector";
  }

  if (!matched && loc.role) {
    const roleWant = String(loc.role).toLowerCase();
    const targeted = deepQueryAll('a, button, input, select, textarea, summary, h1, h2, h3, h4, h5, h6, [role], [contenteditable]:not([contenteditable="false"])');
    const cands = targeted.filter(el => implicitRole(el) === roleWant);
    matched = pickPreferred(cands, null);
    if (matched) strategy = "role";
  }

  if (!matched) {
    return JSON.stringify({ found: false });
  }

  try { window.__fabushiLastResolved = matched; } catch (_) {}

  // Only scrollIntoView if the element is actually outside the viewport — avoids dismissing
  // open Angular Material / Radix / MUI popups that close on scroll events.
  if (shouldScroll && typeof matched.scrollIntoView === "function") {
    const preOff = getFrameOffset(matched);
    if (!isInViewport(matched, preOff.ox, preOff.oy)) {
      try { matched.scrollIntoView({ block: "nearest", inline: "nearest" }); } catch (_) {}
    }
  }
  if (shouldFocus && typeof matched.focus === "function") {
    try { matched.focus(); } catch (_) {}
  }

  const finalOff = getFrameOffset(matched);
  const rRaw = typeof matched.getBoundingClientRect === "function" ? matched.getBoundingClientRect() : null;
  const dpr = Number(window.devicePixelRatio || 1);
  const rect = rRaw ? {
    x: Number(rRaw.x || 0) + finalOff.ox,
    y: Number(rRaw.y || 0) + finalOff.oy,
    width: Number(rRaw.width || 0),
    height: Number(rRaw.height || 0),
    device_pixel_ratio: dpr
  } : null;

  function deepElementFromPoint(px, py) {
    if (typeof document.elementFromPoint !== "function") return null;
    let doc = document;
    let lx = px;
    let ly = py;
    let cur = null;
    for (let i = 0; i < 8; i++) {
      let hit = null;
      try { hit = doc.elementFromPoint(lx, ly); } catch (_) { break; }
      if (!hit || hit === cur) break;
      cur = hit;
      if (hit.shadowRoot && typeof hit.shadowRoot.elementFromPoint === "function") {
        doc = hit.shadowRoot;
        continue;
      }
      if (String(hit.tagName || "").toLowerCase() === "iframe") {
        try {
          if (hit.contentDocument && typeof hit.contentDocument.elementFromPoint === "function") {
            const fr = hit.getBoundingClientRect();
            lx -= Number(fr.x || 0);
            ly -= Number(fr.y || 0);
            doc = hit.contentDocument;
            continue;
          }
        } catch (_) {}
      }
      break;
    }
    return cur;
  }

  function isTargetHit(target, hit) {
    if (!target || !hit) return false;
    if (target === hit) return true;
    try {
      if (typeof target.contains === "function" && target.contains(hit)) return true;
      if (typeof hit.contains === "function" && hit.contains(target)) return true;
    } catch (_) {}
    // Check shadow host chain from hit up to target
    let cur = hit;
    let guard = 0;
    while (cur && guard < 12) {
      guard++;
      if (cur === target) return true;
      cur = cur.parentElement || (cur.getRootNode && cur.getRootNode().host) || null;
    }
    return false;
  }

  let cx = rect && rect.width > 0 ? rect.x + rect.width / 2 : null;
  let cy = rect && rect.height > 0 ? rect.y + rect.height / 2 : null;
  let hitVerified = null;
  if (rect && rect.width > 0 && rect.height > 0 && typeof document.elementFromPoint === "function") {
    const probes = [
      [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5],
      [rect.x + rect.width * 0.25, rect.y + rect.height * 0.5],
      [rect.x + rect.width * 0.75, rect.y + rect.height * 0.5],
      [rect.x + rect.width * 0.5, rect.y + rect.height * 0.25],
      [rect.x + rect.width * 0.5, rect.y + rect.height * 0.75]
    ];
    hitVerified = false;
    for (const [px, py] of probes) {
      const hit = deepElementFromPoint(px, py);
      if (isTargetHit(matched, hit)) {
        cx = px;
        cy = py;
        hitVerified = true;
        break;
      }
    }
  }

  const sensitive = isSensitive(matched);
  const tag = String(matched.tagName || "").toLowerCase();
  let safeText = "";
  if (!sensitive) {
    if ((tag === "input" || tag === "textarea" || tag === "select") && typeof matched.value === "string" && matched.value.length > 0) {
      safeText = matched.value;
    } else {
      safeText = elementText(matched);
    }
  }

  return JSON.stringify({
    found: true,
    strategy,
    tag,
    is_sensitive: sensitive,
    selector: cssPath(matched),
    rect,
    center_x: cx,
    center_y: cy,
    hit_verified: hitVerified,
    text: safeText
  });
})()"####;

    Ok(template
        .replace("__LOC_JSON__", &loc_json)
        .replace("__SCROLL_FLAG__", scroll_flag)
        .replace("__FOCUS_FLAG__", focus_flag))
}

pub fn decode_png_to_rgba(png_bytes: &[u8]) -> Result<OffscreenFrameBuffer, BotBrowserError> {
    let _ = crate::cdp::validate_png_dimensions(png_bytes, "decode_png_to_rgba")?;
    let img = image::load_from_memory_with_format(png_bytes, ImageFormat::Png)
        .map_err(|e| BotBrowserError::Cdp(format!("failed to decode PNG frame: {e}")))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(OffscreenFrameBuffer {
        width,
        height,
        rgba_bytes: rgba.into_raw(),
        captured_at_ms: Utc::now().timestamp_millis(),
    })
}

pub const fn origin_deny_code_str(code: browser_policy::OriginDenyCode) -> &'static str {
    match code {
        browser_policy::OriginDenyCode::InvalidSchemeOrCredentials => {
            "invalid_scheme_or_credentials"
        }
        browser_policy::OriginDenyCode::PrivateOrMetadataNetwork => "private_or_metadata_network",
        browser_policy::OriginDenyCode::ExtensionOrigin => "extension_origin",
        browser_policy::OriginDenyCode::ExplicitBlocklist => "explicit_blocklist",
        browser_policy::OriginDenyCode::LoopbackDisabled => "loopback_disabled",
    }
}

/// Canonicalizes a navigation URL using WHATWG/UTS #46 parsing (`url::Url::parse`) to
/// eliminate parser differentials between policy evaluation and Chromium/CEF navigation.
///
/// Rejects empty URLs, ASCII control characters, extension schemes, non-`http(s)` schemes (except
/// `about:blank`), and embedded `user:pass@` credentials.
pub fn canonicalize_navigation_url(raw_url: &str) -> Result<String, BotBrowserError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(BotBrowserError::OriginDenied {
            code: origin_deny_code_str(browser_policy::OriginDenyCode::InvalidSchemeOrCredentials)
                .to_string(),
            reason: "empty navigation URL".to_string(),
        });
    }
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok("about:blank".to_string());
    }
    if browser_policy::extension_origin(trimmed) {
        return Err(BotBrowserError::OriginDenied {
            code: origin_deny_code_str(browser_policy::OriginDenyCode::ExtensionOrigin).to_string(),
            reason: browser_policy::extension_page_refusal(trimmed),
        });
    }
    if trimmed.chars().any(|c| c.is_ascii_control()) {
        return Err(BotBrowserError::OriginDenied {
            code: origin_deny_code_str(browser_policy::OriginDenyCode::InvalidSchemeOrCredentials)
                .to_string(),
            reason: "navigation URL must not contain ASCII control characters".to_string(),
        });
    }
    let parsed = url::Url::parse(trimmed).map_err(|err| BotBrowserError::OriginDenied {
        code: origin_deny_code_str(browser_policy::OriginDenyCode::InvalidSchemeOrCredentials)
            .to_string(),
        reason: format!("invalid navigation URL: {err}"),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(BotBrowserError::OriginDenied {
            code: origin_deny_code_str(browser_policy::OriginDenyCode::InvalidSchemeOrCredentials)
                .to_string(),
            reason: format!("unsupported navigation scheme '{}'", parsed.scheme()),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(BotBrowserError::OriginDenied {
            code: origin_deny_code_str(browser_policy::OriginDenyCode::InvalidSchemeOrCredentials)
                .to_string(),
            reason: "embedded credentials in URL are prohibited".to_string(),
        });
    }
    if parsed.host().is_none() {
        return Err(BotBrowserError::OriginDenied {
            code: origin_deny_code_str(browser_policy::OriginDenyCode::InvalidSchemeOrCredentials)
                .to_string(),
            reason: "navigation URL missing host".to_string(),
        });
    }
    Ok(parsed.to_string())
}

fn evaluate_single_url_policy(
    candidate: &str,
    config: &browser_policy::OriginPolicyConfig,
    session_allowed_origins: &[String],
) -> Result<Option<NormalizedOrigin>, BotBrowserError> {
    let trimmed = candidate.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(None);
    }

    if browser_policy::extension_origin(trimmed) {
        return Err(BotBrowserError::OriginDenied {
            code: origin_deny_code_str(browser_policy::OriginDenyCode::ExtensionOrigin).to_string(),
            reason: browser_policy::extension_page_refusal(trimmed),
        });
    }

    if let Some(refusal) = browser_policy::frame_guard(trimmed, true, &[]) {
        return Err(BotBrowserError::OriginDenied {
            code: origin_deny_code_str(browser_policy::OriginDenyCode::InvalidSchemeOrCredentials)
                .to_string(),
            reason: refusal.agent_message(false).to_string(),
        });
    }

    match browser_policy::evaluate_origin_policy(trimmed, config, session_allowed_origins) {
        browser_policy::OriginDecision::Allow { .. } => {
            let parsed = NormalizedOrigin::parse(trimmed)?;
            Ok(Some(parsed))
        }
        browser_policy::OriginDecision::NeedsApproval {
            origin,
            host,
            is_loopback,
            display_warning,
        } => Err(BotBrowserError::OriginApprovalRequired {
            origin,
            host,
            is_loopback,
            display_warning,
        }),
        browser_policy::OriginDecision::Deny { code, reason } => {
            Err(BotBrowserError::OriginDenied {
                code: origin_deny_code_str(code).to_string(),
                reason,
            })
        }
    }
}

/// Evaluates `url` (both raw input and WHATWG/UTS #46 canonical ASCII form) against
/// `browser_policy::frame_guard` + `browser_policy::evaluate_origin_policy`, returning the
/// stricter decision (`Deny > NeedsApproval > Allow`) to prevent parser-differential bypasses.
///
/// Returns `Ok(None)` for `about:blank`, `Ok(Some(origin))` for an explicitly allowed HTTP(S)
/// target, `Err(BotBrowserError::OriginApprovalRequired { .. })` when user approval is required,
/// or `Err(BotBrowserError::OriginDenied { .. })` when blocked by SSRF/policy/blocklist rules.
pub fn evaluate_navigation_url_policy(
    url: &str,
    config: &browser_policy::OriginPolicyConfig,
    session_allowed_origins: &[String],
) -> Result<Option<NormalizedOrigin>, BotBrowserError> {
    let trimmed = url.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(None);
    }

    let raw_res = evaluate_single_url_policy(trimmed, config, session_allowed_origins);
    let canonical_url = match canonicalize_navigation_url(trimmed) {
        Ok(canon) => canon,
        Err(canon_err) => {
            // Prefer explicit raw policy deny (e.g., PrivateOrMetadataNetwork / ExplicitBlocklist)
            // over generic URL parse rejection when both reject.
            return match raw_res {
                Err(raw_err @ BotBrowserError::OriginDenied { .. }) => Err(raw_err),
                _ => Err(canon_err),
            };
        }
    };
    let canon_res = evaluate_single_url_policy(&canonical_url, config, session_allowed_origins);

    // Combine raw and canonical decisions strictly: Deny > NeedsApproval > Allow.
    match (raw_res, canon_res) {
        (Err(e @ BotBrowserError::OriginDenied { .. }), _) => Err(e),
        (_, Err(e @ BotBrowserError::OriginDenied { .. })) => Err(e),
        (
            Err(BotBrowserError::OriginApprovalRequired {
                display_warning: raw_warn,
                ..
            }),
            Err(BotBrowserError::OriginApprovalRequired {
                origin,
                host,
                is_loopback,
                display_warning: canon_warn,
            }),
        ) => Err(BotBrowserError::OriginApprovalRequired {
            origin,
            host,
            is_loopback,
            display_warning: raw_warn.or(canon_warn),
        }),
        (Err(e @ BotBrowserError::OriginApprovalRequired { .. }), Ok(_)) => Err(e),
        (Ok(_), Err(e @ BotBrowserError::OriginApprovalRequired { .. })) => Err(e),
        (Err(e), _) => Err(e),
        (_, Err(e)) => Err(e),
        (Ok(_), Ok(canon_origin)) => Ok(canon_origin),
    }
}

/// Validates and canonicalizes `url` into the exact ASCII URL safe to dispatch to Chromium/CEF.
///
/// When `config` is `Some`, full origin policy (including `NeedsApproval` and allow/blocklists)
/// is enforced. When `config` is `None`, default SSRF/private-network/loopback/fullwidth/extension
/// hard blocks are still enforced while allowing public HTTP(S) destinations for backward
/// compatibility.
pub fn validate_and_canonicalize_navigation_url(
    url: &str,
    config: Option<&browser_policy::OriginPolicyConfig>,
    session_allowed_origins: &[String],
) -> Result<(String, Option<NormalizedOrigin>), BotBrowserError> {
    let trimmed = url.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(("about:blank".to_string(), None));
    }

    let policy_owned;
    let (policy_ref, allows_ref, allow_approval_passthrough) = match config {
        Some(cfg) => (cfg, session_allowed_origins, false),
        None => {
            policy_owned = browser_policy::OriginPolicyConfig::default();
            (&policy_owned, &[][..], true)
        }
    };

    let policy_outcome = evaluate_navigation_url_policy(trimmed, policy_ref, allows_ref);
    let canonical_url = match canonicalize_navigation_url(trimmed) {
        Ok(canon) => canon,
        Err(canon_err) => {
            return match policy_outcome {
                Err(raw_err @ BotBrowserError::OriginDenied { .. }) => Err(raw_err),
                _ => Err(canon_err),
            };
        }
    };

    match policy_outcome {
        Ok(origin_opt) => Ok((canonical_url, origin_opt)),
        Err(BotBrowserError::OriginApprovalRequired { origin, .. })
            if allow_approval_passthrough =>
        {
            let parsed = NormalizedOrigin::parse(&origin)
                .or_else(|_| NormalizedOrigin::parse(&canonical_url))?;
            Ok((canonical_url, Some(parsed)))
        }
        Err(err) => Err(err),
    }
}

/// Validates every IP address returned by DNS resolution for `host` against
/// [`browser_policy::is_public_ip`] to block DNS rebinding and public-domain-to-private-IP SSRF
/// (RFC 1918, CGNAT, cloud IMDS `169.254.169.254` / `fd00:ec2::254`, ULA, IPv4-mapped loopback,
/// and unexpected loopback addresses).
///
/// Loopback IPs (`127.0.0.0/8` / `::1`) are permitted ONLY when BOTH:
/// 1. `config` explicitly enables `allow_loopback_dev == true`, AND
/// 2. `host` itself is a canonical loopback host (`localhost` / `*.localhost` / canonical loopback IP).
/// Public hostnames (e.g. `127.0.0.1.nip.io` or rebinding attacker domains) resolving to loopback
/// or private IPs are ALWAYS denied, even when `allow_loopback_dev == true` or allowlisted.
pub fn validate_resolved_ips(
    host: &str,
    resolved_ips: &[std::net::IpAddr],
    config: Option<&browser_policy::OriginPolicyConfig>,
) -> Result<(), BotBrowserError> {
    let trimmed_host = host.trim().trim_end_matches('.');
    let allow_loopback_for_host = config.is_some_and(|c| c.allow_loopback_dev)
        && is_canonical_loopback_hostname(trimmed_host);

    for &ip in resolved_ips {
        if browser_policy::is_public_ip(ip) {
            continue;
        }
        let is_plain_loopback = match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback(),
            std::net::IpAddr::V6(v6) => v6.is_loopback(),
        };
        if allow_loopback_for_host && is_plain_loopback {
            continue;
        }
        return Err(BotBrowserError::OriginDenied {
            code: origin_deny_code_str(browser_policy::OriginDenyCode::PrivateOrMetadataNetwork)
                .to_string(),
            reason: format!(
                "DNS resolution for host '{trimmed_host}' returned non-public IP '{ip}' (blocked against DNS rebinding / SSRF)."
            ),
        });
    }
    Ok(())
}

fn is_canonical_loopback_hostname(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if host.len() > 10 && host.as_bytes()[host.len() - 10..].eq_ignore_ascii_case(b".localhost") {
        return true;
    }
    browser_policy::is_strict_loopback_ip(host)
}

/// Asynchronously resolves non-literal DNS hostnames in `canonical_url` via
/// [`tokio::net::lookup_host`] and verifies every resolved [`std::net::IpAddr`] with
/// [`validate_resolved_ips`].
///
/// Offline / NXDOMAIN / DNS-timeout failures do not cause false denials (the browser engine will
/// fail its own connection with `ERR_NAME_NOT_RESOLVED` and unit tests remain offline-safe);
/// any host that *does* resolve to a private, loopback (for non-loopback domains), link-local/IMDS,
/// or reserved IP is rejected immediately before navigation.
pub async fn validate_navigation_dns_ips(
    canonical_url: &str,
    config: Option<&browser_policy::OriginPolicyConfig>,
) -> Result<(), BotBrowserError> {
    let trimmed = canonical_url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(());
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return Ok(());
    };
    let domain = match parsed.host() {
        Some(url::Host::Domain(d)) => d.to_string(),
        _ => return Ok(()),
    };
    let port = parsed.port_or_known_default().unwrap_or(443);

    let lookup = tokio::time::timeout(
        Duration::from_millis(1500),
        tokio::net::lookup_host((domain.as_str(), port)),
    )
    .await;

    let Ok(Ok(addrs)) = lookup else {
        return Ok(());
    };
    let ips: Vec<std::net::IpAddr> = addrs.map(|sa| sa.ip()).collect();
    if ips.is_empty() {
        return Ok(());
    }
    validate_resolved_ips(&domain, &ips, config)
}

/// Validates an HTTP(S) navigation URL against an explicit [`browser_policy::OriginPolicyConfig`]
/// and session allowlist, returning its canonical [`NormalizedOrigin`].
pub fn validate_navigation_url_with_policy(
    url: &str,
    config: &browser_policy::OriginPolicyConfig,
    session_allowed_origins: &[String],
) -> Result<NormalizedOrigin, BotBrowserError> {
    match evaluate_navigation_url_policy(url, config, session_allowed_origins)? {
        Some(origin) => Ok(origin),
        None => Err(BotBrowserError::InvalidOrigin(
            "about:blank does not have an HTTP(S) origin".to_string(),
        )),
    }
}

/// Backward-compatible navigation URL validator that unconditionally enforces
/// [`browser_policy::allowed_destination`], [`browser_policy::frame_guard`], and
/// [`browser_policy::is_public_http_url`] (via [`browser_policy::evaluate_origin_policy`]) to
/// block SSRF, private networks, metadata services, obfuscated/fullwidth IPs, loopback (unless
/// explicitly opted into via policy), extensions, and embedded credentials.
pub fn validate_navigation_url(url: &str) -> Result<NormalizedOrigin, BotBrowserError> {
    let trimmed = url.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Err(BotBrowserError::InvalidOrigin(
            "about:blank does not have an HTTP(S) origin".to_string(),
        ));
    }
    match validate_and_canonicalize_navigation_url(trimmed, None, &[])? {
        (_, Some(origin)) => Ok(origin),
        (_, None) => Err(BotBrowserError::InvalidOrigin(
            "about:blank does not have an HTTP(S) origin".to_string(),
        )),
    }
}

fn build_chrome_launch_args(config: &ChromeLaunchConfig) -> Vec<String> {
    let mut args = vec![
        "--remote-debugging-port=0".to_string(),
        format!("--user-data-dir={}", config.user_data_dir.display()),
        "--window-size=1280,800".to_string(),
        "--lang=zh-CN".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-background-networking".to_string(),
        "--disable-sync".to_string(),
        "--mute-audio".to_string(),
    ];
    if config.headless {
        args.push("--headless=new".to_string());
    }
    #[cfg(target_os = "linux")]
    if std::env::var("BOT_BROWSER_CHROME_NO_SANDBOX").as_deref() == Ok("1") {
        args.push("--no-sandbox".to_string());
    }
    args.extend(config.extra_args.iter().cloned());
    args
}

/// Terminates a Chrome child process and (on Unix) its entire process group so GPU/renderer
/// helpers can never become orphaned zombies when a session closes or drops.
pub(crate) fn terminate_chrome_child_now(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        if let Ok(pgid) = libc::pid_t::try_from(pid) {
            if pgid > 0 {
                // SAFETY: sending SIGKILL to our dedicated child process group created via `process_group(0)`.
                unsafe {
                    let _ = libc::kill(-pgid, libc::SIGKILL);
                }
            }
        }
    }
    let _ = child.start_kill();
}

pub(crate) async fn spawn_chrome_cdp_process(
    config: &ChromeLaunchConfig,
) -> Result<(Child, String), BotBrowserError> {
    if config.startup_timeout.is_zero() {
        return Err(BotBrowserError::SidecarStartFailed(
            "ChromeLaunchConfig::startup_timeout must be greater than 0".to_string(),
        ));
    }
    if config.command_timeout.is_zero() {
        return Err(BotBrowserError::SidecarStartFailed(
            "ChromeLaunchConfig::command_timeout must be greater than 0".to_string(),
        ));
    }

    let binary = match &config.binary_path {
        Some(path) if path.is_file() => path.clone(),
        Some(path) => {
            return Err(BotBrowserError::SidecarStartFailed(format!(
                "Chrome binary does not exist at {}",
                path.display()
            )));
        }
        None => discover_chrome_binary().ok_or_else(|| {
            BotBrowserError::SidecarStartFailed(
                "could not locate system Chrome/Chromium binary".to_string(),
            )
        })?,
    };

    tokio::fs::create_dir_all(&config.user_data_dir).await?;
    let active_port_file = config.user_data_dir.join("DevToolsActivePort");
    let _ = tokio::fs::remove_file(&active_port_file).await;

    let mut cmd = Command::new(&binary);
    cmd.args(build_chrome_launch_args(config));
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|e| {
        BotBrowserError::SidecarStartFailed(format!(
            "failed to spawn Chrome '{}': {e}",
            binary.display()
        ))
    })?;

    let stderr = child.stderr.take();
    let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::with_capacity(8)));
    let (ws_tx, mut ws_rx) = tokio::sync::oneshot::channel::<String>();
    if let Some(err_stream) = stderr {
        let tail_ref = Arc::clone(&stderr_tail);
        tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt;
            const MAX_STDERR_LINE_BYTES: usize = 4096;
            let mut reader = BufReader::new(err_stream);
            let mut tx_opt = Some(ws_tx);
            let mut buf = Vec::with_capacity(256);
            loop {
                buf.clear();
                let mut eof = false;
                loop {
                    match reader.fill_buf().await {
                        Ok([]) => {
                            eof = true;
                            break;
                        }
                        Ok(available) => {
                            let (take_len, found_nl) =
                                match available.iter().position(|&b| b == b'\n') {
                                    Some(pos) => (pos, true),
                                    None => (available.len(), false),
                                };
                            let remaining = MAX_STDERR_LINE_BYTES.saturating_sub(buf.len());
                            if remaining > 0 && take_len > 0 {
                                let copy_len = take_len.min(remaining);
                                buf.extend_from_slice(&available[..copy_len]);
                            }
                            reader.consume(if found_nl { take_len + 1 } else { take_len });
                            if found_nl {
                                break;
                            }
                        }
                        Err(_) => {
                            eof = true;
                            break;
                        }
                    }
                }
                if !buf.is_empty() {
                    let line = String::from_utf8_lossy(&buf);
                    if let Some(idx) = line.find("ws://") {
                        let url = line[idx..].trim().to_string();
                        if let Some(tx) = tx_opt.take() {
                            let _ = tx.send(url);
                        }
                    }
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        let mut guard = tail_ref.lock();
                        if guard.len() >= 8 {
                            guard.pop_front();
                        }
                        guard.push_back(trimmed.chars().take(240).collect());
                    }
                }
                if eof {
                    break;
                }
            }
        });
    }

    let deadline = tokio::time::Instant::now() + config.startup_timeout;
    let mut ws_rx_closed = false;
    let ws_endpoint = loop {
        if !ws_rx_closed {
            match ws_rx.try_recv() {
                Ok(url) => break url,
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => ws_rx_closed = true,
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            }
        }
        if let Ok(contents) = tokio::fs::read_to_string(&active_port_file).await {
            let mut lines = contents.lines();
            if let (Some(port_str), Some(path_str)) = (lines.next(), lines.next()) {
                if let Ok(port) = port_str.trim().parse::<u16>() {
                    let ws_path = path_str.trim();
                    if !ws_path.is_empty() {
                        break format!("ws://127.0.0.1:{port}{ws_path}");
                    }
                }
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            let tail_joined = {
                let guard = stderr_tail.lock();
                guard.iter().cloned().collect::<Vec<_>>().join(" | ")
            };
            tracing::warn!(
                phase = "chrome_spawn",
                status = %status,
                elapsed_ms = started.elapsed().as_millis() as u64,
                stderr_tail = %tail_joined,
                "Chrome exited prematurely before exposing CDP WebSocket endpoint"
            );
            let detail = if tail_joined.is_empty() {
                format!("Chrome exited prematurely with status {status}")
            } else {
                format!("Chrome exited prematurely with status {status} (stderr: {tail_joined})")
            };
            return Err(BotBrowserError::SidecarStartFailed(detail));
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            terminate_chrome_child_now(&mut child);
            let tail_joined = {
                let guard = stderr_tail.lock();
                guard.iter().cloned().collect::<Vec<_>>().join(" | ")
            };
            tracing::warn!(
                phase = "chrome_spawn",
                timeout_ms = config.startup_timeout.as_millis() as u64,
                stderr_tail = %tail_joined,
                "Chrome startup timed out waiting for CDP WebSocket endpoint"
            );
            return Err(BotBrowserError::SidecarTimeout {
                method: "launch_chrome".to_string(),
                timeout_ms: config.startup_timeout.as_millis() as u64,
            });
        }
        let step = (deadline - now).min(Duration::from_millis(50));
        if !ws_rx_closed {
            tokio::select! {
                res = &mut ws_rx => {
                    match res {
                        Ok(url) => break url,
                        Err(_) => ws_rx_closed = true,
                    }
                }
                _ = tokio::time::sleep(step) => {}
            }
        } else {
            tokio::time::sleep(step).await;
        }
    };

    tracing::info!(
        phase = "chrome_spawn",
        elapsed_ms = started.elapsed().as_millis() as u64,
        "launched Chrome CDP fallback process"
    );
    Ok((child, ws_endpoint))
}

pub fn discover_chrome_binary() -> Option<PathBuf> {
    if let Ok(env_bin) = std::env::var("CHROME_BIN") {
        let p = PathBuf::from(env_bin.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Arc.app/Contents/MacOS/Arc",
            "/Applications/Vivaldi.app/Contents/MacOS/Vivaldi",
            "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
        ]
    } else if cfg!(target_os = "windows") {
        &[
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
        ]
    } else {
        &[
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/microsoft-edge",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/usr/bin/brave-browser",
            "/snap/bin/chromium",
        ]
    };

    for cand in candidates {
        let p = PathBuf::from(cand);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn map_named_key(raw: &str) -> (String, String, Option<String>, Option<u32>) {
    if raw == " " {
        return (" ".into(), "Space".into(), Some(" ".into()), Some(32));
    }
    let trimmed = raw.trim();
    match trimmed {
        "Enter" | "Return" => ("Enter".into(), "Enter".into(), Some("\r".into()), Some(13)),
        "Tab" => ("Tab".into(), "Tab".into(), None, Some(9)),
        "Escape" | "Esc" => ("Escape".into(), "Escape".into(), None, Some(27)),
        "Backspace" => ("Backspace".into(), "Backspace".into(), None, Some(8)),
        "Delete" => ("Delete".into(), "Delete".into(), None, Some(46)),
        "ArrowUp" => ("ArrowUp".into(), "ArrowUp".into(), None, Some(38)),
        "ArrowDown" => ("ArrowDown".into(), "ArrowDown".into(), None, Some(40)),
        "ArrowLeft" => ("ArrowLeft".into(), "ArrowLeft".into(), None, Some(37)),
        "ArrowRight" => ("ArrowRight".into(), "ArrowRight".into(), None, Some(39)),
        "Space" => (" ".into(), "Space".into(), Some(" ".into()), Some(32)),
        other => {
            let mut chars = other.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                let code = if ch.is_ascii_alphabetic() {
                    format!("Key{}", ch.to_ascii_uppercase())
                } else if ch.is_ascii_digit() {
                    format!("Digit{ch}")
                } else {
                    other.to_string()
                };
                let vk = if ch.is_ascii() {
                    Some(ch.to_ascii_uppercase() as u32)
                } else {
                    None
                };
                (other.to_string(), code, Some(other.to_string()), vk)
            } else {
                (other.to_string(), other.to_string(), None, None)
            }
        }
    }
}

#[cfg(test)]
mod native_viewport_tests {
    use super::*;
    use crate::cdp::CdpTransport;
    use crate::engine::{CefEngineBackend, CefEngineCdpTransport, CefEngineHost, CefEngineSessionFactory};
    use serde_json::{json, Value};
    use std::sync::Mutex;

    struct RecordingCdpTransport {
        calls: Mutex<Vec<(String, Value)>>,
    }

    impl RecordingCdpTransport {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl CdpTransport for RecordingCdpTransport {
        async fn send_command(
            &self,
            method: &str,
            params: Value,
        ) -> Result<Value, BotBrowserError> {
            self.calls
                .lock()
                .expect("lock calls")
                .push((method.to_string(), params));
            Ok(json!({}))
        }

        async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
            Ok("ws://127.0.0.1:9222/devtools/page/test".to_string())
        }
    }

    #[tokio::test]
    async fn cdp_browser_backend_set_viewport_sends_clamped_device_metrics() {
        let transport = Arc::new(RecordingCdpTransport::new());
        let backend =
            CdpBrowserBackend::from_transport(BrowserBackendKind::ChromeCdp, transport.clone());

        assert!(backend.set_viewport(420, 760, 2.0).await.unwrap());
        assert!(backend.set_viewport(80, 9999, 5.0).await.unwrap());

        let calls = transport.calls.lock().expect("lock calls");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "Emulation.setDeviceMetricsOverride");
        assert_eq!(calls[0].1["width"], 420);
        assert_eq!(calls[0].1["height"], 760);
        assert_eq!(calls[0].1["deviceScaleFactor"], 2.0);
        assert_eq!(calls[0].1["mobile"], false);

        assert_eq!(calls[1].0, "Emulation.setDeviceMetricsOverride");
        assert_eq!(calls[1].1["width"], 240);
        assert_eq!(calls[1].1["height"], 4096);
        assert_eq!(calls[1].1["deviceScaleFactor"], 2.0);
    }

    #[tokio::test]
    async fn cef_engine_transport_and_backend_expose_shared_host_and_resize() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let host = Arc::new(CefEngineHost::new(tmp.path()));
        let tab_id = host.open_tab("https://github.com/bhrumom/gpui-telegram", false, false);

        let transport = Arc::new(CefEngineCdpTransport::new(Arc::clone(&host), tab_id));
        let (target_host, target_tid) = transport
            .cef_surface_target()
            .expect("CefEngineCdpTransport must expose shared CefEngineHost and tab_id");
        assert!(Arc::ptr_eq(&target_host, &host));
        assert_eq!(target_tid, tab_id);

        let wrapped =
            CdpBrowserBackend::from_transport(BrowserBackendKind::CefEngine, transport);
        let (wrapped_host, wrapped_tid) = wrapped
            .cef_surface_target()
            .expect("CdpBrowserBackend wrapping CEF transport must forward cef_surface_target");
        assert!(Arc::ptr_eq(&wrapped_host, &host));
        assert_eq!(wrapped_tid, tab_id);
        assert!(wrapped.set_viewport(480, 820, 2.0).await.unwrap());

        let direct = CefEngineBackend::new(Arc::clone(&host), tab_id);
        let (direct_host, direct_tid) = direct
            .cef_surface_target()
            .expect("CefEngineBackend must expose cef_surface_target");
        assert!(Arc::ptr_eq(&direct_host, &host));
        assert_eq!(direct_tid, tab_id);
        assert!(direct.set_viewport(1280, 900, 1.5).await.unwrap());

        // Factory checks shared host installation before isolated user dir
        let factory = CefEngineSessionFactory::with_shared_host(Arc::clone(&host));
        assert_eq!(factory.is_available_for(tmp.path()), host.is_installed());
    }

    #[test]
    fn responsive_narrow_viewport_zoom_adapts_below_440_and_restores_above() {
        use crate::engine::{
            RESPONSIVE_NARROW_VIEWPORT_THRESHOLD_PT, compute_responsive_narrow_zoom,
        };

        assert_eq!(
            compute_responsive_narrow_zoom(RESPONSIVE_NARROW_VIEWPORT_THRESHOLD_PT),
            1.0
        );
        assert_eq!(compute_responsive_narrow_zoom(1280.0), 1.0);
        // 360pt split panel scales to ~0.82 so desktop pages with `min-width: 400px` fit cleanly.
        let z360 = compute_responsive_narrow_zoom(360.0);
        assert!((z360 - 0.82).abs() <= 0.01, "expected ~0.82 at 360pt, got {z360}");
        // Very narrow clamp floor prevents unreadable tiny text.
        assert_eq!(compute_responsive_narrow_zoom(200.0), 0.68);
        // Degenerate transient layout bounds (< 120pt) are ignored.
        assert_eq!(compute_responsive_narrow_zoom(1.0), 1.0);
        assert_eq!(compute_responsive_narrow_zoom(f32::NAN), 1.0);

        let tmp = tempfile::tempdir().expect("tempdir");
        let host = CefEngineHost::new(tmp.path());
        let tid = host.open_tab("https://www.google.com/", false, false);
        host.resize(tid, 360.0, 720.0, 2.0);
        let tab_narrow = host.tab(tid).expect("tab exists");
        assert_eq!(tab_narrow.zoom, 1.0, "logical user zoom must stay 1.0");
        assert!((tab_narrow.effective_zoom() - 0.82).abs() <= 0.01);

        // Explicit user zoom overrides responsive zoom.
        host.set_zoom(tid, 1.25);
        assert!((host.tab(tid).unwrap().effective_zoom() - 1.25).abs() <= 0.01);

        // Resetting zoom restores responsive fit on narrow pane and 1.0 when widened.
        host.zoom_reset(tid);
        assert!((host.tab(tid).unwrap().effective_zoom() - 0.82).abs() <= 0.01);
        host.resize(tid, 460.0, 720.0, 2.0);
        assert_eq!(host.tab(tid).unwrap().effective_zoom(), 1.0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cef_engine_socket_routes_agent_cdp_natively_and_wakes_explicit_lifecycle_tabs() {
        use crate::cdp::CdpBridge;
        use crate::engine::protocol::{
            ContextKind, CursorKind, EngineMsg, HostMsg, TabSnapshot,
        };
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let tmp = tempfile::tempdir().expect("tempdir");
        let sock_path = tmp.path().join("mock-cef.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind mock unix socket");

        let received_msgs: Arc<Mutex<Vec<HostMsg>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_for_server = Arc::clone(&received_msgs);

        let server_thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            let reader_stream = stream.try_clone().expect("clone stream");
            let mut reader = BufReader::new(reader_stream);
            let mut send_engine = |msg: EngineMsg| {
                let mut line = serde_json::to_string(&msg).expect("serialize EngineMsg");
                line.push('\n');
                let _ = stream.write_all(line.as_bytes());
                let _ = stream.flush();
            };

            let mut line = String::new();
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
                                pid: 99999,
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
                            });
                        }
                        HostMsg::Navigate { tab_id, url } => {
                            send_engine(EngineMsg::TabUpdate {
                                tab: TabSnapshot {
                                    tab_id,
                                    url,
                                    title: "微信公众平台".to_string(),
                                    loading: false,
                                    audible: false,
                                    can_go_back: true,
                                    can_go_forward: false,
                                    zoom: 1.0,
                                    cursor: CursorKind::Default,
                                    load_error: None,
                                    favicon: None,
                                    context: ContextKind::Default,
                                    preview: None,
                                    agent_driven: true,
                                    document: 2,
                                },
                            });
                        }
                        HostMsg::CdpCall {
                            tab_id,
                            request_id,
                            method,
                            params,
                            ..
                        } => {
                            // Verify policy compliance just like `apps/browser-engine/src/engine/extensions.rs`.
                            let policy_res = browser_policy::check_cdp(&method, &params, true);
                            match policy_res {
                                Err(err) => {
                                    send_engine(EngineMsg::CdpResponse {
                                        tab_id,
                                        request_id,
                                        ok: false,
                                        result: json!({ "message": err }),
                                    });
                                }
                                Ok(()) if method == "Runtime.evaluate" => {
                                    send_engine(EngineMsg::CdpResponse {
                                        tab_id,
                                        request_id,
                                        ok: true,
                                        result: json!({
                                            "result": {
                                                "type": "string",
                                                "value": "{\"rs\":\"complete\",\"pending\":0}"
                                            }
                                        }),
                                    });
                                }
                                Ok(()) if method == "Page.captureScreenshot" => {
                                    // Simulate transient CDP screenshot error to test BGRA fallback
                                    send_engine(EngineMsg::CdpResponse {
                                        tab_id,
                                        request_id,
                                        ok: false,
                                        result: json!({ "message": "compositor frame pending" }),
                                    });
                                }
                                Ok(()) => {
                                    send_engine(EngineMsg::CdpResponse {
                                        tab_id,
                                        request_id,
                                        ok: true,
                                        result: json!({ "root": { "nodeId": 1 } }),
                                    });
                                }
                            }
                        }
                        HostMsg::TypedCdpCall {
                            tab_id,
                            request_id,
                            method,
                            ..
                        } => {
                            // Real `apps/browser-engine` rejects `Runtime.evaluate` without `contextId` here!
                            send_engine(EngineMsg::CdpResponse {
                                tab_id,
                                request_id,
                                ok: false,
                                result: json!({
                                    "message": format!("TypedCdpCall {method} unexpectedly invoked without verified contextId")
                                }),
                            });
                        }
                        HostMsg::Shutdown => break,
                        _ => {}
                    }
                }
                line.clear();
            }
        });

        let host = CefEngineHost::new(tmp.path());
        host.connect_to_existing_socket(&sock_path)
            .expect("connect to mock CEF socket");
        let ready_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !host.status().is_ready() && std::time::Instant::now() < ready_deadline {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        assert!(host.status().is_ready(), "mock engine must reach Ready");

        // Open an agent-driven tab — must send OpenTab + SetAgentDriven + SetTabUnthrottled + SetVisibleTabs!
        let tab_id = host.open_tab("about:blank", false, true);
        let transport: Arc<dyn CdpTransport> =
            Arc::new(CefEngineCdpTransport::new(Arc::clone(&host), tab_id));
        let bridge = CdpBridge::new(transport);

        // 1. Page.navigate routes via native HostMsg::Navigate (never rejected by check_typed_cdp!)
        let nav = bridge
            .navigate("https://mp.weixin.qq.com/")
            .await
            .expect("Page.navigate must succeed over native HostMsg::Navigate");
        assert_eq!(nav["url"], "https://mp.weixin.qq.com/");

        // 2. Runtime.evaluate routes via HostMsg::CdpCall (never fails TypedCdpCall contextId check!)
        let eval = bridge
            .evaluate_script("document.title")
            .await
            .expect("Runtime.evaluate must succeed via HostMsg::CdpCall");
        assert!(eval.get("result").is_some());

        // 3. DOM.getDocument with pierce: true must be hard-rejected by browser_policy::check_cdp,
        //    while non-piercing DOM.getDocument passes cleanly!
        let pierce_err = bridge
            .send_guarded_command("DOM.getDocument", json!({ "depth": 1, "pierce": true }))
            .await
            .expect_err("DOM.getDocument with pierce: true must be hard-rejected");
        assert!(matches!(pierce_err, BotBrowserError::PermissionDenied(_)));

        let dom = bridge
            .send_guarded_command("DOM.getDocument", json!({ "depth": 1 }))
            .await
            .expect("non-piercing DOM.getDocument must pass browser_policy");
        assert_eq!(dom["root"]["nodeId"], 1);

        // 4. Page.captureScreenshot falls back to live BGRA surface when CDP returns transient error!
        let surface = host.tab_surface(tab_id).expect("surface exists");
        surface.push_bgra(1, 4, 4, vec![0xFF; 4 * 4 * 4]);
        let png = bridge
            .capture_screenshot_png(false)
            .await
            .expect("capture_screenshot_png must fall back to live BGRA frame");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']), "must return valid PNG");

        // 5. Verify narrow split-panel resize triggers responsive zoom on wire!
        host.resize(tab_id, 360.0, 720.0, 2.0);
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;

        host.shutdown();
        let _ = server_thread.join();

        let msgs = received_msgs.lock().unwrap();
        assert!(
            msgs.iter().any(|m| matches!(m, HostMsg::SetVisibleTabs { tab_ids } if tab_ids.contains(&tab_id))),
            "opening tab in Explicit lifecycle mode MUST send SetVisibleTabs so tab wakes and paints"
        );
        assert!(
            msgs.iter().any(|m| matches!(m, HostMsg::SetTabUnthrottled { tab_id: tid, active: true } if *tid == tab_id)),
            "opening agent-driven tab MUST send SetTabUnthrottled(true) so background frames render"
        );
        assert!(
            msgs.iter().any(|m| matches!(m, HostMsg::Navigate { tab_id: tid, url } if *tid == tab_id && url == "https://mp.weixin.qq.com/")),
            "Page.navigate MUST translate to native HostMsg::Navigate"
        );
        assert!(
            msgs.iter().any(|m| matches!(m, HostMsg::CdpCall { method, .. } if method == "Runtime.evaluate")),
            "Runtime.evaluate without contextId MUST use HostMsg::CdpCall"
        );
        assert!(
            !msgs.iter().any(|m| matches!(m, HostMsg::TypedCdpCall { .. })),
            "plain agent CDP calls must NOT hit TypedCdpCall without verified contextId"
        );
        assert!(
            msgs.iter().any(|m| matches!(m, HostMsg::SetZoom { tab_id: tid, factor } if *tid == tab_id && (*factor - 0.82).abs() <= 0.02)),
            "resizing tab to 360pt MUST emit responsive SetZoom (~0.82)"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cef_host_respawn_tab_reload_escalation_and_ui_viewport_protection() {
        use crate::engine::protocol::{ContextKind, CursorKind, EngineMsg, HostMsg, TabSnapshot};
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let tmp = tempfile::tempdir().expect("tempdir");
        let sock_path = tmp.path().join("mock-cef-respawn.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind mock unix socket");

        let received_msgs: Arc<Mutex<Vec<HostMsg>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_for_server = Arc::clone(&received_msgs);

        let server_thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            let reader_stream = stream.try_clone().expect("clone stream");
            let mut reader = BufReader::new(reader_stream);
            let mut send_engine = |msg: EngineMsg| {
                let mut line = serde_json::to_string(&msg).expect("serialize EngineMsg");
                line.push('\n');
                let _ = stream.write_all(line.as_bytes());
                let _ = stream.flush();
            };

            let mut line = String::new();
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
                                pid: 99998,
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
                            });
                        }
                        HostMsg::OpenTab { tab_id, url, .. } => {
                            let is_crash_url = url.contains("simulate-crash");
                            send_engine(EngineMsg::TabUpdate {
                                tab: TabSnapshot {
                                    tab_id,
                                    url,
                                    title: "Recovered Tab".to_string(),
                                    loading: false,
                                    audible: false,
                                    can_go_back: false,
                                    can_go_forward: false,
                                    zoom: 1.0,
                                    cursor: CursorKind::Default,
                                    load_error: is_crash_url.then(|| "page_crashed".to_string()),
                                    favicon: None,
                                    context: ContextKind::Default,
                                    preview: None,
                                    agent_driven: false,
                                    document: 1,
                                },
                            });
                        }
                        HostMsg::CloseTab { tab_id } => {
                            send_engine(EngineMsg::TabClosed { tab_id });
                        }
                        HostMsg::CdpCall {
                            tab_id,
                            request_id,
                            ..
                        } => {
                            send_engine(EngineMsg::CdpResponse {
                                tab_id,
                                request_id,
                                ok: true,
                                result: json!({ "result": { "type": "string", "value": "ok" } }),
                            });
                        }
                        HostMsg::Shutdown => break,
                        _ => {}
                    }
                }
                line.clear();
            }
        });

        let host = CefEngineHost::new(tmp.path());
        host.connect_to_existing_socket(&sock_path)
            .expect("connect to mock CEF socket");
        let ready_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !host.status().is_ready() && std::time::Instant::now() < ready_deadline {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        assert!(host.status().is_ready(), "mock engine must reach Ready");

        // 1. Report authoritative desktop pane bounds via `resize_from_ui`.
        let tab_a = host.open_tab("https://mp.weixin.qq.com/article", false, false);
        host.resize_from_ui(tab_a, 440.0, 820.0, 2.0, false);
        assert_eq!(host.ui_viewport(), Some(((440.0, 820.0), 2.0)));

        // 2. Subsequent agent/user tab opens directly at `ui_viewport` (440x820 @ 2x), eliminating
        //    the "opens as 1280x800 floating window -> snaps to adaptive" flash.
        let tab_b = host.open_tab("https://example.com/desktop", false, true);
        host.set_tab_ui_attached(tab_b, true);
        let tab_b_state = host.tab(tab_b).expect("tab_b state");
        assert_eq!(tab_b_state.viewport_pt, (440.0, 820.0));
        assert_eq!(tab_b_state.scale, 2.0);

        // 3. Raw `Emulation.setDeviceMetricsOverride` via generic `send_command` is strictly
        //    rejected by the 22-method policy allowlist, and the host-controlled `host_set_viewport`
        //    on a UI-attached desktop tab must NOT shrink/letterbox the pane back to 1280x800.
        let transport_b = Arc::new(CefEngineCdpTransport::new(Arc::clone(&host), tab_b));
        let denied = transport_b
            .send_command(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": 1280, "height": 800, "deviceScaleFactor": 1.0, "mobile": false }),
            )
            .await
            .expect_err("generic send_command must reject non-allowlisted Emulation.setDeviceMetricsOverride");
        assert!(matches!(denied, BotBrowserError::PermissionDenied(_)));
        transport_b
            .host_set_viewport(1280, 800, 1.0)
            .await
            .expect("host_set_viewport should succeed as guarded no-op on UI-attached tab");
        assert_eq!(
            host.tab(tab_b).unwrap().viewport_pt,
            (440.0, 820.0),
            "UI-attached desktop tab viewport must not be overwritten to 1280x800"
        );

        // 4. `respawn_tab(tab_a, None)` swaps `tab_a`'s TabSurfaceFrame on the same `tab_id`
        //    without touching sibling `tab_b`.
        let surface_a_before = host.tab_surface(tab_a).expect("surface_a before");
        let surface_b_before = host.tab_surface(tab_b).expect("surface_b before");
        assert!(host.respawn_tab(tab_a, None));
        let surface_a_after = host.tab_surface(tab_a).expect("surface_a after");
        let surface_b_after = host.tab_surface(tab_b).expect("surface_b after");
        assert!(
            !Arc::ptr_eq(&surface_a_before, &surface_a_after),
            "respawn_tab must allocate a fresh TabSurfaceFrame"
        );
        assert!(
            Arc::ptr_eq(&surface_b_before, &surface_b_after),
            "respawn_tab must not disturb sibling tabs"
        );

        // 5. `reload` on a crashed tab automatically escalates to `respawn_tab`.
        assert!(host.respawn_tab(tab_a, Some("https://example.com/simulate-crash")));
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        assert_eq!(
            host.tab(tab_a).and_then(|t| t.load_error),
            Some("page_crashed".to_string())
        );
        let surface_a_crashed = host.tab_surface(tab_a).expect("crashed surface");
        host.reload(tab_a, false);
        let surface_a_rescued = host.tab_surface(tab_a).expect("rescued surface");
        assert!(
            !Arc::ptr_eq(&surface_a_crashed, &surface_a_rescued),
            "reload on crashed tab must escalate to respawn_tab"
        );

        // 6a. Unpainted non-blank tab (`frame_count == 0` after load finishes) immediately
        //     escalates reload to `respawn_tab` so white-screen tabs self-heal on first click.
        assert!(host.respawn_tab(tab_a, Some("https://example.com/healthy")));
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        let surface_a_unpainted = host.tab_surface(tab_a).expect("unpainted surface");
        host.reload(tab_a, false);
        assert!(
            !Arc::ptr_eq(&surface_a_unpainted, &host.tab_surface(tab_a).unwrap()),
            "reload on an unpainted non-blank tab must escalate to respawn_tab"
        );

        // 6b. Healthy painted tab sends native Reload on 1st reload, then escalates to
        //     `respawn_tab` on 2nd reload if zero new frames arrive.
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        let surface_a_pre_reload = host.tab_surface(tab_a).expect("pre-reload surface");
        surface_a_pre_reload.push_bgra(1, 2, 2, vec![0u8; 16]);
        host.reload(tab_a, false); // 1st reload records (Instant::now(), frame_count=1)
        assert!(
            Arc::ptr_eq(&surface_a_pre_reload, &host.tab_surface(tab_a).unwrap()),
            "first normal reload on healthy tab sends native Reload without respawn"
        );
        host.reload(tab_a, false); // 2nd reload with zero new frames delivered -> escalates to respawn!
        assert!(
            !Arc::ptr_eq(&surface_a_pre_reload, &host.tab_surface(tab_a).unwrap()),
            "repeated reload with zero frames must auto-escalate to respawn_tab"
        );

        // 7. Unexpectedly closed tab is transparently resurrected by `reload` AND `CefEngineCdpTransport`.
        host.close_tab(tab_a);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!host.is_tab_alive(tab_a));
        host.reload(tab_a, false);
        assert!(
            host.is_tab_alive(tab_a),
            "reload on unexpectedly closed tab must resurrect it via respawn_tab"
        );
        assert_eq!(host.tab(tab_a).unwrap().url, "https://example.com/healthy");

        host.close_tab(tab_a);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!host.is_tab_alive(tab_a));
        let transport_a = CefEngineCdpTransport::new(Arc::clone(&host), tab_a);
        let _ = transport_a
            .send_command("Runtime.evaluate", json!({ "expression": "'ok'" }))
            .await
            .expect("CDP command on closed tab must resurrect and succeed");
        assert!(
            host.is_tab_alive(tab_a),
            "CefEngineCdpTransport must resurrect closed tab transparently"
        );

        // 8. `cef_tab_recover(..., "restart_tab")` respawns cleanly.
        let surface_before_recover = host.tab_surface(tab_a).unwrap();
        let msg = crate::engine::backend_bridge::cef_tab_recover(&host, tab_a, "restart_tab")
            .await
            .expect("restart_tab recovery must succeed");
        assert!(msg.contains("Respawned browser tab"), "got: {msg}");
        assert!(!Arc::ptr_eq(
            &surface_before_recover,
            &host.tab_surface(tab_a).unwrap()
        ));

        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        host.shutdown();
        let _ = server_thread.join();

        let msgs = received_msgs.lock().unwrap();
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostMsg::OpenTab { tab_id, width_pt, height_pt, scale, .. }
                    if *tab_id == tab_b
                        && (*width_pt - 440.0).abs() < 0.5
                        && (*height_pt - 820.0).abs() < 0.5
                        && (*scale - 2.0).abs() < 0.05
            )),
            "tab_b must open directly at ui_viewport (440x820 @ 2x)"
        );
        assert!(
            !msgs.iter().any(|m| matches!(
                m,
                HostMsg::Resize { tab_id, width_pt, .. }
                    if *tab_id == tab_b && (*width_pt - 1280.0).abs() < 1.0
            )),
            "Emulation.setDeviceMetricsOverride(1280, 800) must NOT emit a 1280px Resize on UI-attached tab_b"
        );
    }

    #[test]
    fn dom_first_snapshot_and_locator_js_include_shadow_overlay_ref_id_and_viewport() {
        let snap_js = crate::cdp::build_capture_snapshot_js(None).expect("build snapshot js");
        assert!(snap_js.contains("shadowRoot"), "snapshot JS must pierce open Shadow DOM");
        assert!(snap_js.contains("window.__fabushiSnapshot"), "snapshot JS must store non-DOM ref map");
        assert!(snap_js.contains("in_overlay"), "snapshot JS must tag active overlay items");
        assert!(snap_js.contains("in_viewport"), "snapshot JS must tag viewport visibility");
        assert!(snap_js.contains("mat-icon"), "snapshot JS must strip decorative icon ligatures");
        assert!(snap_js.contains("device_pixel_ratio"), "snapshot JS must return CSS viewport metrics");

        let loc = SemanticLocator::by_ref_id("el_7");
        assert!(!loc.is_empty());
        assert_eq!(loc.display_label(), "ref_id=el_7");
        let resolve_js = build_resolve_locator_js(&loc, true, false).expect("build resolve js");
        assert!(resolve_js.contains("\"ref_id\":\"el_7\""), "locator JSON must serialize ref_id");
        assert!(resolve_js.contains("window.__fabushiSnapshot"), "resolver must lookup ref_id map first");
        assert!(resolve_js.contains("isInActiveOverlay"), "resolver must prefer active overlay candidates");
        assert!(resolve_js.contains("isInViewport"), "resolver must avoid unnecessary scrollIntoView");
    }

    #[test]
    fn chrome_launch_args_do_not_include_automation_stealth_flags() {
        let cfg = ChromeLaunchConfig::new("/tmp/bot-browser-test-profile");
        let args = build_chrome_launch_args(&cfg);
        assert!(args.iter().any(|a| a == "--remote-debugging-port=0"));
        assert!(args.iter().any(|a| a == "--headless=new"));
        assert!(
            !args
                .iter()
                .any(|a| a.contains("AutomationControlled") || a.contains("disable-blink-features")),
            "Chrome launch args must never include anti-detection stealth flags: {args:?}"
        );
    }

    #[test]
    fn hardening_map_named_key_space_and_linear_locator_leaf_filter() {
        assert_eq!(
            map_named_key(" "),
            (" ".into(), "Space".into(), Some(" ".into()), Some(32))
        );
        assert_eq!(
            map_named_key("a"),
            ("a".into(), "KeyA".into(), Some("a".into()), Some(65))
        );
        assert_eq!(
            map_named_key("中"),
            ("中".into(), "中".into(), Some("中".into()), None)
        );

        let js = build_resolve_locator_js(
            &SemanticLocator {
                text_anchor: Some("Submit".to_string()),
                ..Default::default()
            },
            true,
            false,
        )
        .expect("build locator js");
        assert!(js.contains("function filterLeafElements(cands)"));
        assert!(!js.contains("!iPart.some("), "O(N^2) containment scan must be eliminated");
    }

    #[tokio::test]
    async fn hardening_backend_fail_fast_input_validation() {
        let transport: Arc<dyn CdpTransport> = Arc::new(RecordingCdpTransport {
            calls: Mutex::new(Vec::new()),
        });
        let bridge = Arc::new(CdpBridge::new(transport));
        let backend = CdpBrowserBackend::from_bridge(BrowserBackendKind::MockCdp, bridge);

        assert!(backend.press_key("").await.is_err());
        assert!(
            backend
                .dispatch_pointer_event(PointerInputEvent {
                    kind: PointerEventKind::Move,
                    x: f64::NAN,
                    y: 12.0,
                    button: PointerButton::None,
                    click_count: 0,
                    delta_x: 0.0,
                    delta_y: 0.0,
                    modifiers: 0,
                })
                .await
                .is_err()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cef_view_switch_pre_wake_resize_and_forced_nudge_convergence() {
        use crate::engine::{ContextKind, CursorKind, EngineMsg, HostMsg, TabSnapshot};
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let tmp = tempfile::tempdir().expect("tempdir");
        let sock_path = tmp.path().join("mock-cef-view-switch.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind mock unix socket");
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
                                pid: 99997,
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
                            });
                        }
                        HostMsg::OpenTab { tab_id, url, .. } => {
                            send_engine(EngineMsg::TabUpdate {
                                tab: TabSnapshot {
                                    tab_id,
                                    url,
                                    title: "Switch Test Tab".to_string(),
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
            .expect("connect mock CEF socket");
        let ready_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !host.status().is_ready() && std::time::Instant::now() < ready_deadline {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        assert!(host.status().is_ready(), "mock engine must reach Ready");

        // 1. Open tab_a and tab_b while in Full View (1400x900 @ 2x).
        let tab_a = host.open_tab("https://x.com/home", false, false);
        host.resize_from_ui(tab_a, 1400.0, 900.0, 2.0, false);
        let tab_b = host.open_tab("https://example.com/wide", false, false);
        assert_eq!(host.tab(tab_b).unwrap().viewport_pt, (1400.0, 900.0));

        // 2. Guard check: once `ui_viewport` is active, ALL non-UI `set_viewport` entrypoints
        //    (including unattached tabs and `CdpBrowserBackend`) must NOT clobber viewport to 1280x800.
        let unattached_tab = host.open_tab("https://example.com/agent", false, true);
        let unattached_transport =
            Arc::new(CefEngineCdpTransport::new(Arc::clone(&host), unattached_tab));
        unattached_transport
            .host_set_viewport(1280, 800, 1.0)
            .await
            .expect("guarded no-op");
        let wrapped_transport: Arc<dyn CdpTransport> = unattached_transport.clone();
        let wrapped = CdpBrowserBackend::from_transport(
            BrowserBackendKind::CefEngine,
            wrapped_transport,
        );
        assert!(wrapped.set_viewport(1280, 800, 1.0).await.unwrap());
        let direct = CefEngineBackend::new(Arc::clone(&host), unattached_tab);
        assert!(direct.set_viewport(1280, 800, 1.0).await.unwrap());
        assert_eq!(
            host.tab(unattached_tab).unwrap().viewport_pt,
            (1400.0, 900.0),
            "unattached desktop tabs must keep ui_viewport and ignore 1280x800 overrides"
        );

        // 3. Switch layout to narrow Split View (460x729 @ 2x) on tab_a, then focus tab_b:
        //    `focus_tab(tab_b)` must sync tab_b to 460x729 and send Resize BEFORE SetVisibleTabs + FocusTab!
        host.resize_from_ui(tab_a, 460.0, 729.0, 2.0, false);
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let mark_before_focus = received_msgs.lock().unwrap().len();
        host.focus_tab(tab_b);
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        assert_eq!(host.tab(tab_b).unwrap().viewport_pt, (460.0, 729.0));
        {
            let msgs = received_msgs.lock().unwrap();
            let tail = &msgs[mark_before_focus..];
            let resize_idx = tail.iter().position(|m| {
                matches!(
                    m,
                    HostMsg::Resize { tab_id, width_pt, height_pt, .. }
                        if *tab_id == tab_b
                            && (*width_pt - 460.0).abs() < 0.5
                            && (*height_pt - 729.0).abs() < 0.5
                )
            });
            let wake_idx = tail
                .iter()
                .position(|m| matches!(m, HostMsg::SetVisibleTabs { tab_ids } if tab_ids.contains(&tab_b)));
            let focus_idx = tail
                .iter()
                .position(|m| matches!(m, HostMsg::FocusTab { tab_id } if *tab_id == tab_b));
            let (Some(r_i), Some(w_i), Some(f_i)) = (resize_idx, wake_idx, focus_idx) else {
                panic!("expected Resize, SetVisibleTabs, and FocusTab for tab_b; got: {tail:?}");
            };
            assert!(
                r_i < w_i && w_i < f_i,
                "Resize must arrive BEFORE SetVisibleTabs and FocusTab so CEF never paints stale aspect: {tail:?}"
            );
        }

        // 4. Forced corrective resize on already-matching `sent_viewport_pt` (460x729) MUST emit
        //    a 1pt width nudge (459x729) immediately before exact (460x729) so Chromium allocates
        //    a fresh viz::LocalSurfaceId even on same-rect repair.
        let mark_before_force = received_msgs.lock().unwrap().len();
        host.resize_from_ui(tab_b, 460.0, 729.0, 2.0, true);
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        {
            let msgs = received_msgs.lock().unwrap();
            let tail = &msgs[mark_before_force..];
            let nudge_idx = tail.iter().position(|m| {
                matches!(
                    m,
                    HostMsg::Resize { tab_id, width_pt, height_pt, .. }
                        if *tab_id == tab_b
                            && (*width_pt - 459.0).abs() < 0.5
                            && (*height_pt - 729.0).abs() < 0.5
                )
            });
            let exact_idx = tail.iter().rposition(|m| {
                matches!(
                    m,
                    HostMsg::Resize { tab_id, width_pt, height_pt, .. }
                        if *tab_id == tab_b
                            && (*width_pt - 460.0).abs() < 0.5
                            && (*height_pt - 729.0).abs() < 0.5
                )
            });
            assert!(
                matches!((nudge_idx, exact_idx), (Some(n), Some(e)) if n < e),
                "forced same-size resize must send 1pt nudge (459x729) before exact (460x729); got: {tail:?}"
            );
        }

        // 5. Hiding UI, changing ui_viewport to Full View (1200x840), and showing UI again must
        //    send Resize(1200x840) BEFORE SetVisibleTabs wakes the active tab.
        host.set_ui_visible(false);
        host.resize_from_ui(tab_a, 1200.0, 840.0, 2.0, false);
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let mark_before_show = received_msgs.lock().unwrap().len();
        host.set_ui_visible(true);
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        {
            let msgs = received_msgs.lock().unwrap();
            let tail = &msgs[mark_before_show..];
            let resize_idx = tail.iter().position(|m| {
                matches!(
                    m,
                    HostMsg::Resize { tab_id, width_pt, height_pt, .. }
                        if *tab_id == tab_b
                            && (*width_pt - 1200.0).abs() < 0.5
                            && (*height_pt - 840.0).abs() < 0.5
                )
            });
            let wake_idx = tail
                .iter()
                .position(|m| matches!(m, HostMsg::SetVisibleTabs { tab_ids } if tab_ids.contains(&tab_b)));
            assert!(
                matches!((resize_idx, wake_idx), (Some(r), Some(w)) if r < w),
                "set_ui_visible(true) must resize active tab to ui_viewport BEFORE SetVisibleTabs; got: {tail:?}"
            );
        }

        host.shutdown();
        let _ = server_thread.join();
    }
}


