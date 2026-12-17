use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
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
use crate::readonly_eval::ReadOnlyEvalResult;
use crate::ref_registry::{
    FrameProvenance, PageRefRegistry, PageRefState, SnapshotRefInput, parse_ref_id_and_rev,
};
use crate::sandbox::{SandboxDownloadRecord, SessionSandbox};
use crate::session_import::LocalStorageMap;
use crate::snapshot_v2::SnapshotCaptureOptions;
use crate::types::{
    BotBrowserError, BrowserSnapshot, BrowserTransientEvent, ClickOptions, ElementRect,
    FileChooserEvent, FillOptions, JsDialogState, NavigationRecoveryReport, NormalizedOrigin,
    PageFetchResponse, PageProtectionSignals, PopupEvent, SelectChoice, SnapshotScope,
    WaitElementState, classify_fill_outcome,
};

pub use crate::types::{
    BrowserBackendKind, BrowserCookie, PointerButton, SameSitePolicy, SemanticLocator,
    StepTimingMetric,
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
    RawKeyDown,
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
    pub unmodified_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_virtual_key_code: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_virtual_key_code: Option<u32>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolated: Option<bool>,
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
            profile_id: None,
            isolated: None,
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

    async fn press_key_with_options(
        &self,
        key: &str,
        locator: Option<&SemanticLocator>,
        modifiers: u8,
    ) -> Result<ActionOutcome, BotBrowserError> {
        if let Some(loc) = locator {
            let _ = self.click_locator(loc).await?;
        }
        if modifiers == 0 {
            self.press_key(key).await
        } else {
            let spec = resolve_key_chord(key, modifiers)?;
            let chord = format_key_chord_with_modifiers(&spec);
            self.press_key(&chord).await
        }
    }

    async fn scroll(&self, delta_x: f64, delta_y: f64) -> Result<ActionOutcome, BotBrowserError>;
    async fn wait_for_locator(
        &self,
        locator: &SemanticLocator,
        timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError>;

    /// Binds an isolated per-session [`SessionSandbox`] onto this backend (used before
    /// `upload_sandboxed_files` / `set_file_chooser_files` on dynamically registered tabs).
    fn bind_sandbox(&self, _sandbox: Arc<SessionSandbox>) {}

    /// Returns the [`SessionSandbox`] currently bound to this backend, if any.
    fn bound_sandbox(&self) -> Option<Arc<SessionSandbox>> {
        None
    }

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

    /// Propagates host-authoritative [`browser_policy::OriginPolicyConfig`] to backends that enforce
    /// origin allowlists/blocklists directly (defense-in-depth alongside tool-layer approval gates).
    fn sync_origin_policy(&self, _policy: Option<browser_policy::OriginPolicyConfig>) {}

    /// Grants a session-scoped (`AllowOnce`) origin allowance on backends that enforce
    /// [`browser_policy::OriginPolicyConfig`] directly.
    fn grant_session_allowed_origin(&self, _origin: &str) {}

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

    /// Captures a Snapshot v2 honoring explicit [`SnapshotCaptureOptions`] (`Viewport`,
    /// `FullPage`, or `Subtree`, optional AXTree fusion, compact tree, and validated locators).
    async fn snapshot_dom_with_options(
        &self,
        _options: &SnapshotCaptureOptions,
    ) -> Result<BrowserSnapshot, BotBrowserError> {
        self.snapshot_dom().await
    }

    /// Returns the number of currently in-flight network requests tracked by the host transport.
    fn inflight_network_count(&self) -> usize {
        self.cdp_bridge().map_or(0, |b| b.inflight_network_count())
    }

    /// Returns the Unix epoch millisecond timestamp of the most recent host-observed network
    /// activity (`0` if none observed).
    fn last_network_activity_ms(&self) -> i64 {
        self.cdp_bridge()
            .map_or(0, |b| b.last_network_activity_ms())
    }

    /// Accepts or dismisses a page-authored JavaScript dialog (`alert`, `confirm`, `prompt`).
    async fn handle_js_dialog(
        &self,
        _accept: bool,
        _prompt_text: Option<&str>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Err(BotBrowserError::Unsupported(format!(
            "handle_js_dialog is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Drags from one semantic locator to another via native pointer events.
    async fn drag_locator(
        &self,
        _source: &SemanticLocator,
        _target: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Err(BotBrowserError::Unsupported(format!(
            "drag_locator is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Drags from `(from_x, from_y)` to `(to_x, to_y)` in CSS viewport coordinates.
    async fn drag_coords(
        &self,
        _from_x: f64,
        _from_y: f64,
        _to_x: f64,
        _to_y: f64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Err(BotBrowserError::Unsupported(format!(
            "drag_coords is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Scrolls the target element into view by dispatching eased `mouseWheel` motion on its
    /// nearest scrollable composed ancestor container (falling back once to programmatic scroll).
    async fn scroll_target_into_view_or_container(
        &self,
        _locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Err(BotBrowserError::Unsupported(format!(
            "scroll_target_into_view_or_container is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Pastes plain text and optional HTML into a focused non-secret editor via a host-authored
    /// synthetic `ClipboardEvent("paste")` (`DataTransfer`) — ZERO OS clipboard access.
    async fn paste_rich_text(
        &self,
        _locator: &SemanticLocator,
        _text: &str,
        _html: Option<&str>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Err(BotBrowserError::Unsupported(format!(
            "paste_rich_text is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Sends `Page.stopLoading` and probes `Page.getFrameTree` to recover from stalled navigations.
    async fn stop_loading_and_probe(&self) -> Result<NavigationRecoveryReport, BotBrowserError> {
        Err(BotBrowserError::Unsupported(format!(
            "stop_loading_and_probe is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Enables or disables `Page.setInterceptFileChooserDialog` to prevent unexpected native OS
    /// file chooser dialogs from stalling headless/autonomous sessions.
    async fn intercept_unexpected_file_chooser(
        &self,
        _enabled: bool,
    ) -> Result<(), BotBrowserError> {
        Err(BotBrowserError::Unsupported(format!(
            "intercept_unexpected_file_chooser is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Executes an in-page HTTP fetch strictly enforcing `validate_and_canonicalize_navigation_url`,
    /// DNS SSRF validation, `OriginPolicyConfig`, bounded response body, and secret redaction.
    async fn page_fetch(
        &self,
        _url: &str,
        _method: &str,
        _headers: &HashMap<String, String>,
        _body: Option<&str>,
    ) -> Result<PageFetchResponse, BotBrowserError> {
        Err(BotBrowserError::Unsupported(format!(
            "page_fetch is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Evaluates a read-only JS expression inside a dedicated isolated world wrapped in a
    /// read-only DOM Proxy (zero `new Function`, blocks storage/cookies/network, masks secrets).
    async fn evaluate_readonly_isolated(
        &self,
        expression: &str,
    ) -> Result<ReadOnlyEvalResult, BotBrowserError> {
        let wrapped = crate::readonly_eval::build_readonly_proxy_eval_js(expression)?;
        let raw = self.eval_observer_js(&wrapped).await?;
        crate::readonly_eval::parse_and_sanitize_readonly_eval(raw)
    }

    /// Clicks a locator with fine-grained [`ClickOptions`] (button, click_count, hold delay,
    /// element-relative position offset, and `force` obstruction bypass).
    async fn click_locator_with_options(
        &self,
        locator: &SemanticLocator,
        options: &ClickOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        if options.button == PointerButton::Left
            && options.click_count <= 1
            && options.delay_ms == 0
            && options.position.is_none()
            && !options.force
        {
            return self.click_locator(locator).await;
        }
        Err(BotBrowserError::Unsupported(format!(
            "click_locator_with_options is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Clicks CSS viewport coordinates `(x, y)` honoring [`ClickOptions`].
    async fn click_coords_with_options(
        &self,
        x: f64,
        y: f64,
        options: &ClickOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        if !x.is_finite() || !y.is_finite() {
            return Err(BotBrowserError::Cdp(format!(
                "click_coords_with_options requires finite coordinates, got ({x}, {y})"
            )));
        }
        if options.button == PointerButton::Middle {
            return Err(BotBrowserError::PermissionDenied(
                "DevTools method 'Input.dispatchMouseEvent' does not permit middle-click paste."
                    .to_string(),
            ));
        }
        let started = Instant::now();
        let clicks = options.click_count.clamp(1, 3);
        let delay = Duration::from_millis(options.delay_ms.min(5_000));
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
        for count in 1..=clicks {
            self.dispatch_pointer_event(PointerInputEvent {
                kind: PointerEventKind::Down,
                x,
                y,
                button: options.button,
                click_count: count,
                delta_x: 0.0,
                delta_y: 0.0,
                modifiers: 0,
            })
            .await?;
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            self.dispatch_pointer_event(PointerInputEvent {
                kind: PointerEventKind::Up,
                x,
                y,
                button: options.button,
                click_count: count,
                delta_x: 0.0,
                delta_y: 0.0,
                modifiers: 0,
            })
            .await?;
        }
        Ok(ActionOutcome {
            ok: true,
            operation: "click_coords".to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
            matched_strategy: Some("coords".to_string()),
            matched_selector: None,
            x: Some(x),
            y: Some(y),
            extracted_text: None,
        })
    }

    /// Smoothly moves the pointer to `(x, y)` over `steps.clamp(1, 64)` incremental `Move` events.
    async fn mouse_move_steps(
        &self,
        x: f64,
        y: f64,
        steps: u32,
    ) -> Result<ActionOutcome, BotBrowserError> {
        if !x.is_finite() || !y.is_finite() {
            return Err(BotBrowserError::Cdp(format!(
                "mouse_move_steps requires finite coordinates, got ({x}, {y})"
            )));
        }
        let started = Instant::now();
        let n = steps.clamp(1, 64);
        for i in 1..=n {
            let t = (i as f64) / (n as f64);
            self.dispatch_pointer_event(PointerInputEvent {
                kind: PointerEventKind::Move,
                x: x * t,
                y: y * t,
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
            operation: "mouse_move_steps".to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
            matched_strategy: Some("coords".to_string()),
            matched_selector: None,
            x: Some(x),
            y: Some(y),
            extracted_text: None,
        })
    }

    /// Dispatches a pointer `Down` event at `(x, y)` with `button` and `click_count`.
    async fn mouse_down(
        &self,
        x: f64,
        y: f64,
        button: PointerButton,
        click_count: u8,
    ) -> Result<ActionOutcome, BotBrowserError> {
        if !x.is_finite() || !y.is_finite() {
            return Err(BotBrowserError::Cdp(format!(
                "mouse_down requires finite coordinates, got ({x}, {y})"
            )));
        }
        if button == PointerButton::Middle {
            return Err(BotBrowserError::PermissionDenied(
                "DevTools method 'Input.dispatchMouseEvent' does not permit middle-click paste."
                    .to_string(),
            ));
        }
        let started = Instant::now();
        self.dispatch_pointer_event(PointerInputEvent {
            kind: PointerEventKind::Down,
            x,
            y,
            button,
            click_count: click_count.max(1),
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers: 0,
        })
        .await?;
        Ok(ActionOutcome {
            ok: true,
            operation: "mouse_down".to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
            matched_strategy: Some("coords".to_string()),
            matched_selector: None,
            x: Some(x),
            y: Some(y),
            extracted_text: None,
        })
    }

    /// Dispatches a pointer `Up` event at `(x, y)` with `button` and `click_count`.
    async fn mouse_up(
        &self,
        x: f64,
        y: f64,
        button: PointerButton,
        click_count: u8,
    ) -> Result<ActionOutcome, BotBrowserError> {
        if !x.is_finite() || !y.is_finite() {
            return Err(BotBrowserError::Cdp(format!(
                "mouse_up requires finite coordinates, got ({x}, {y})"
            )));
        }
        if button == PointerButton::Middle {
            return Err(BotBrowserError::PermissionDenied(
                "DevTools method 'Input.dispatchMouseEvent' does not permit middle-click paste."
                    .to_string(),
            ));
        }
        let started = Instant::now();
        self.dispatch_pointer_event(PointerInputEvent {
            kind: PointerEventKind::Up,
            x,
            y,
            button,
            click_count: click_count.max(1),
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers: 0,
        })
        .await?;
        Ok(ActionOutcome {
            ok: true,
            operation: "mouse_up".to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
            matched_strategy: Some("coords".to_string()),
            matched_selector: None,
            x: Some(x),
            y: Some(y),
            extracted_text: None,
        })
    }

    /// Dispatches a pointer wheel scroll at explicit viewport coordinates `(x, y)`.
    async fn mouse_wheel_at(
        &self,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        if !x.is_finite() || !y.is_finite() || !delta_x.is_finite() || !delta_y.is_finite() {
            return Err(BotBrowserError::Cdp(format!(
                "mouse_wheel_at requires finite coordinates and deltas, got ({x}, {y}, {delta_x}, {delta_y})"
            )));
        }
        let started = Instant::now();
        self.dispatch_pointer_event(PointerInputEvent {
            kind: PointerEventKind::Wheel,
            x,
            y,
            button: PointerButton::None,
            click_count: 0,
            delta_x,
            delta_y,
            modifiers: 0,
        })
        .await?;
        Ok(ActionOutcome {
            ok: true,
            operation: "mouse_wheel_at".to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
            matched_strategy: Some("coords".to_string()),
            matched_selector: None,
            x: Some(x),
            y: Some(y),
            extracted_text: None,
        })
    }

    /// Fills a locator honoring [`FillOptions`] (`is_secret`, `clear_first`, plus HTML5
    /// `date`/`time`/`datetime-local`/`month`/`week`/`color`/`range`/`number` inputs).
    async fn fill_locator_with_options(
        &self,
        locator: &SemanticLocator,
        value: &str,
        options: &FillOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        if options.clear_first {
            return self.fill_locator(locator, value, options.is_secret).await;
        }
        Err(BotBrowserError::Unsupported(format!(
            "fill_locator_with_options(clear_first=false) is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Presses and holds `key` (supports `ControlOrMeta`, modifier keys, and named/printable keys).
    async fn keyboard_down(&self, key: &str) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let spec = resolve_key_chord(key, 0)?;
        let kind = if spec.is_printable && spec.text.is_some() {
            KeyEventKind::KeyDown
        } else {
            KeyEventKind::RawKeyDown
        };
        self.dispatch_key_event(KeyInputEvent {
            kind,
            key: spec.key.clone(),
            code: Some(spec.code.clone()),
            text: spec.text.clone(),
            unmodified_text: spec.unmodified_text.clone(),
            windows_virtual_key_code: spec.windows_virtual_key_code,
            native_virtual_key_code: spec.windows_virtual_key_code,
            modifiers: spec.modifiers,
        })
        .await?;
        Ok(ActionOutcome {
            ok: true,
            operation: "keyboard_down".to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    /// Releases a previously held `key`.
    async fn keyboard_up(&self, key: &str) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let spec = resolve_key_chord(key, 0)?;
        self.dispatch_key_event(KeyInputEvent {
            kind: KeyEventKind::KeyUp,
            key: spec.key.clone(),
            code: Some(spec.code.clone()),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: spec.windows_virtual_key_code,
            native_virtual_key_code: spec.windows_virtual_key_code,
            modifiers: spec.modifiers,
        })
        .await?;
        Ok(ActionOutcome {
            ok: true,
            operation: "keyboard_up".to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    /// Types `text` character-by-character with an optional per-keystroke `delay_ms`.
    async fn keyboard_type(
        &self,
        text: &str,
        delay_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let delay = Duration::from_millis(delay_ms.min(1_000));
        let mut buf = [0u8; 4];
        for ch in text.chars() {
            let s = ch.encode_utf8(&mut buf);
            self.press_key(s).await?;
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }
        Ok(ActionOutcome {
            ok: true,
            operation: "keyboard_type".to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    /// Selects zero (clears selection), one, or multiple options on a `<select>` (including
    /// `<select multiple>`) or custom dropdown trigger.
    async fn select_options_multi(
        &self,
        locator: &SemanticLocator,
        selections: &[SelectChoice],
    ) -> Result<ActionOutcome, BotBrowserError> {
        if selections.len() == 1 {
            return match &selections[0] {
                SelectChoice::Label(l) => {
                    self.select_option_locator(locator, Some(l.as_str()), None, None)
                        .await
                }
                SelectChoice::Value(v) => {
                    self.select_option_locator(locator, None, Some(v.as_str()), None)
                        .await
                }
                SelectChoice::Index(idx) => {
                    self.select_option_locator(locator, None, None, Some(*idx))
                        .await
                }
            };
        }
        Err(BotBrowserError::Unsupported(format!(
            "select_options_multi is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Waits for `locator` to reach `state` (`Attached`, `Detached`, `Visible`, or `Hidden`).
    async fn wait_for_locator_state(
        &self,
        locator: &SemanticLocator,
        state: WaitElementState,
        timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        if state == WaitElementState::Visible {
            return self.wait_for_locator(locator, timeout_ms).await;
        }
        Err(BotBrowserError::Unsupported(format!(
            "wait_for_locator_state({state:?}) is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Polls a read-only JS predicate via [`Self::evaluate_readonly_isolated`] until truthy or
    /// `timeout_ms` expires.
    async fn wait_for_function(
        &self,
        expression: &str,
        timeout_ms: u64,
        polling_ms: u64,
    ) -> Result<ReadOnlyEvalResult, BotBrowserError> {
        let _ = (expression, timeout_ms, polling_ms);
        Err(BotBrowserError::Unsupported(format!(
            "wait_for_function is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Waits until the authoritative page URL matches `pattern` (exact, glob `*`/`**`, or
    /// `regex:...`) and returns the matching URL.
    async fn wait_for_url_match(
        &self,
        pattern: &str,
        timeout_ms: u64,
    ) -> Result<String, BotBrowserError> {
        let _ = (pattern, timeout_ms);
        Err(BotBrowserError::Unsupported(format!(
            "wait_for_url_match is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Waits for an intercepted `Page.fileChooserOpened` event.
    async fn wait_for_file_chooser(
        &self,
        timeout_ms: u64,
    ) -> Result<FileChooserEvent, BotBrowserError> {
        let _ = timeout_ms;
        Err(BotBrowserError::Unsupported(format!(
            "wait_for_file_chooser is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Supplies physically verified sandbox paths to an intercepted file chooser's `backend_node_id`.
    async fn set_file_chooser_files(
        &self,
        backend_node_id: i64,
        verified_paths: &[PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        let _ = (backend_node_id, verified_paths);
        Err(BotBrowserError::Unsupported(format!(
            "set_file_chooser_files is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Waits for a sandboxed download to complete, verifies SHA-256 & dangerous-extension checks,
    /// and returns the resulting [`SandboxDownloadRecord`].
    async fn wait_for_download(
        &self,
        timeout_ms: u64,
    ) -> Result<SandboxDownloadRecord, BotBrowserError> {
        let _ = timeout_ms;
        Err(BotBrowserError::Unsupported(format!(
            "wait_for_download is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Triggers an authenticated browser-context download for `url` (supporting `http(s):`,
    /// `blob:`, and safe `data:` URLs under host download/origin policies).
    async fn trigger_browser_download(
        &self,
        _url: &str,
        _suggested_filename: Option<&str>,
    ) -> Result<(), BotBrowserError> {
        Err(BotBrowserError::Unsupported(
            "trigger_browser_download is not supported by this backend".to_string(),
        ))
    }

    /// Waits for a newly opened child popup page target event.
    async fn wait_for_popup(&self, timeout_ms: u64) -> Result<PopupEvent, BotBrowserError> {
        let _ = timeout_ms;
        Err(BotBrowserError::Unsupported(format!(
            "wait_for_popup is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Returns the currently active blocking JavaScript dialog, if any.
    fn active_js_dialog(&self) -> Option<JsDialogState> {
        self.cdp_bridge().and_then(|b| b.active_js_dialog())
    }

    /// Drains and returns recently observed popup / child-page target events.
    fn take_recent_popups(&self) -> Vec<PopupEvent> {
        self.cdp_bridge()
            .map(|b| b.take_recent_popups())
            .unwrap_or_default()
    }

    /// Imports per-origin `localStorage` entries for the active page's authoritative origin.
    async fn import_local_storage(
        &self,
        _storage: &LocalStorageMap,
    ) -> Result<usize, BotBrowserError> {
        Err(BotBrowserError::Unsupported(format!(
            "import_local_storage is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Exports bounded `localStorage` entries for the active page's authoritative origin.
    async fn export_local_storage(&self) -> Result<LocalStorageMap, BotBrowserError> {
        Err(BotBrowserError::Unsupported(format!(
            "export_local_storage is not supported by {:?} backend",
            self.backend_kind()
        )))
    }

    /// Dispatches a sandboxed HTML5 drag-and-drop file upload onto `locator` enforcing physical
    /// containment inside `sandbox.uploads_dir()`.
    async fn drop_sandboxed_files(
        &self,
        _locator: &SemanticLocator,
        _verified_paths: &[PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        Err(BotBrowserError::Unsupported(format!(
            "drop_sandboxed_files is not supported by {:?} backend",
            self.backend_kind()
        )))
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
    last_action_started_ms: Arc<AtomicI64>,
    consumed_download_paths: Arc<Mutex<HashSet<PathBuf>>>,
    host_facts: Arc<parking_lot::RwLock<Option<Arc<HostFactsCollector>>>>,
    ref_registry: Arc<Mutex<PageRefRegistry>>,
    last_mouse_pos: Arc<Mutex<(f64, f64)>>,
    held_modifiers: Arc<Mutex<u8>>,
    file_chooser_sessions: Arc<Mutex<HashMap<i64, String>>>,
    allow_offline_dns: bool,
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
            last_action_started_ms: Arc::new(AtomicI64::new(0)),
            consumed_download_paths: Arc::new(Mutex::new(HashSet::new())),
            host_facts: Arc::new(parking_lot::RwLock::new(None)),
            ref_registry: Arc::new(Mutex::new(PageRefRegistry::new())),
            last_mouse_pos: Arc::new(Mutex::new((0.0, 0.0))),
            held_modifiers: Arc::new(Mutex::new(0)),
            file_chooser_sessions: Arc::new(Mutex::new(HashMap::new())),
            allow_offline_dns: false,
        }
    }

    pub fn from_transport(kind: BrowserBackendKind, transport: Arc<dyn CdpTransport>) -> Self {
        Self::from_bridge(kind, Arc::new(CdpBridge::new(transport)))
    }

    pub fn new_mock(transport: Arc<dyn CdpTransport>) -> Self {
        Self::from_transport(BrowserBackendKind::MockCdp, transport)
            .with_offline_dns_resolution(true)
    }

    /// Configures per-instance offline DNS failure opt-in (useful for local mock WebSocket tests
    /// targeting synthetic RFC 2606 domains without mutating global state; production defaults to
    /// `false`, strictly fail-closed).
    pub fn with_offline_dns_resolution(mut self, allow: bool) -> Self {
        self.allow_offline_dns = allow;
        self.bridge.set_allow_offline_dns(allow);
        self
    }

    fn effective_allow_offline_dns(&self) -> bool {
        self.allow_offline_dns || is_allow_offline_dns_resolution()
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
        let dl_dir = sandbox.as_ref().map(|sb| sb.downloads_dir());
        *self.sandbox.write() = sandbox;
        self.sandbox_download_configured.store(false, Ordering::Release);
        // Eagerly configure Chrome CDP download behavior on bind so clicks triggered before
        // `wait_for_download` already land inside `sandbox.downloads_dir()`.
        if let Some(dir) = dl_dir {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let transport = Arc::clone(self.bridge.transport());
                let configured = Arc::clone(&self.sandbox_download_configured);
                handle.spawn(async move {
                    if transport.configure_sandbox_download_dir(&dir).await.is_ok() {
                        configured.store(true, Ordering::Release);
                    }
                });
            }
        }
    }

    pub fn sandbox(&self) -> Option<Arc<SessionSandbox>> {
        self.sandbox.read().clone()
    }

    pub(crate) fn mark_action_started(&self) {
        self.last_action_started_ms
            .store(Utc::now().timestamp_millis(), Ordering::Release);
    }

    pub(crate) fn last_action_started_ms(&self) -> i64 {
        self.last_action_started_ms.load(Ordering::Acquire)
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

    pub(crate) fn validate_and_canonicalize_download_target_url(
        &self,
        url: &str,
        source_origin_url: Option<&str>,
    ) -> Result<(String, Option<NormalizedOrigin>), BotBrowserError> {
        let policy_opt = self.origin_policy.read().clone();
        let allows = self.session_allowed_origins.read().clone();
        validate_and_canonicalize_download_url(
            url,
            source_origin_url,
            policy_opt.as_ref(),
            &allows,
        )
    }

    pub(crate) async fn validate_download_or_fetch_url(
        &self,
        target: &str,
        cached_src: &mut Option<Option<String>>,
    ) -> Result<(String, Option<NormalizedOrigin>), BotBrowserError> {
        match self.validate_and_canonicalize_target_url(target) {
            Ok(pair) => Ok(pair),
            Err(err @ BotBrowserError::OriginApprovalRequired { .. })
                if self.origin_policy().is_some() =>
            {
                let src = match cached_src {
                    Some(existing) => existing.clone(),
                    None => {
                        let resolved = self
                            .bridge
                            .authoritative_main_frame_url()
                            .await
                            .ok()
                            .filter(|u| {
                                let t = u.trim();
                                !t.is_empty() && !t.eq_ignore_ascii_case("about:blank")
                            })
                            .or_else(|| self.sandbox().and_then(|s| s.active_origin()))
                            .or_else(|| self.host_facts().and_then(|f| f.current_origin()));
                        *cached_src = Some(resolved.clone());
                        resolved
                    }
                };
                if src.is_some() {
                    self.validate_and_canonicalize_download_target_url(target, src.as_deref())
                } else {
                    Err(err)
                }
            }
            Err(err) => Err(err),
        }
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
                            match validate_navigation_dns_ips_with_offline_opt_in(
                                &canon,
                                policy_opt.as_ref(),
                                self.effective_allow_offline_dns(),
                            )
                            .await
                            {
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

    pub fn ref_registry(&self) -> &Arc<Mutex<PageRefRegistry>> {
        &self.ref_registry
    }

    pub fn page_ref_registry_state(&self) -> Option<PageRefState> {
        self.ref_registry.lock().export_state("main")
    }

    pub fn restore_page_ref_registry_state(
        &self,
        state: PageRefState,
    ) -> Result<(), BotBrowserError> {
        self.ref_registry.lock().restore("main", state)
    }

    /// Invalidates all tracked page refs on `target_id` (e.g. after navigation or reload).
    pub fn invalidate_page_refs(&self, target_id: &str) {
        self.ref_registry.lock().invalidate_all(target_id);
    }

    fn check_locator_ref_freshness(
        &self,
        locator: &SemanticLocator,
    ) -> Result<Option<crate::ref_registry::StoredPageRef>, BotBrowserError> {
        if let Some(raw_ref) = locator
            .ref_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return self
                .ref_registry
                .lock()
                .resolve_ref("main", raw_ref)
                .map(|opt| opt.cloned());
        }
        Ok(None)
    }

    async fn sync_snapshot_into_ref_registry(&self, snapshot: &mut BrowserSnapshot) {
        let raw_rev = snapshot.snapshot_rev;
        let frame_docs = self.bridge.last_frame_documents();
        let inputs: Vec<SnapshotRefInput> = snapshot
            .interactive_elements
            .iter()
            .filter_map(|node| {
                let bid = node.backend_node_id.filter(|&id| id > 0)?;
                let provenance = if node.frame_id.is_some() {
                    FrameProvenance::Frame
                } else {
                    FrameProvenance::Page
                };
                let doc_id = node
                    .frame_id
                    .as_deref()
                    .and_then(|fid| frame_docs.get(fid).cloned())
                    .or_else(|| Some(snapshot.url.clone()));
                Some(SnapshotRefInput {
                    raw_ref_id: Some(node.ref_id.clone()),
                    backend_node_id: bid,
                    frame_id: node.frame_id.clone(),
                    session_id: node.session_id.clone(),
                    frame_provenance: provenance,
                    document_id: doc_id,
                    role: node.role.clone(),
                    name: node
                        .aria_label
                        .clone()
                        .or_else(|| (!node.text.is_empty()).then(|| node.text.clone())),
                    stable_locator: node.stable_locator.clone(),
                })
            })
            .collect();
        let is_subtree = matches!(snapshot.scope, SnapshotScope::Subtree { .. });
        let (next_rev, mut mapping) = {
            let mut reg = self.ref_registry.lock();
            if !frame_docs.is_empty() {
                reg.invalidate_changed_documents("main", &frame_docs);
            }
            if inputs.is_empty() && reg.current_rev("main") == 0 {
                return;
            }
            let (reg_rev, mut map) = if is_subtree {
                if inputs.is_empty() {
                    (reg.current_rev("main"), HashMap::new())
                } else {
                    reg.merge("main", &inputs)
                }
            } else {
                // Non-subtree snapshot with empty AX inputs still replaces/invalidates stale AX
                // refs so old ref IDs never survive into a non-AX snapshot.
                reg.replace("main", &inputs)
            };
            // Keep PageRefRegistry's snapshot_rev strictly synchronized with `next_rev` so a
            // fresh `el_N@rev=next_rev` never false-fails with `StaleRef` when `raw_rev > reg_rev`.
            let synced_rev = reg.sync_snapshot_rev("main", raw_rev.max(reg_rev));
            // Ensure DOM-only nodes (without a matched AX `backend_node_id`) never collide with
            // active monotonic public IDs OR previously invalidated AX ref IDs in `PageRefRegistry`.
            let mut assigned: std::collections::HashSet<String> = map.values().cloned().collect();
            for node in &snapshot.interactive_elements {
                if map.contains_key(&node.ref_id) {
                    continue;
                }
                if assigned.contains(&node.ref_id) || reg.is_invalidated("main", &node.ref_id) {
                    let fresh = reg.allocate_ephemeral_ref("main");
                    assigned.insert(fresh.clone());
                    map.insert(node.ref_id.clone(), fresh);
                } else {
                    assigned.insert(node.ref_id.clone());
                }
            }
            (synced_rev, map)
        };
        snapshot.snapshot_rev = next_rev;
        let any_ref_changed = mapping.iter().any(|(raw_id, pub_id)| raw_id != pub_id);
        if !mapping.is_empty() {
            for node in &mut snapshot.interactive_elements {
                if let Some(mapped) = mapping.get(&node.ref_id) {
                    node.ref_id = mapped.clone();
                }
            }
            if let Some(ref tree) = snapshot.compact_tree {
                snapshot.compact_tree =
                    Some(crate::snapshot_v2::rewrite_snapshot_ref_ids(tree, &mapping));
            }
        }
        // Synchronize remapped public monotonic IDs and `snapshot_rev` back into
        // `window.__fabushiSnapshot` so subsequent DOM ref lookups (`el_N` / `el_N@rev=R`) hit the
        // exact same DOM elements and never false-fail with `LocatorNotFound` or `StaleRef`.
        if any_ref_changed || next_rev != raw_rev {
            mapping.retain(|raw_id, pub_id| raw_id != pub_id);
            if let Ok(map_json) = serde_json::to_string(&mapping) {
                let sync_js = format!(
                    r#"(() => {{
  const snap = window.__fabushiSnapshot;
  if (!snap || !snap.refs) return false;
  const mapping = {map_json};
  const nextRefs = new Map();
  for (const [oldId, entry] of snap.refs.entries()) {{
    const mapped = Object.prototype.hasOwnProperty.call(mapping, oldId) ? mapping[oldId] : oldId;
    nextRefs.set(mapped, entry);
  }}
  snap.refs = nextRefs;
  snap.rev = {next_rev};
  return true;
}})()"#
                );
                let _ = self.bridge.evaluate_script(&sync_js).await;
            }
        }
    }

    async fn resolve_locator_internal(
        &self,
        locator: &SemanticLocator,
        scroll_into_view: bool,
        focus: bool,
    ) -> Result<ResolvedLocatorPayload, BotBrowserError> {
        self.resolve_locator_internal_with_options(locator, scroll_into_view, focus, focus, false)
            .await
    }

    async fn resolve_locator_internal_with_options(
        &self,
        locator: &SemanticLocator,
        scroll_into_view: bool,
        focus: bool,
        prefer_editable: bool,
        require_visible: bool,
    ) -> Result<ResolvedLocatorPayload, BotBrowserError> {
        if locator.is_empty() {
            return Err(BotBrowserError::LocatorNotFound(
                "empty semantic locator".to_string(),
            ));
        }
        let stored_ref = self.check_locator_ref_freshness(locator)?;
        let script = build_resolve_locator_js_with_options(
            locator,
            scroll_into_view,
            focus,
            prefer_editable,
            require_visible,
        )?;
        let res = self.bridge.evaluate_script(&script).await?;
        let resolved: ResolvedLocatorPayload = parse_eval_json(&res, "resolve_locator")?;
        if resolved.stale_ref {
            let (norm_ref, parsed_rev) = locator
                .ref_id
                .as_deref()
                .map(parse_ref_id_and_rev)
                .unwrap_or_else(|| (locator.display_label(), None));
            return Err(BotBrowserError::StaleRef {
                ref_id: norm_ref,
                expected_rev: resolved.expected_rev.or(parsed_rev).unwrap_or(0),
                current_rev: resolved.current_rev.unwrap_or(0),
            });
        }
        if resolved.ambiguous {
            return Err(BotBrowserError::AmbiguousLocator {
                locator: locator.display_label(),
                match_count: resolved.match_count.max(2),
                samples: resolved.samples,
            });
        }
        if resolved.found {
            if require_visible && resolved.visible == Some(false) {
                return Err(BotBrowserError::LocatorNotFound(locator.display_label()));
            }
            return Ok(resolved);
        }
        if let Some(ref stored) = stored_ref {
            if stored.backend_node_id > 0 {
                if let Ok(cdp_resolved) = self
                    .resolve_backend_node_via_cdp(stored, scroll_into_view, focus, require_visible)
                    .await
                {
                    return Ok(cdp_resolved);
                }
            }
        }
        Err(BotBrowserError::LocatorNotFound(locator.display_label()))
    }

    async fn resolve_oopif_frame_viewport_offset(&self, frame_id: &str) -> (f64, f64) {
        let Ok(owner) = self
            .bridge
            .send_guarded_command("DOM.getFrameOwner", json!({ "frameId": frame_id }))
            .await
        else {
            return (0.0, 0.0);
        };
        let Some(owner_bid) = owner
            .get("backendNodeId")
            .and_then(Value::as_i64)
            .filter(|&id| id > 0)
        else {
            return (0.0, 0.0);
        };
        let quad = match self
            .bridge
            .send_guarded_command("DOM.getContentQuads", json!({ "backendNodeId": owner_bid }))
            .await
        {
            Ok(v) => v
                .get("quads")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_array)
                .cloned(),
            Err(_) => self
                .bridge
                .send_guarded_command("DOM.getBoxModel", json!({ "backendNodeId": owner_bid }))
                .await
                .ok()
                .and_then(|v| {
                    v.get("model")
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_array)
                        .cloned()
                }),
        };
        let Some(q) = quad.filter(|q| q.len() >= 8) else {
            return (0.0, 0.0);
        };
        let min_x = [0, 2, 4, 6]
            .into_iter()
            .filter_map(|i| q[i].as_f64())
            .fold(f64::INFINITY, f64::min);
        let min_y = [1, 3, 5, 7]
            .into_iter()
            .filter_map(|i| q[i].as_f64())
            .fold(f64::INFINITY, f64::min);
        if min_x.is_finite() && min_y.is_finite() {
            (min_x, min_y)
        } else {
            (0.0, 0.0)
        }
    }

    /// Resolves a `PageRefRegistry`-tracked `backendNodeId` directly via policy-allowlisted CDP
    /// `DOM.*` commands (`DOM.scrollIntoViewIfNeeded`, `DOM.getContentQuads`/`DOM.getBoxModel`,
    /// `DOM.describeNode`, `DOM.focus`), routing to the owning OOPIF `session_id` when present
    /// and translating OOPIF coordinates into top-level CSS viewport coordinates.
    async fn resolve_backend_node_via_cdp(
        &self,
        stored: &crate::ref_registry::StoredPageRef,
        scroll_into_view: bool,
        focus: bool,
        require_visible: bool,
    ) -> Result<ResolvedLocatorPayload, BotBrowserError> {
        let bid = stored.backend_node_id;
        let sid = stored.session_id.as_deref();
        if scroll_into_view {
            let _ = self
                .bridge
                .send_guarded_command_in_session(
                    "DOM.scrollIntoViewIfNeeded",
                    json!({ "backendNodeId": bid }),
                    sid,
                )
                .await;
        }

        let desc_val = self
            .bridge
            .send_guarded_command_in_session(
                "DOM.describeNode",
                json!({ "backendNodeId": bid }),
                sid,
            )
            .await?;
        let node_obj = desc_val.get("node").unwrap_or(&desc_val);
        let tag = node_obj
            .get("localName")
            .or_else(|| node_obj.get("nodeName"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let mut input_type: Option<String> = None;
        let mut is_sensitive = false;
        let mut disabled = false;
        let mut readonly = false;
        let contains_sensitive_marker = |vl: &str| -> bool {
            vl.contains("password")
                || vl.contains("passwd")
                || vl.contains("passcode")
                || vl.contains("totp")
                || vl.contains("one-time-code")
                || vl.contains("one-time")
                || vl.contains("secret")
                || vl.contains("secret_key")
                || vl.contains("private_key")
                || vl.contains("api_key")
                || vl.contains("apikey")
                || vl.contains("auth_token")
                || vl.contains("access_token")
                || vl.contains("credential")
                || vl.contains("mnemonic")
                || vl.contains("ct0")
                || vl
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|t| matches!(t, "otp" | "token" | "pin" | "pwd"))
        };
        if let Some(attrs) = node_obj.get("attributes").and_then(Value::as_array) {
            let mut i = 0usize;
            while i + 1 < attrs.len() {
                let k = attrs[i].as_str().unwrap_or("").to_ascii_lowercase();
                let v = attrs[i + 1].as_str().unwrap_or("");
                let vl = v.to_ascii_lowercase();
                if k == "type" {
                    if vl == "password" {
                        is_sensitive = true;
                    }
                    input_type = Some(vl.clone());
                } else if k == "disabled" || (k == "aria-disabled" && vl == "true") {
                    disabled = true;
                } else if k == "readonly" || (k == "aria-readonly" && vl == "true") {
                    readonly = true;
                }
                if matches!(
                    k.as_str(),
                    "autocomplete" | "name" | "id" | "aria-label" | "placeholder" | "data-testid"
                ) && contains_sensitive_marker(&vl)
                {
                    is_sensitive = true;
                }
                i += 2;
            }
        }
        if let Some(ref name) = stored.name {
            if contains_sensitive_marker(&name.to_ascii_lowercase()) {
                is_sensitive = true;
            }
        }

        let quad_opt = match self
            .bridge
            .send_guarded_command_in_session(
                "DOM.getContentQuads",
                json!({ "backendNodeId": bid }),
                sid,
            )
            .await
        {
            Ok(v) => v
                .get("quads")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_array)
                .cloned(),
            Err(_) => self
                .bridge
                .send_guarded_command_in_session(
                    "DOM.getBoxModel",
                    json!({ "backendNodeId": bid }),
                    sid,
                )
                .await
                .ok()
                .and_then(|v| {
                    v.get("model")
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_array)
                        .cloned()
                }),
        };

        let (frame_ox, frame_oy) = if sid.is_some() {
            if let Some(fid) = stored.frame_id.as_deref() {
                self.resolve_oopif_frame_viewport_offset(fid).await
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };

        let rect = quad_opt.and_then(|q| {
            if q.len() < 8 {
                return None;
            }
            let xs = [
                q[0].as_f64()?,
                q[2].as_f64()?,
                q[4].as_f64()?,
                q[6].as_f64()?,
            ];
            let ys = [
                q[1].as_f64()?,
                q[3].as_f64()?,
                q[5].as_f64()?,
                q[7].as_f64()?,
            ];
            let min_x = xs.into_iter().fold(f64::INFINITY, f64::min) + frame_ox;
            let max_x = xs.into_iter().fold(f64::NEG_INFINITY, f64::max) + frame_ox;
            let min_y = ys.into_iter().fold(f64::INFINITY, f64::min) + frame_oy;
            let max_y = ys.into_iter().fold(f64::NEG_INFINITY, f64::max) + frame_oy;
            let width = (max_x - min_x).max(0.0);
            let height = (max_y - min_y).max(0.0);
            Some(ElementRect {
                x: min_x,
                y: min_y,
                width,
                height,
                device_pixel_ratio: 1.0,
            })
        });

        let visible = rect.as_ref().is_some_and(|r| r.width > 0.0 && r.height > 0.0);
        if require_visible && !visible {
            return Err(BotBrowserError::LocatorNotFound(stored.ref_id.clone()));
        }

        if focus {
            let _ = self
                .bridge
                .send_guarded_command_in_session(
                    "DOM.focus",
                    json!({ "backendNodeId": bid }),
                    sid,
                )
                .await;
        }

        let center_x = rect
            .as_ref()
            .filter(|r| r.width > 0.0)
            .map(|r| r.x + r.width / 2.0);
        let center_y = rect
            .as_ref()
            .filter(|r| r.height > 0.0)
            .map(|r| r.y + r.height / 2.0);

        Ok(ResolvedLocatorPayload {
            found: true,
            stale_ref: false,
            expected_rev: None,
            current_rev: None,
            ambiguous: false,
            match_count: 1,
            samples: Vec::new(),
            visible: Some(visible),
            disabled,
            readonly,
            strategy: Some("ax_backend_node".to_string()),
            tag,
            input_type,
            is_sensitive,
            selector: Some(format!("ax:backend:{bid}")),
            rect,
            center_x,
            center_y,
            hit_verified: visible.then_some(true),
            obstructed_by: None,
            current_value: None,
            text: if is_sensitive {
                Some("[REDACTED]".to_string())
            } else {
                stored.name.clone()
            },
        })
    }

    /// Checks deep Shadow DOM / same-origin iframe `activeElement` before `press_key` and recovers
    /// focus onto `window.__fabushiLastResolved` if focus drifted back to `<body>`/`null`.
    async fn ensure_focus_before_key_press(&self) -> Option<bool> {
        let script = r#"(() => {
  let el = document.activeElement;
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
        if (inner && inner !== el) { el = inner; continue; }
      } catch (_) {}
    }
    break;
  }
  const tag = el ? String(el.tagName || "").toLowerCase() : "";
  if ((!el || tag === "body" || tag === "html") && window.__fabushiLastResolved && window.__fabushiLastResolved.isConnected) {
    const last = window.__fabushiLastResolved;
    const ltag = String(last.tagName || "").toLowerCase();
    const lrole = String((last.getAttribute && last.getAttribute("role")) || "").toLowerCase();
    const isEditableOrActionable =
      ltag === "input" || ltag === "textarea" || ltag === "select" || ltag === "button" || ltag === "a" ||
      Boolean(last.isContentEditable) ||
      lrole === "textbox" || lrole === "searchbox" || lrole === "combobox" || lrole === "button";
    if (isEditableOrActionable && typeof last.focus === "function") {
      try { last.focus(); return true; } catch (_) {}
    }
  }
  return false;
})()"#;
        let res = self.bridge.evaluate_script(script).await.ok()?;
        extract_eval_value(&res).and_then(Value::as_bool)
    }

    /// Reads the viewport center `(vw / 2, vh / 2)` and current scroll offsets for BOTH `window`
    /// and the composed-tree scrollable ancestor under viewport center (piercing open Shadow DOM),
    /// so `scroll()` never double-scrolls inner SPA containers after a successful `mouseWheel`.
    async fn read_viewport_center_and_scroll_state(
        &self,
    ) -> (f64, f64, Option<(f64, f64, f64, f64)>) {
        let script = r#"(() => {
  const vw = Number(window.innerWidth || document.documentElement.clientWidth || 0);
  const vh = Number(window.innerHeight || document.documentElement.clientHeight || 0);
  const sx = Number(window.scrollX || window.pageXOffset || 0);
  const sy = Number(window.scrollY || window.pageYOffset || 0);
  function deepElementFromPoint(x, y) {
    let el = (typeof document.elementFromPoint === "function") ? document.elementFromPoint(x, y) : null;
    let depth = 0;
    while (el && el.shadowRoot && typeof el.shadowRoot.elementFromPoint === "function" && depth < 12) {
      const inner = el.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === el) break;
      el = inner;
      depth++;
    }
    return el;
  }
  function composedParent(el) {
    if (!el) return null;
    if (el.assignedSlot) return el.assignedSlot;
    if (el.parentElement) return el.parentElement;
    const r = typeof el.getRootNode === "function" ? el.getRootNode() : null;
    return r && r.nodeType === 11 ? r.host : null;
  }
  let sc = null;
  let el = deepElementFromPoint(vw / 2, vh / 2);
  let guard = 0;
  while (el && el !== document.body && el !== document.documentElement && guard < 32) {
    guard++;
    try {
      const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
      const st = win.getComputedStyle(el);
      const canY = /^(auto|scroll|overlay)$/.test(st.overflowY) && el.scrollHeight > el.clientHeight + 1;
      const canX = /^(auto|scroll|overlay)$/.test(st.overflowX) && el.scrollWidth > el.clientWidth + 1;
      if (canY || canX) {
        sc = el;
        break;
      }
    } catch (_) {}
    el = composedParent(el);
  }
  return {
    vw,
    vh,
    sx,
    sy,
    csx: sc ? Number(sc.scrollLeft || 0) : 0,
    csy: sc ? Number(sc.scrollTop || 0) : 0
  };
})()"#;
        if let Ok(res) = self.bridge.evaluate_script(script).await {
            if let Some(obj) = extract_eval_value(&res).and_then(Value::as_object) {
                let vw = obj.get("vw").and_then(Value::as_f64).unwrap_or(0.0);
                let vh = obj.get("vh").and_then(Value::as_f64).unwrap_or(0.0);
                let sx = obj.get("sx").and_then(Value::as_f64).unwrap_or(0.0);
                let sy = obj.get("sy").and_then(Value::as_f64).unwrap_or(0.0);
                let csx = obj.get("csx").and_then(Value::as_f64).unwrap_or(0.0);
                let csy = obj.get("csy").and_then(Value::as_f64).unwrap_or(0.0);
                let cx = if vw.is_finite() && vw > 2.0 { vw / 2.0 } else { 320.0 };
                let cy = if vh.is_finite() && vh > 2.0 { vh / 2.0 } else { 240.0 };
                return (cx, cy, Some((sx, sy, csx, csy)));
            }
        }
        (320.0, 240.0, None)
    }

    async fn clear_focused_input_internal(&self) -> Result<(), BotBrowserError> {
        let _ = self
            .bridge
            .evaluate_script(crate::cdp::CLEAR_FOCUSED_INPUT_JS)
            .await?;
        Ok(())
    }

    /// Reads back the current value of `window.__fabushiLastResolved` for 5-state fill
    /// verification ONLY when the element is provably non-sensitive (returns `None` on password,
    /// OTP, token, or disconnected nodes and on mock transports).
    async fn read_non_secret_last_resolved_value(&self) -> Option<String> {
        let script = r####"(() => {
  const el = window.__fabushiLastResolved;
  if (!el || !el.isConnected) return null;
  const t = String((typeof el.getAttribute === "function" ? el.getAttribute("type") : "") || el.type || "").toLowerCase();
  const hay = [
    el.getAttribute && el.getAttribute("autocomplete"),
    el.getAttribute && el.getAttribute("name"),
    el.getAttribute && el.getAttribute("id"),
    el.getAttribute && el.getAttribute("aria-label")
  ].filter(Boolean).join(" ").toLowerCase();
  if (t === "password" || /password|passwd|passcode|totp|one-time-code|secret|api_?key|token|otp|pin/.test(hay)) {
    return null;
  }
  const tag = String(el.tagName || "").toLowerCase();
  if (tag === "input" || tag === "textarea" || tag === "select") {
    return typeof el.value === "string" ? el.value : "";
  }
  return String(el.innerText != null ? el.innerText : (el.textContent || ""));
})()"####;
        let res = self.bridge.evaluate_script(script).await.ok()?;
        extract_eval_value(&res)
            .and_then(Value::as_str)
            .map(ToString::to_string)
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

fn is_transient_input_target_changed_error(err: &BotBrowserError) -> bool {
    matches!(err, BotBrowserError::Cdp(msg) if msg.contains("Input target changed"))
}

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

    fn sync_origin_policy(&self, policy: Option<browser_policy::OriginPolicyConfig>) {
        self.set_origin_policy(policy);
    }

    fn grant_session_allowed_origin(&self, origin: &str) {
        self.allow_session_origin(origin);
    }

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        let started = Instant::now();
        self.mark_action_started();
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
            if let Err(e) = validate_navigation_dns_ips_with_offline_opt_in(
                &canonical_url,
                policy_opt.as_ref(),
                self.effective_allow_offline_dns(),
            )
            .await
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
                            validate_navigation_dns_ips_with_offline_opt_in(
                                &final_canon,
                                policy_opt.as_ref(),
                                self.effective_allow_offline_dns(),
                            )
                            .await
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

        self.ref_registry.lock().invalidate_all("main");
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
                self.ref_registry.lock().invalidate_all("main");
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
                self.ref_registry.lock().invalidate_all("main");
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
                self.ref_registry.lock().invalidate_all("main");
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
        let opts = SnapshotCaptureOptions {
            scope: SnapshotScope::Viewport,
            root_selector: None,
            include_stable_locators: true,
            include_compact_tree: true,
            include_ax_tree: self.bridge.transport().is_real_browser_transport(),
        };
        self.snapshot_dom_with_options(&opts).await
    }

    async fn snapshot_dom_with_options(
        &self,
        options: &SnapshotCaptureOptions,
    ) -> Result<BrowserSnapshot, BotBrowserError> {
        let started = Instant::now();
        let mut res = self.bridge.capture_redacted_snapshot_with_options(options).await;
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
            self.sync_snapshot_into_ref_registry(snapshot).await;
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
        self.click_locator_with_options(locator, &ClickOptions::default())
            .await
    }

    async fn click_locator_with_options(
        &self,
        locator: &SemanticLocator,
        options: &ClickOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        self.mark_action_started();
        if self.sandbox().is_some() && !self.sandbox_download_configured.load(Ordering::Acquire) {
            let _ = self.configure_sandbox_download_dir().await;
        }
        let label = locator.display_label();
        if options.button == PointerButton::Middle {
            let err = BotBrowserError::PermissionDenied(
                "DevTools method 'Input.dispatchMouseEvent' does not permit middle-click paste."
                    .to_string(),
            );
            self.record_op("click_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }
        if let Some(pos) = options.position {
            if !pos.x.is_finite() || !pos.y.is_finite() {
                let err = BotBrowserError::Cdp(format!(
                    "click_locator({label}) requires finite position offset, got ({}, {})",
                    pos.x, pos.y
                ));
                self.record_op("click_locator", &label, started, false, Some(err.to_string()));
                return Err(err);
            }
        }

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
        let use_coords = has_box && (options.force || resolved.hit_verified != Some(false));
        let is_default_left_single = options.button == PointerButton::Left
            && options.click_count <= 1
            && options.delay_ms == 0;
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

        let click_res = if use_coords {
            let (cx, cy) = match (options.position, rect) {
                (Some(pos), Some(r)) => (r.x + pos.x, r.y + pos.y),
                _ => (
                    resolved
                        .center_x
                        .unwrap_or_else(|| rect.map_or(0.0, |r| r.x + r.width / 2.0)),
                    resolved
                        .center_y
                        .unwrap_or_else(|| rect.map_or(0.0, |r| r.y + r.height / 2.0)),
                ),
            };
            clicked_x = Some(cx);
            clicked_y = Some(cy);
            *self.last_mouse_pos.lock() = (cx, cy);

            if is_default_left_single {
                // Install a TTL-expiring `isTrusted` click probe before native dispatch on real
                // transports so an occluded-window timeout never causes a blind double-click.
                let probe_id = if self.bridge.transport().is_real_browser_transport() {
                    let pid = format!("clk_{}", Utc::now().timestamp_nanos_opt().unwrap_or(0));
                    let install_js = build_install_trusted_click_probe_js(&pid, cx, cy, 5_000);
                    let _ = self.bridge.evaluate_script(&install_js).await;
                    Some(pid)
                } else {
                    None
                };

                match self.bridge.click_coords(cx, cy).await {
                    Ok(_) => Ok(()),
                    Err(timeout_err @ BotBrowserError::SidecarTimeout { .. }) => {
                        if let Some(pid) = probe_id {
                            let read_js = build_read_trusted_click_probe_js(&pid);
                            let seen = self
                                .bridge
                                .evaluate_script(&read_js)
                                .await
                                .ok()
                                .and_then(|v| {
                                    parse_eval_json::<TrustedClickProbeResult>(&v, "click_probe")
                                        .ok()
                                })
                                .is_some_and(|p| p.seen);
                            if seen {
                                Ok(())
                            } else {
                                let eval_res = self.bridge.evaluate_script(dom_click_js).await;
                                let dom_ok = eval_res
                                    .as_ref()
                                    .ok()
                                    .and_then(extract_eval_value)
                                    .and_then(|v| v.as_str())
                                    == Some("CLICKED");
                                if dom_ok { Ok(()) } else { Err(timeout_err) }
                            }
                        } else {
                            Err(timeout_err)
                        }
                    }
                    Err(err) if is_transient_input_target_changed_error(&err) => {
                        // Bounded 1x safe retry when InputGuard rejects a transient SPA hover/layout
                        // shift; re-resolves coordinates and still dispatches through InputGuard.
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        let (retry_cx, retry_cy) =
                            match self.resolve_locator_internal(locator, false, false).await {
                                Ok(r2) => {
                                    let r2_rect = r2.rect.as_ref();
                                    match (options.position, r2_rect) {
                                        (Some(pos), Some(r)) => (r.x + pos.x, r.y + pos.y),
                                        _ => (
                                            r2.center_x.unwrap_or_else(|| {
                                                r2_rect.map_or(cx, |r| r.x + r.width / 2.0)
                                            }),
                                            r2.center_y.unwrap_or_else(|| {
                                                r2_rect.map_or(cy, |r| r.y + r.height / 2.0)
                                            }),
                                        ),
                                    }
                                }
                                Err(_) => (cx, cy),
                            };
                        clicked_x = Some(retry_cx);
                        clicked_y = Some(retry_cy);
                        *self.last_mouse_pos.lock() = (retry_cx, retry_cy);
                        self.bridge
                            .click_coords(retry_cx, retry_cy)
                            .await
                            .map(|_| ())
                    }
                    Err(other) => Err(other),
                }
            } else {
                match self
                    .bridge
                    .click_coords_with_options(cx, cy, options)
                    .await
                {
                    Ok(_) => Ok(()),
                    Err(err) if is_transient_input_target_changed_error(&err) => {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        let (retry_cx, retry_cy) =
                            match self.resolve_locator_internal(locator, false, false).await {
                                Ok(r2) => {
                                    let r2_rect = r2.rect.as_ref();
                                    match (options.position, r2_rect) {
                                        (Some(pos), Some(r)) => (r.x + pos.x, r.y + pos.y),
                                        _ => (
                                            r2.center_x.unwrap_or_else(|| {
                                                r2_rect.map_or(cx, |r| r.x + r.width / 2.0)
                                            }),
                                            r2.center_y.unwrap_or_else(|| {
                                                r2_rect.map_or(cy, |r| r.y + r.height / 2.0)
                                            }),
                                        ),
                                    }
                                }
                                Err(_) => (cx, cy),
                            };
                        clicked_x = Some(retry_cx);
                        clicked_y = Some(retry_cy);
                        *self.last_mouse_pos.lock() = (retry_cx, retry_cy);
                        self.bridge
                            .click_coords_with_options(retry_cx, retry_cy, options)
                            .await
                            .map(|_| ())
                    }
                    Err(other) => Err(other),
                }
            }
        } else if !options.force
            && resolved
                .obstructed_by
                .as_deref()
                .is_some_and(|s| s.starts_with("dialog"))
        {
            let obs = resolved.obstructed_by.as_deref().unwrap_or("dialog");
            Err(BotBrowserError::Cdp(format!(
                "click_locator({label}) obstructed by {obs}"
            )))
        } else {
            // Element has zero-size box or center point was obscured/in nested shadow DOM:
            // dispatch synthetic pointer+mouse+click directly on the resolved element reference.
            let eval_res = if options.button == PointerButton::Right {
                self.bridge
                    .evaluate_script(
                        r####"(() => {
  const el = window.__fabushiLastResolved;
  if (!el || !el.isConnected) return "MISSING";
  const opts = { bubbles: true, cancelable: true, composed: true, button: 2, buttons: 2 };
  el.dispatchEvent(new MouseEvent("mousedown", opts));
  el.dispatchEvent(new MouseEvent("mouseup", Object.assign({}, opts, { buttons: 0 })));
  el.dispatchEvent(new MouseEvent("contextmenu", opts));
  return "CLICKED";
})()"####,
                    )
                    .await
            } else if options.click_count >= 2 {
                self.bridge
                    .evaluate_script(
                        r####"(() => {
  const el = window.__fabushiLastResolved;
  if (!el || !el.isConnected) return "MISSING";
  const opts = { bubbles: true, cancelable: true, composed: true, button: 0, detail: 2 };
  el.dispatchEvent(new MouseEvent("click", Object.assign({}, opts, { detail: 1 })));
  el.dispatchEvent(new MouseEvent("click", opts));
  el.dispatchEvent(new MouseEvent("dblclick", opts));
  return "CLICKED";
})()"####,
                    )
                    .await
            } else {
                self.bridge.evaluate_script(dom_click_js).await
            };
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
            } else if let Some(obs) = resolved.obstructed_by.as_deref() {
                Err(BotBrowserError::Cdp(format!(
                    "click_locator({label}) obstructed by {obs}"
                )))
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

        let detail = resolved
            .obstructed_by
            .as_deref()
            .map(|obs| format!("obstructed_by={obs}"));
        let duration_ms = self.record_op("click_locator", &label, started, true, detail);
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

        let hover_res = if has_box && resolved.hit_verified != Some(false) {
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
            match self.bridge.evaluate_script(dom_hover_js).await {
                Ok(val) => {
                    check_eval_exception(&val, "hover_locator")?;
                    if extract_eval_value(&val).and_then(Value::as_str) == Some("MISSING") {
                        Err(BotBrowserError::LocatorNotFound(format!(
                            "hover target detached before dispatch ({label})"
                        )))
                    } else {
                        Ok(())
                    }
                }
                Err(e) => Err(e),
            }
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
        self.fill_locator_with_options(
            locator,
            value,
            &FillOptions {
                is_secret,
                clear_first: true,
            },
        )
        .await
    }

    async fn fill_locator_with_options(
        &self,
        locator: &SemanticLocator,
        value: &str,
        options: &FillOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let is_secret = options.is_secret;
        let clear_first = options.clear_first;
        let started = Instant::now();
        let label = locator.display_label();

        if !is_secret && locator.is_sensitive_hint() {
            let err = BotBrowserError::Cdp(format!(
                "refusing non-secret fill into sensitive locator ({label})"
            ));
            self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        let resolved = match self
            .resolve_locator_internal_with_options(locator, true, true, true, false)
            .await
        {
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

        if resolved.disabled {
            let err = BotBrowserError::Cdp(format!(
                "refusing fill into disabled element ({label})"
            ));
            self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }
        if resolved.readonly {
            let err = BotBrowserError::Cdp(format!(
                "refusing fill into read-only element ({label})"
            ));
            self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        let input_type_lower = resolved
            .input_type
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let is_html5_native_setter_input = !is_secret
            && !resolved.is_sensitive
            && resolved.tag.as_deref().is_some_and(|t| t == "input")
            && matches!(
                input_type_lower.as_str(),
                "date" | "time" | "datetime-local" | "month" | "week" | "color" | "range"
            );

        if is_html5_native_setter_input {
            let set_js = build_set_html5_input_value_js(value)?;
            let eval_res = self.bridge.evaluate_script(&set_js).await?;
            check_eval_exception(&eval_res, "fill_locator_html5")?;
            let set_ok = extract_eval_value(&eval_res)
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !set_ok {
                let err = BotBrowserError::Cdp(format!(
                    "failed setting HTML5 input[type=\"{input_type_lower}\"] value ({label})"
                ));
                self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
                return Err(err);
            }
            let duration_ms = self.record_op(
                "fill_locator",
                &label,
                started,
                true,
                Some(format!("html5_native_setter={input_type_lower}")),
            );
            return Ok(ActionOutcome {
                ok: true,
                operation: "fill_locator".to_string(),
                duration_ms,
                matched_strategy: resolved.strategy,
                matched_selector: resolved.selector,
                x: resolved.center_x,
                y: resolved.center_y,
                extracted_text: None,
            });
        }

        // On real browsers, activate editable targets via a genuine pointer click when hit-verified
        // so Material / Google Wiz / Angular comboboxes receive OS/widget focus and retain focus
        // for subsequent `press_key("Enter")`.
        if self.bridge.transport().is_real_browser_transport()
            && resolved.hit_verified == Some(true)
        {
            if let (Some(cx), Some(cy)) = (resolved.center_x, resolved.center_y) {
                if cx.is_finite() && cy.is_finite() {
                    let _ = self.bridge.click_coords(cx, cy).await;
                }
            }
        }

        if clear_first {
            if let Err(e) = self.clear_focused_input_internal().await {
                self.record_op("fill_locator", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        } else {
            // Move caret to end without clearing or reading back any secret value.
            let _ = self
                .bridge
                .evaluate_script(MOVE_CARET_TO_END_FOCUSED_JS)
                .await;
        }

        // Secrets must ONLY travel via Input.insertText, never Runtime.evaluate.
        if let Err(e) = self.bridge.insert_text(value).await {
            self.record_op("fill_locator", &label, started, false, Some(e.to_string()));
            return Err(e);
        }

        // 5-state fill verification for non-secret fields ONLY (zero readback for secrets!).
        let mut detail = if is_secret {
            Some("secret_filled".to_string())
        } else {
            None
        };
        if !is_secret && !resolved.is_sensitive {
            if let Some(before_val) = resolved.current_value.as_deref() {
                let input_type = input_type_lower.as_str();
                if let Some(actual) = self.read_non_secret_last_resolved_value().await {
                    let mut outcome =
                        classify_fill_outcome(before_val, value, &actual, clear_first, input_type);
                    if !outcome.is_accepted() {
                        // Retry ONCE after real pointer activation for editors that mount state on
                        // pointer click (never retried on Transformed/Equivalent so formatted
                        // inputs are never double-typed, and never clicking obstructed coords).
                        if resolved.hit_verified != Some(false) {
                            if let (Some(cx), Some(cy)) = (resolved.center_x, resolved.center_y) {
                                if cx.is_finite() && cy.is_finite() {
                                    let _ = self.bridge.click_coords(cx, cy).await;
                                }
                            }
                        }
                        if clear_first {
                            self.clear_focused_input_internal().await?;
                        } else {
                            let _ = self
                                .bridge
                                .evaluate_script(MOVE_CARET_TO_END_FOCUSED_JS)
                                .await;
                        }
                        self.bridge.insert_text(value).await?;
                        if let Some(retry_actual) = self.read_non_secret_last_resolved_value().await
                        {
                            outcome = classify_fill_outcome(
                                before_val,
                                value,
                                &retry_actual,
                                clear_first,
                                input_type,
                            );
                        }
                        // Final fallback for `<input type="number">` when Chromium rejects partial
                        // insertText formatting (non-secret only).
                        if !outcome.is_accepted() && input_type == "number" && clear_first {
                            if let Ok(set_js) = build_set_html5_input_value_js(value) {
                                let _ = self.bridge.evaluate_script(&set_js).await;
                                if let Some(num_actual) =
                                    self.read_non_secret_last_resolved_value().await
                                {
                                    outcome = classify_fill_outcome(
                                        before_val,
                                        value,
                                        &num_actual,
                                        true,
                                        input_type,
                                    );
                                }
                            }
                        }
                    }
                    if !outcome.is_accepted() {
                        let err = BotBrowserError::Cdp(format!(
                            "fill_locator({label}) did not take effect after retry (fill_outcome={})",
                            outcome.as_str()
                        ));
                        self.record_op(
                            "fill_locator",
                            &label,
                            started,
                            false,
                            Some(err.to_string()),
                        );
                        return Err(err);
                    }
                    detail = Some(format!("fill_outcome={}", outcome.as_str()));
                }
            }
        }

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
        self.press_key_with_options(key, None, 0).await
    }

    async fn press_key_with_options(
        &self,
        key: &str,
        locator: Option<&SemanticLocator>,
        modifiers: u8,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let held = *self.held_modifiers.lock();
        let spec = resolve_key_chord(key, modifiers | held)?;
        let chord_label = format_key_chord_with_modifiers(&spec);
        let is_nav_capable = spec.is_enter || spec.key == " ";
        let pre_url = if is_nav_capable {
            self.bridge.authoritative_main_frame_url().await.ok()
        } else {
            None
        };

        let mut matched_strategy: Option<String> = None;
        let mut matched_selector: Option<String> = None;
        let mut target_x: Option<f64> = None;
        let mut target_y: Option<f64> = None;

        if let Some(loc) = locator {
            let resolved = match self
                .resolve_locator_internal_with_options(loc, true, true, true, false)
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    self.record_op("press_key", &chord_label, started, false, Some(e.to_string()));
                    return Err(e);
                }
            };
            if self.bridge.transport().is_real_browser_transport()
                && resolved.hit_verified == Some(true)
            {
                if let (Some(cx), Some(cy)) = (resolved.center_x, resolved.center_y) {
                    if cx.is_finite() && cy.is_finite() {
                        let _ = self.bridge.click_coords(cx, cy).await;
                    }
                }
            }
            matched_strategy = resolved.strategy;
            matched_selector = resolved.selector;
            target_x = resolved.center_x;
            target_y = resolved.center_y;
        } else if self.bridge.transport().is_real_browser_transport() {
            // Check deep Shadow DOM / same-origin iframe `activeElement` and recover focus onto
            // `window.__fabushiLastResolved` if focus drifted back to `<body>`/`null` after fill.
            let _ = self.ensure_focus_before_key_press().await;
        }

        let res: Result<(), BotBrowserError> = if spec.needs_insert_text && spec.modifiers == 0 {
            if let Some(ref txt) = spec.text {
                self.bridge.insert_text(txt).await.map(|_| ())
            } else {
                Ok(())
            }
        } else if spec.is_enter && (spec.modifiers & 6) == 0 {
            // Hardware-equivalent Enter sequence: `rawKeyDown` + `char` (with `unmodifiedText`
            // and `nativeVirtualKeyCode`) + `keyUp` so Chromium/Blink fires keydown, keypress,
            // and default form/combobox submission cleanly.
            let vk = spec.windows_virtual_key_code.or(Some(13));
            let nvk = vk;
            let r1 = self
                .dispatch_key_event(KeyInputEvent {
                    kind: KeyEventKind::RawKeyDown,
                    key: spec.key.clone(),
                    code: Some(spec.code.clone()),
                    text: Some("\r".into()),
                    unmodified_text: Some("\r".into()),
                    windows_virtual_key_code: vk,
                    native_virtual_key_code: nvk,
                    modifiers: spec.modifiers,
                })
                .await;
            match r1 {
                Ok(()) => {
                    let r2 = self
                        .dispatch_key_event(KeyInputEvent {
                            kind: KeyEventKind::Char,
                            key: spec.key.clone(),
                            code: Some(spec.code.clone()),
                            text: Some("\r".into()),
                            unmodified_text: Some("\r".into()),
                            windows_virtual_key_code: vk,
                            native_virtual_key_code: nvk,
                            modifiers: spec.modifiers,
                        })
                        .await;
                    match r2 {
                        Ok(()) => {
                            self.dispatch_key_event(KeyInputEvent {
                                kind: KeyEventKind::KeyUp,
                                key: spec.key.clone(),
                                code: Some(spec.code.clone()),
                                text: None,
                                unmodified_text: None,
                                windows_virtual_key_code: vk,
                                native_virtual_key_code: nvk,
                                modifiers: spec.modifiers,
                            })
                            .await
                        }
                        Err(e) => Err(e),
                    }
                }
                Err(e) => Err(e),
            }
        } else {
            let down_kind = if spec.is_printable && spec.text.is_some() {
                KeyEventKind::KeyDown
            } else {
                KeyEventKind::RawKeyDown
            };
            let vk = spec.windows_virtual_key_code;
            let down_res = self
                .dispatch_key_event(KeyInputEvent {
                    kind: down_kind,
                    key: spec.key.clone(),
                    code: Some(spec.code.clone()),
                    text: spec.text.clone(),
                    unmodified_text: spec.unmodified_text.clone(),
                    windows_virtual_key_code: vk,
                    native_virtual_key_code: vk,
                    modifiers: spec.modifiers,
                })
                .await;
            match down_res {
                Ok(()) => {
                    self.dispatch_key_event(KeyInputEvent {
                        kind: KeyEventKind::KeyUp,
                        key: spec.key.clone(),
                        code: Some(spec.code.clone()),
                        text: None,
                        unmodified_text: None,
                        windows_virtual_key_code: vk,
                        native_virtual_key_code: vk,
                        modifiers: spec.modifiers,
                    })
                    .await
                }
                Err(e) => Err(e),
            }
        };

        if let Err(e) = res {
            self.record_op("press_key", &chord_label, started, false, Some(e.to_string()));
            return Err(e);
        }

        if is_nav_capable {
            let (post_url, _) = match self.enforce_post_action_origin_policy("press_key").await {
                Ok(pair) => pair,
                Err(e) => {
                    self.record_op("press_key", &chord_label, started, false, Some(e.to_string()));
                    return Err(e);
                }
            };
            if pre_url.is_some() && post_url.is_some() && pre_url != post_url {
                self.ref_registry.lock().invalidate_all("main");
            }
        }

        let duration_ms = self.record_op("press_key", &chord_label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "press_key".to_string(),
            duration_ms,
            matched_strategy,
            matched_selector,
            x: target_x,
            y: target_y,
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

        let is_real = self.bridge.transport().is_real_browser_transport();
        let (wheel_x, wheel_y, before_scroll) = if is_real {
            self.read_viewport_center_and_scroll_state().await
        } else {
            (320.0, 240.0, None)
        };

        let wheel_res = self
            .dispatch_pointer_event(PointerInputEvent {
                kind: PointerEventKind::Wheel,
                x: wheel_x,
                y: wheel_y,
                button: PointerButton::None,
                click_count: 0,
                delta_x,
                delta_y,
                modifiers: 0,
            })
            .await;

        let res = match wheel_res {
            Ok(()) => {
                // On real browsers, check BOTH window scroll offsets AND the composed-tree
                // scrollable ancestor under viewport center so inner SPA scrollers (Gemini/Slack/
                // WeChat MP) are never double-scrolled after a successful wheel dispatch.
                if is_real && (delta_x.abs() >= 1.0 || delta_y.abs() >= 1.0) {
                    if let Some((bx, by, bcx, bcy)) = before_scroll {
                        let (_, _, after_scroll) =
                            self.read_viewport_center_and_scroll_state().await;
                        let moved = after_scroll.is_some_and(|(ax, ay, acx, acy)| {
                            (ax - bx).abs() >= 1.0
                                || (ay - by).abs() >= 1.0
                                || (acx - bcx).abs() >= 1.0
                                || (acy - bcy).abs() >= 1.0
                        });
                        if !moved {
                            let fallback_js = format!(
                                r#"(() => {{
  const dx = {delta_x}, dy = {delta_y};
  const vw = Number(window.innerWidth || 0), vh = Number(window.innerHeight || 0);
  function deepElementFromPoint(x, y) {{
    let el = (typeof document.elementFromPoint === "function") ? document.elementFromPoint(x, y) : null;
    let depth = 0;
    while (el && el.shadowRoot && typeof el.shadowRoot.elementFromPoint === "function" && depth < 12) {{
      const inner = el.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === el) break;
      el = inner;
      depth++;
    }}
    return el;
  }}
  function composedParent(el) {{
    if (!el) return null;
    if (el.assignedSlot) return el.assignedSlot;
    if (el.parentElement) return el.parentElement;
    const r = typeof el.getRootNode === "function" ? el.getRootNode() : null;
    return r && r.nodeType === 11 ? r.host : null;
  }}
  let el = deepElementFromPoint(vw / 2, vh / 2);
  let guard = 0;
  while (el && el !== document.body && el !== document.documentElement && guard < 32) {{
    guard++;
    try {{
      const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
      const st = win.getComputedStyle(el);
      const canY = Math.abs(dy) >= 1 && /^(auto|scroll|overlay)$/.test(st.overflowY) && el.scrollHeight > el.clientHeight + 1;
      const canX = Math.abs(dx) >= 1 && /^(auto|scroll|overlay)$/.test(st.overflowX) && el.scrollWidth > el.clientWidth + 1;
      if (canY || canX) {{
        const prevY = el.scrollTop, prevX = el.scrollLeft;
        el.scrollBy(dx, dy);
        if (Math.abs(el.scrollTop - prevY) >= 1 || Math.abs(el.scrollLeft - prevX) >= 1) return true;
      }}
    }} catch (_) {{}}
    el = composedParent(el);
  }}
  window.scrollBy(dx, dy);
  return true;
}})()"#
                            );
                            let _ = self.bridge.evaluate_script(&fallback_js).await;
                        }
                    }
                }
                Ok(())
            }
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
            x: Some(wheel_x),
            y: Some(wheel_y),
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
        let mut consecutive_idle_checks: u32 = 0;
        loop {
            match self
                .resolve_locator_internal_with_options(locator, false, false, false, true)
                .await
            {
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
                    // Fast-fail once the page is clearly idle (readyState=complete, zero in-flight
                    // network requests, no DOM mutations for >= 1200ms) across 2 consecutive checks
                    // after an initial 1500ms grace window.
                    if timeout_ms >= 2_500 && started.elapsed() >= Duration::from_millis(1_500) {
                        if crate::observer::is_page_idle_without_target(self, 1_200).await {
                            consecutive_idle_checks += 1;
                            if consecutive_idle_checks >= 2 {
                                let err = BotBrowserError::LocatorNotFound(format!(
                                    "page is idle without target ({label}) after {}ms",
                                    started.elapsed().as_millis()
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
                        } else {
                            consecutive_idle_checks = 0;
                        }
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
                    consecutive_idle_checks = 0;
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

        // Path 1: AX / OOPIF / closed-Shadow-DOM ref with known `backend_node_id` & owning `session_id`.
        let stored_ref = match self.check_locator_ref_freshness(locator) {
            Ok(s) => s,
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
        if let Some(ref stored) = stored_ref {
            if stored.backend_node_id > 0 {
                if let Ok(_) = self
                    .bridge
                    .upload_sandboxed_files_by_backend_node(
                        &sandbox,
                        stored.backend_node_id,
                        &canonical_paths,
                        stored.session_id.as_deref(),
                    )
                    .await
                {
                    let duration_ms = self.record_op(
                        "upload_sandboxed_files",
                        &label,
                        started,
                        true,
                        Some(format!(
                            "files={} via=backend_node_id",
                            canonical_paths.len()
                        )),
                    );
                    return Ok(ActionOutcome {
                        ok: true,
                        operation: "upload_sandboxed_files".to_string(),
                        duration_ms,
                        matched_strategy: Some("ax_backend_node".to_string()),
                        matched_selector: Some(format!("ax:backend:{}", stored.backend_node_id)),
                        x: None,
                        y: None,
                        extracted_text: None,
                    });
                }
            }
        }

        // Path 2: Deep JS locator resolution (pierces open Shadow DOM & same-origin iframes)
        // followed by `Runtime.evaluate(returnByValue=false)` -> `DOM.describeNode({ objectId })`
        // -> `backendNodeId` without ever using `pierce: true`.
        let (matched_strategy, selector) =
            match self.resolve_locator_internal(locator, true, false).await {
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
                    if let Ok(remote) = self
                        .bridge
                        .send_guarded_command(
                            "Runtime.evaluate",
                            json!({
                                "expression": "window.__fabushiLastResolved",
                                "returnByValue": false
                            }),
                        )
                        .await
                    {
                        if let Some(object_id) = remote
                            .get("result")
                            .and_then(|r| r.get("objectId"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            let describe_res = self
                                .bridge
                                .send_guarded_command(
                                    "DOM.describeNode",
                                    json!({ "objectId": object_id }),
                                )
                                .await;
                            let _ = self
                                .bridge
                                .send_guarded_command(
                                    "Runtime.releaseObject",
                                    json!({ "objectId": object_id }),
                                )
                                .await;
                            if let Ok(described) = describe_res {
                                if let Some(bid) = described
                                    .get("node")
                                    .unwrap_or(&described)
                                    .get("backendNodeId")
                                    .and_then(Value::as_i64)
                                    .filter(|&id| id > 0)
                                {
                                    if self
                                        .bridge
                                        .upload_sandboxed_files_by_backend_node(
                                            &sandbox,
                                            bid,
                                            &canonical_paths,
                                            None,
                                        )
                                        .await
                                        .is_ok()
                                    {
                                        let duration_ms = self.record_op(
                                            "upload_sandboxed_files",
                                            &label,
                                            started,
                                            true,
                                            Some(format!(
                                                "files={} via=object_id_backend_node",
                                                canonical_paths.len()
                                            )),
                                        );
                                        return Ok(ActionOutcome {
                                            ok: true,
                                            operation: "upload_sandboxed_files".to_string(),
                                            duration_ms,
                                            matched_strategy: resolved.strategy,
                                            matched_selector: resolved
                                                .selector
                                                .or_else(|| Some(format!("ax:backend:{bid}"))),
                                            x: None,
                                            y: None,
                                            extracted_text: None,
                                        });
                                    }
                                }
                            }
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

        // Path 3: Main-document `DOM.getDocument` + `DOM.querySelector` fallback.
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

        let resolved = if event.kind != KeyEventKind::Char
            && (event.code.is_none() || event.windows_virtual_key_code.is_none())
            && !event.key.is_empty()
            && event.key != "Unidentified"
        {
            resolve_key_chord(&event.key, event.modifiers).ok()
        } else {
            None
        };

        let key = resolved
            .as_ref()
            .map(|spec| spec.key.clone())
            .unwrap_or(event.key);
        let code = event.code.or_else(|| {
            resolved
                .as_ref()
                .filter(|spec| !spec.code.is_empty())
                .map(|spec| spec.code.clone())
        });
        let vk = event
            .windows_virtual_key_code
            .or_else(|| resolved.as_ref().and_then(|spec| spec.windows_virtual_key_code));
        let nvk = event.native_virtual_key_code.or(vk);
        let text = match event.kind {
            KeyEventKind::KeyUp => None,
            _ => event.text,
        };
        let unmodified_text = match event.kind {
            KeyEventKind::KeyUp => None,
            _ => event.unmodified_text.or_else(|| {
                resolved
                    .as_ref()
                    .and_then(|spec| spec.unmodified_text.clone())
                    .or_else(|| text.clone())
            }),
        };

        let cdp_type = match event.kind {
            KeyEventKind::RawKeyDown => "rawKeyDown",
            KeyEventKind::KeyDown => {
                if text.as_deref().is_some_and(|t| !t.is_empty()) {
                    "keyDown"
                } else {
                    "rawKeyDown"
                }
            }
            KeyEventKind::KeyUp => "keyUp",
            KeyEventKind::Char => "char",
        };
        let mut params = json!({
            "type": cdp_type,
            "key": key,
            "modifiers": event.modifiers,
        });
        if let Some(obj) = params.as_object_mut() {
            if let Some(code) = code {
                obj.insert("code".to_string(), Value::String(code));
            }
            if let Some(text) = text {
                obj.insert("text".to_string(), Value::String(text));
            }
            if let Some(unmod) = unmodified_text {
                obj.insert("unmodifiedText".to_string(), Value::String(unmod));
            }
            if let Some(vk) = vk {
                obj.insert("windowsVirtualKeyCode".to_string(), json!(vk));
            }
            if let Some(nvk) = nvk {
                obj.insert("nativeVirtualKeyCode".to_string(), json!(nvk));
            }
        }
        self.bridge
            .send_guarded_command("Input.dispatchKeyEvent", params)
            .await
            .map(|_| ())
    }

    async fn select_option_locator(
        &self,
        locator: &SemanticLocator,
        option_label: Option<&str>,
        option_value: Option<&str>,
        option_index: Option<usize>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = locator.display_label();
        let _ = self.check_locator_ref_freshness(locator)?;

        let script = crate::observer::build_native_select_or_inspect_js(
            locator,
            option_label,
            option_value,
            option_index,
        )?;
        let eval_val = self.eval_js(&script).await?;
        let parsed: Value = if let Some(s) = eval_val.as_str() {
            serde_json::from_str(s).unwrap_or(Value::Null)
        } else {
            eval_val
        };
        let status = parsed
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("not_found");
        if status == "selected_native" {
            let chosen_label = parsed
                .get("selected_label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            self.enforce_post_action_origin_policy("select_option").await?;
            let duration_ms = self.record_op("select_option", &label, started, true, None);
            return Ok(ActionOutcome {
                ok: true,
                operation: "select_option".to_string(),
                duration_ms,
                matched_strategy: Some("native_select".to_string()),
                matched_selector: Some(label),
                x: None,
                y: None,
                extracted_text: Some(chosen_label),
            });
        }
        if status == "option_not_found" {
            let avail = parsed
                .get("available_options")
                .map(ToString::to_string)
                .unwrap_or_default();
            let err = BotBrowserError::LocatorNotFound(format!(
                "option not found on <select> ({label}); available_options={avail}"
            ));
            self.record_op("select_option", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        // Custom dropdown trigger (Element UI / Ant Design / Material / ARIA combobox):
        // open the dropdown via trusted click, locate the visible option, and prefer trusted CDP
        // pointer click on its coordinates (falling back to synthetic DOM click only if needed).
        let _ = self.click_locator(locator).await?;
        if self.backend_kind() != BrowserBackendKind::MockCdp {
            tokio::time::sleep(Duration::from_millis(160)).await;
        }

        let is_real = self.bridge.transport().is_real_browser_transport();
        let opt_script = if is_real {
            crate::observer::build_find_overlay_option_js(option_label, option_value, option_index)
        } else {
            crate::observer::build_click_overlay_option_js(option_label, option_value, option_index)
        };
        let mut opt_parsed = Value::Null;
        for attempt in 0..3 {
            let v = self.eval_js(&opt_script).await?;
            opt_parsed = if let Some(s) = v.as_str() {
                serde_json::from_str(s).unwrap_or(Value::Null)
            } else {
                v
            };
            let st = opt_parsed
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("no_overlay_options");
            if st == "selected_overlay" || st == "located_overlay" || st == "option_not_found" {
                break;
            }
            if attempt < 2 && self.backend_kind() != BrowserBackendKind::MockCdp {
                tokio::time::sleep(Duration::from_millis(160)).await;
            }
        }
        let st = opt_parsed
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("no_overlay_options");
        if st == "located_overlay" || st == "selected_overlay" {
            let chosen_label = opt_parsed
                .get("selected_label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let ox = opt_parsed.get("x").and_then(Value::as_f64);
            let oy = opt_parsed.get("y").and_then(Value::as_f64);
            if st == "located_overlay" {
                let clicked_cdp = match (ox, oy) {
                    (Some(cx), Some(cy)) if cx.is_finite() && cy.is_finite() => {
                        self.bridge.click_coords(cx, cy).await.is_ok()
                    }
                    _ => false,
                };
                if !clicked_cdp {
                    let fallback = crate::observer::build_click_overlay_option_js(
                        option_label,
                        option_value,
                        option_index,
                    );
                    let _ = self.eval_js(&fallback).await;
                }
            }
            self.enforce_post_action_origin_policy("select_option").await?;
            let duration_ms = self.record_op("select_option", &label, started, true, None);
            return Ok(ActionOutcome {
                ok: true,
                operation: "select_option".to_string(),
                duration_ms,
                matched_strategy: Some("custom_dropdown_overlay".to_string()),
                matched_selector: Some(label),
                x: ox,
                y: oy,
                extracted_text: Some(chosen_label),
            });
        }
        let avail = opt_parsed
            .get("available_options")
            .map(ToString::to_string)
            .unwrap_or_else(|| "[]".to_string());
        let err = BotBrowserError::LocatorNotFound(format!(
            "custom dropdown option not found after opening ({label}), status={st}, available_options={avail}"
        ));
        self.record_op("select_option", &label, started, false, Some(err.to_string()));
        Err(err)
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

    async fn handle_js_dialog(
        &self,
        accept: bool,
        prompt_text: Option<&str>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = if accept { "accept" } else { "dismiss" };
        let res = self.bridge.handle_js_dialog(accept, prompt_text).await;
        if let Err(e) = res {
            self.record_op("handle_js_dialog", label, started, false, Some(e.to_string()));
            return Err(e);
        }
        let duration_ms = self.record_op("handle_js_dialog", label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "handle_js_dialog".to_string(),
            duration_ms,
            matched_strategy: Some("cdp_dialog".to_string()),
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn drag_locator(
        &self,
        source: &SemanticLocator,
        target: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = format!("{} -> {}", source.display_label(), target.display_label());
        let first_src = match self.resolve_locator_internal(source, true, false).await {
            Ok(r) => r,
            Err(e) => {
                self.record_op("drag_locator", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        };
        let dst_resolved = match self.resolve_locator_internal(target, true, false).await {
            Ok(r) => r,
            Err(e) => {
                self.record_op("drag_locator", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        };
        // Re-measure source without scrolling after target resolution in case scrolling `target`
        // shifted the viewport, so drag start coordinates `(sx, sy)` are never stale.
        let src_resolved = self
            .resolve_locator_internal(source, false, false)
            .await
            .unwrap_or(first_src);
        let (Some(sx), Some(sy)) = (src_resolved.center_x, src_resolved.center_y) else {
            let err = BotBrowserError::LocatorNotFound(format!(
                "drag source has no visible coordinates: {}",
                source.display_label()
            ));
            self.record_op("drag_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        };
        let (Some(tx), Some(ty)) = (dst_resolved.center_x, dst_resolved.center_y) else {
            let err = BotBrowserError::LocatorNotFound(format!(
                "drag target has no visible coordinates: {}",
                target.display_label()
            ));
            self.record_op("drag_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        };
        if let Err(e) = self.bridge.drag_coords(sx, sy, tx, ty).await {
            self.record_op("drag_locator", &label, started, false, Some(e.to_string()));
            return Err(e);
        }
        let duration_ms = self.record_op("drag_locator", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "drag_locator".to_string(),
            duration_ms,
            matched_strategy: dst_resolved.strategy,
            matched_selector: dst_resolved.selector,
            x: Some(tx),
            y: Some(ty),
            extracted_text: None,
        })
    }

    async fn drag_coords(
        &self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = format!("({from_x:.1},{from_y:.1})->({to_x:.1},{to_y:.1})");
        if let Err(e) = self.bridge.drag_coords(from_x, from_y, to_x, to_y).await {
            self.record_op("drag_coords", &label, started, false, Some(e.to_string()));
            return Err(e);
        }
        let duration_ms = self.record_op("drag_coords", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "drag_coords".to_string(),
            duration_ms,
            matched_strategy: Some("coords".to_string()),
            matched_selector: None,
            x: Some(to_x),
            y: Some(to_y),
            extracted_text: None,
        })
    }

    async fn scroll_target_into_view_or_container(
        &self,
        locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = locator.display_label();
        self.check_locator_ref_freshness(locator)?;
        let req_js = build_scrollable_ancestor_request_js(locator)?;
        let raw = self.bridge.evaluate_script(&req_js).await?;
        let req: ScrollableAncestorRequest =
            parse_eval_json(&raw, "scroll_target_into_view_or_container")?;
        if !req.found {
            let err = BotBrowserError::LocatorNotFound(label.clone());
            self.record_op(
                "scroll_target_into_view_or_container",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        }

        if req.needs_scroll {
            let steps = plan_eased_wheel_steps(req.delta_x, req.delta_y);
            let mut wheel_ok = true;
            for (idx, (dx, dy)) in steps.iter().enumerate() {
                if self
                    .dispatch_pointer_event(PointerInputEvent {
                        kind: PointerEventKind::Wheel,
                        x: req.x,
                        y: req.y,
                        button: PointerButton::None,
                        click_count: 0,
                        delta_x: *dx,
                        delta_y: *dy,
                        modifiers: 0,
                    })
                    .await
                    .is_err()
                {
                    wheel_ok = false;
                    break;
                }
                if idx + 1 < steps.len() {
                    tokio::time::sleep(Duration::from_millis(8)).await;
                }
            }

            // Re-check whether the wheel motion actually scrolled the target into view; fall back
            // once to programmatic scrollIntoView if a wheel listener called preventDefault().
            let needs_fallback = if !wheel_ok {
                true
            } else if let Ok(post_raw) = self.bridge.evaluate_script(&req_js).await {
                parse_eval_json::<ScrollableAncestorRequest>(&post_raw, "scroll_recheck")
                    .map_or(false, |post| {
                        post.needs_scroll
                            && (post.delta_x - req.delta_x).abs() < 1.0
                            && (post.delta_y - req.delta_y).abs() < 1.0
                    })
            } else {
                false
            };

            if needs_fallback {
                let _ = self.resolve_locator_internal(locator, true, false).await;
            }
        }

        let duration_ms = self.record_op(
            "scroll_target_into_view_or_container",
            &label,
            started,
            true,
            None,
        );
        Ok(ActionOutcome {
            ok: true,
            operation: "scroll_target_into_view_or_container".to_string(),
            duration_ms,
            matched_strategy: Some("scroll_container".to_string()),
            matched_selector: req.selector,
            x: Some(req.x),
            y: Some(req.y),
            extracted_text: None,
        })
    }

    async fn paste_rich_text(
        &self,
        locator: &SemanticLocator,
        text: &str,
        html: Option<&str>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = locator.display_label();
        if locator.is_sensitive_hint() {
            let err = BotBrowserError::PermissionDenied(format!(
                "refusing paste_rich_text into sensitive locator ({label})"
            ));
            self.record_op("paste_rich_text", &label, started, false, Some(err.to_string()));
            return Err(err);
        }
        let resolved = match self.resolve_locator_internal(locator, true, true).await {
            Ok(r) => r,
            Err(e) => {
                self.record_op("paste_rich_text", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        };
        if resolved.is_sensitive {
            let err = BotBrowserError::PermissionDenied(format!(
                "refusing paste_rich_text into sensitive/password element ({label})"
            ));
            self.record_op("paste_rich_text", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        let paste_js = build_synthetic_paste_rich_text_js(text, html)?;
        let eval_res = self.bridge.evaluate_script(&paste_js).await?;
        let status: SyntheticPasteResult = parse_eval_json(&eval_res, "paste_rich_text")?;
        if !status.ok {
            let err = BotBrowserError::Cdp(
                status
                    .error
                    .unwrap_or_else(|| "synthetic paste_rich_text failed".to_string()),
            );
            self.record_op("paste_rich_text", &label, started, false, Some(err.to_string()));
            return Err(err);
        }
        if status.needs_insert_text && !text.is_empty() {
            self.bridge.insert_text(text).await?;
        }

        let duration_ms = self.record_op("paste_rich_text", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "paste_rich_text".to_string(),
            duration_ms,
            matched_strategy: resolved.strategy,
            matched_selector: resolved.selector,
            x: resolved.center_x,
            y: resolved.center_y,
            extracted_text: None,
        })
    }

    async fn stop_loading_and_probe(&self) -> Result<NavigationRecoveryReport, BotBrowserError> {
        let started = Instant::now();
        let prev_url = self.bridge.authoritative_main_frame_url().await.ok();
        let res = self
            .bridge
            .stop_loading_and_probe(prev_url.as_deref())
            .await;
        self.record_op(
            "stop_loading_and_probe",
            "stop_loading",
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
    }

    async fn intercept_unexpected_file_chooser(
        &self,
        enabled: bool,
    ) -> Result<(), BotBrowserError> {
        let started = Instant::now();
        let label = if enabled { "enable" } else { "disable" };
        let res = self
            .bridge
            .intercept_unexpected_file_chooser(enabled)
            .await
            .map(|_| ());
        self.record_op(
            "intercept_unexpected_file_chooser",
            label,
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
    }

    async fn page_fetch(
        &self,
        url: &str,
        method: &str,
        headers: &HashMap<String, String>,
        body: Option<&str>,
    ) -> Result<PageFetchResponse, BotBrowserError> {
        const MAX_PAGE_FETCH_BODY_BYTES: usize = 64 * 1024;
        let started = Instant::now();

        let mut cached_source_origin: Option<Option<String>> = None;
        let (canonical_url, _) = match self
            .validate_download_or_fetch_url(url, &mut cached_source_origin)
            .await
        {
            Ok(pair) => pair,
            Err(err) => {
                self.record_blocked_if_facts(url, &err);
                self.record_op("page_fetch", url, started, false, Some(err.to_string()));
                return Err(err);
            }
        };
        if canonical_url.eq_ignore_ascii_case("about:blank") {
            let err = BotBrowserError::OriginDenied {
                code: "invalid_scheme_or_credentials".to_string(),
                reason: "page_fetch requires an http(s) URL".to_string(),
            };
            self.record_blocked_if_facts(url, &err);
            self.record_op("page_fetch", url, started, false, Some(err.to_string()));
            return Err(err);
        }
        if self.bridge.transport().is_real_browser_transport() {
            let policy_opt = self.origin_policy();
            if let Err(err) = validate_navigation_dns_ips_with_offline_opt_in(
                &canonical_url,
                policy_opt.as_ref(),
                self.effective_allow_offline_dns(),
            )
            .await
            {
                self.record_blocked_if_facts(&canonical_url, &err);
                self.record_op(
                    "page_fetch",
                    &canonical_url,
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
        }

        let norm_method = method.trim().to_ascii_uppercase();
        if !matches!(
            norm_method.as_str(),
            "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS"
        ) {
            let err = BotBrowserError::PermissionDenied(format!(
                "page_fetch does not allow HTTP method '{method}'"
            ));
            self.record_op("page_fetch", &canonical_url, started, false, Some(err.to_string()));
            return Err(err);
        }

        let mut safe_headers = HashMap::new();
        for (k, v) in headers {
            let kn = k.trim();
            let kl = kn.to_ascii_lowercase();
            if kn.is_empty()
                || kn.chars().any(|c| c.is_ascii_control())
                || v.chars().any(|c| c.is_ascii_control())
            {
                return Err(BotBrowserError::PermissionDenied(
                    "page_fetch header contains disallowed control characters".to_string(),
                ));
            }
            if matches!(
                kl.as_str(),
                "cookie" | "host" | "origin" | "referer" | "proxy-authorization"
            ) || kl.starts_with("sec-")
            {
                return Err(BotBrowserError::PermissionDenied(format!(
                    "page_fetch forbids setting restricted header '{kn}'"
                )));
            }
            safe_headers.insert(kn.to_string(), v.clone());
        }

        let script = build_in_page_fetch_js(
            &canonical_url,
            &norm_method,
            &safe_headers,
            body,
            MAX_PAGE_FETCH_BODY_BYTES,
        )?;
        let eval_res = self
            .bridge
            .send_guarded_command(
                "Runtime.evaluate",
                json!({
                    "expression": script,
                    "awaitPromise": true,
                    "returnByValue": true
                }),
            )
            .await?;
        let raw_resp: RawPageFetchPayload = parse_eval_json(&eval_res, "page_fetch")?;
        if let Some(err_msg) = raw_resp.error.filter(|s| !s.is_empty()) {
            let err = BotBrowserError::Cdp(format!("page_fetch failed: {err_msg}"));
            self.record_op("page_fetch", &canonical_url, started, false, Some(err.to_string()));
            return Err(err);
        }

        let final_url = if raw_resp.url.trim().is_empty() {
            canonical_url.clone()
        } else {
            raw_resp.url.trim().to_string()
        };
        if final_url != canonical_url {
            if let Err(err) = self
                .validate_download_or_fetch_url(&final_url, &mut cached_source_origin)
                .await
            {
                self.record_blocked_if_facts(&final_url, &err);
                self.record_op("page_fetch", &final_url, started, false, Some(err.to_string()));
                return Err(err);
            }
        }

        let sanitized_body = crate::readonly_eval::sanitize_readonly_eval_value(
            Value::String(raw_resp.body),
            MAX_PAGE_FETCH_BODY_BYTES,
        );
        let mut resp_headers = HashMap::new();
        for (k, v) in raw_resp.headers {
            let kl = k.to_ascii_lowercase();
            if matches!(
                kl.as_str(),
                "set-cookie" | "authorization" | "proxy-authenticate" | "www-authenticate"
            ) {
                continue;
            }
            resp_headers.insert(k, v);
        }

        let response = PageFetchResponse {
            status: raw_resp.status,
            ok: raw_resp.ok,
            url: crate::host_facts::redact_sensitive_url(&final_url),
            content_type: raw_resp.content_type,
            headers: resp_headers,
            body: sanitized_body.text,
            truncated: raw_resp.truncated || sanitized_body.truncated,
        };
        self.record_op("page_fetch", &response.url, started, true, None);
        Ok(response)
    }

    async fn click_coords_with_options(
        &self,
        x: f64,
        y: f64,
        options: &ClickOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        self.mark_action_started();
        if self.sandbox().is_some() && !self.sandbox_download_configured.load(Ordering::Acquire) {
            let _ = self.configure_sandbox_download_dir().await;
        }
        let label = format!("({x:.1},{y:.1})");
        if !x.is_finite() || !y.is_finite() {
            let err = BotBrowserError::Cdp(format!(
                "click_coords_with_options requires finite coordinates, got ({x}, {y})"
            ));
            self.record_op("click_coords", &label, started, false, Some(err.to_string()));
            return Err(err);
        }
        if options.button == PointerButton::Middle {
            let err = BotBrowserError::PermissionDenied(
                "DevTools method 'Input.dispatchMouseEvent' does not permit middle-click paste."
                    .to_string(),
            );
            self.record_op("click_coords", &label, started, false, Some(err.to_string()));
            return Err(err);
        }
        *self.last_mouse_pos.lock() = (x, y);
        let res = if options.button == PointerButton::Left
            && options.click_count <= 1
            && options.delay_ms == 0
        {
            self.bridge.click_coords(x, y).await.map(|_| ())
        } else {
            self.bridge
                .click_coords_with_options(x, y, options)
                .await
                .map(|_| ())
        };
        if let Err(e) = res {
            self.record_op("click_coords", &label, started, false, Some(e.to_string()));
            return Err(e);
        }
        if let Err(e) = self.enforce_post_action_origin_policy("click_coords").await {
            self.record_op("click_coords", &label, started, false, Some(e.to_string()));
            return Err(e);
        }
        let duration_ms = self.record_op("click_coords", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "click_coords".to_string(),
            duration_ms,
            matched_strategy: Some("coords".to_string()),
            matched_selector: None,
            x: Some(x),
            y: Some(y),
            extracted_text: None,
        })
    }

    async fn mouse_move_steps(
        &self,
        x: f64,
        y: f64,
        steps: u32,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = format!("({x:.1},{y:.1})");
        if !x.is_finite() || !y.is_finite() {
            let err = BotBrowserError::Cdp(format!(
                "mouse_move_steps requires finite coordinates, got ({x}, {y})"
            ));
            self.record_op("mouse_move_steps", &label, started, false, Some(err.to_string()));
            return Err(err);
        }
        let (sx, sy) = *self.last_mouse_pos.lock();
        let n = steps.clamp(1, 64);
        for i in 1..=n {
            let t = (i as f64) / (n as f64);
            let cur_x = sx + (x - sx) * t;
            let cur_y = sy + (y - sy) * t;
            let modifiers = *self.held_modifiers.lock();
            self.dispatch_pointer_event(PointerInputEvent {
                kind: PointerEventKind::Move,
                x: cur_x,
                y: cur_y,
                button: PointerButton::None,
                click_count: 0,
                delta_x: 0.0,
                delta_y: 0.0,
                modifiers,
            })
            .await?;
            *self.last_mouse_pos.lock() = (cur_x, cur_y);
            if i < n && self.backend_kind() != BrowserBackendKind::MockCdp {
                tokio::time::sleep(Duration::from_millis(6)).await;
            }
        }
        let duration_ms = self.record_op("mouse_move_steps", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "mouse_move_steps".to_string(),
            duration_ms,
            matched_strategy: Some("coords".to_string()),
            matched_selector: None,
            x: Some(x),
            y: Some(y),
            extracted_text: None,
        })
    }

    async fn mouse_down(
        &self,
        x: f64,
        y: f64,
        button: PointerButton,
        click_count: u8,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = format!("({x:.1},{y:.1})");
        if !x.is_finite() || !y.is_finite() {
            return Err(BotBrowserError::Cdp(format!(
                "mouse_down requires finite coordinates, got ({x}, {y})"
            )));
        }
        if button == PointerButton::Middle {
            return Err(BotBrowserError::PermissionDenied(
                "DevTools method 'Input.dispatchMouseEvent' does not permit middle-click paste."
                    .to_string(),
            ));
        }
        *self.last_mouse_pos.lock() = (x, y);
        let modifiers = *self.held_modifiers.lock();
        self.dispatch_pointer_event(PointerInputEvent {
            kind: PointerEventKind::Down,
            x,
            y,
            button,
            click_count: click_count.max(1),
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers,
        })
        .await?;
        let duration_ms = self.record_op("mouse_down", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "mouse_down".to_string(),
            duration_ms,
            matched_strategy: Some("coords".to_string()),
            matched_selector: None,
            x: Some(x),
            y: Some(y),
            extracted_text: None,
        })
    }

    async fn mouse_up(
        &self,
        x: f64,
        y: f64,
        button: PointerButton,
        click_count: u8,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = format!("({x:.1},{y:.1})");
        if !x.is_finite() || !y.is_finite() {
            return Err(BotBrowserError::Cdp(format!(
                "mouse_up requires finite coordinates, got ({x}, {y})"
            )));
        }
        if button == PointerButton::Middle {
            return Err(BotBrowserError::PermissionDenied(
                "DevTools method 'Input.dispatchMouseEvent' does not permit middle-click paste."
                    .to_string(),
            ));
        }
        *self.last_mouse_pos.lock() = (x, y);
        let modifiers = *self.held_modifiers.lock();
        self.dispatch_pointer_event(PointerInputEvent {
            kind: PointerEventKind::Up,
            x,
            y,
            button,
            click_count: click_count.max(1),
            delta_x: 0.0,
            delta_y: 0.0,
            modifiers,
        })
        .await?;
        let duration_ms = self.record_op("mouse_up", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "mouse_up".to_string(),
            duration_ms,
            matched_strategy: Some("coords".to_string()),
            matched_selector: None,
            x: Some(x),
            y: Some(y),
            extracted_text: None,
        })
    }

    async fn mouse_wheel_at(
        &self,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = format!("({x:.1},{y:.1}) d=({delta_x:.1},{delta_y:.1})");
        if !x.is_finite() || !y.is_finite() || !delta_x.is_finite() || !delta_y.is_finite() {
            return Err(BotBrowserError::Cdp(format!(
                "mouse_wheel_at requires finite coordinates and deltas, got ({x}, {y}, {delta_x}, {delta_y})"
            )));
        }
        *self.last_mouse_pos.lock() = (x, y);
        let modifiers = *self.held_modifiers.lock();
        self.dispatch_pointer_event(PointerInputEvent {
            kind: PointerEventKind::Wheel,
            x,
            y,
            button: PointerButton::None,
            click_count: 0,
            delta_x,
            delta_y,
            modifiers,
        })
        .await?;
        let duration_ms = self.record_op("mouse_wheel_at", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "mouse_wheel_at".to_string(),
            duration_ms,
            matched_strategy: Some("coords".to_string()),
            matched_selector: None,
            x: Some(x),
            y: Some(y),
            extracted_text: None,
        })
    }

    async fn keyboard_down(&self, key: &str) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let spec = resolve_key_chord(key, 0)?;
        let mod_bit = modifier_bit_for_key_name(&spec.key);
        let active_mods = {
            let mut held = self.held_modifiers.lock();
            *held |= mod_bit;
            *held | spec.modifiers
        };
        let kind = if spec.is_printable && spec.text.is_some() && (active_mods & 6) == 0 {
            KeyEventKind::KeyDown
        } else {
            KeyEventKind::RawKeyDown
        };
        if let Err(err) = self
            .dispatch_key_event(KeyInputEvent {
                kind,
                key: spec.key.clone(),
                code: Some(spec.code.clone()),
                text: if (active_mods & 6) == 0 {
                    spec.text.clone()
                } else {
                    None
                },
                unmodified_text: spec.unmodified_text.clone(),
                windows_virtual_key_code: spec.windows_virtual_key_code,
                native_virtual_key_code: spec.windows_virtual_key_code,
                modifiers: active_mods,
            })
            .await
        {
            *self.held_modifiers.lock() &= !mod_bit;
            self.record_op("keyboard_down", key, started, false, Some(err.to_string()));
            return Err(err);
        }
        let duration_ms = self.record_op("keyboard_down", key, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "keyboard_down".to_string(),
            duration_ms,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn keyboard_up(&self, key: &str) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let spec = resolve_key_chord(key, 0)?;
        let mod_bit = modifier_bit_for_key_name(&spec.key);
        let remaining_mods = {
            let mut held = self.held_modifiers.lock();
            *held &= !mod_bit;
            *held
        };
        if let Err(err) = self
            .dispatch_key_event(KeyInputEvent {
                kind: KeyEventKind::KeyUp,
                key: spec.key.clone(),
                code: Some(spec.code.clone()),
                text: None,
                unmodified_text: None,
                windows_virtual_key_code: spec.windows_virtual_key_code,
                native_virtual_key_code: spec.windows_virtual_key_code,
                modifiers: remaining_mods,
            })
            .await
        {
            self.record_op("keyboard_up", key, started, false, Some(err.to_string()));
            return Err(err);
        }
        let duration_ms = self.record_op("keyboard_up", key, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "keyboard_up".to_string(),
            duration_ms,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn keyboard_type(
        &self,
        text: &str,
        delay_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let delay = Duration::from_millis(delay_ms.min(1_000));
        let mut buf = [0u8; 4];
        for ch in text.chars() {
            let s = ch.encode_utf8(&mut buf);
            if let Err(err) = self.press_key(s).await {
                self.record_op(
                    "keyboard_type",
                    format!("{} chars", text.chars().count()),
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }
        let duration_ms = self.record_op(
            "keyboard_type",
            format!("{} chars", text.chars().count()),
            started,
            true,
            None,
        );
        Ok(ActionOutcome {
            ok: true,
            operation: "keyboard_type".to_string(),
            duration_ms,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn select_options_multi(
        &self,
        locator: &SemanticLocator,
        selections: &[SelectChoice],
    ) -> Result<ActionOutcome, BotBrowserError> {
        if selections.len() == 1 {
            return match &selections[0] {
                SelectChoice::Label(l) => {
                    self.select_option_locator(locator, Some(l.as_str()), None, None)
                        .await
                }
                SelectChoice::Value(v) => {
                    self.select_option_locator(locator, None, Some(v.as_str()), None)
                        .await
                }
                SelectChoice::Index(idx) => {
                    self.select_option_locator(locator, None, None, Some(*idx))
                        .await
                }
            };
        }

        let started = Instant::now();
        let label = locator.display_label();
        let _ = self.check_locator_ref_freshness(locator)?;

        let script = build_select_options_multi_js(locator, selections)?;
        let eval_val = self.eval_js(&script).await?;
        let parsed: Value = if let Some(s) = eval_val.as_str() {
            serde_json::from_str(s).unwrap_or(Value::Null)
        } else {
            eval_val
        };
        let status = parsed
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("not_found");
        match status {
            "selected_multi" => {
                let selected_labels = parsed
                    .get("selected_labels")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                self.enforce_post_action_origin_policy("select_options_multi")
                    .await?;
                let duration_ms =
                    self.record_op("select_options_multi", &label, started, true, None);
                Ok(ActionOutcome {
                    ok: true,
                    operation: "select_options_multi".to_string(),
                    duration_ms,
                    matched_strategy: Some("native_select_multi".to_string()),
                    matched_selector: Some(label),
                    x: None,
                    y: None,
                    extracted_text: Some(selected_labels),
                })
            }
            "not_multiple" => {
                let err = BotBrowserError::Cdp(format!(
                    "cannot select {} options on non-multiple <select> ({label})",
                    selections.len()
                ));
                self.record_op(
                    "select_options_multi",
                    &label,
                    started,
                    false,
                    Some(err.to_string()),
                );
                Err(err)
            }
            "option_not_found" => {
                let avail = parsed
                    .get("available_options")
                    .map(ToString::to_string)
                    .unwrap_or_default();
                let err = BotBrowserError::LocatorNotFound(format!(
                    "one or more requested options not found on <select> ({label}); available_options={avail}"
                ));
                self.record_op(
                    "select_options_multi",
                    &label,
                    started,
                    false,
                    Some(err.to_string()),
                );
                Err(err)
            }
            _ => {
                let err = BotBrowserError::LocatorNotFound(format!(
                    "native <select> not found for select_options_multi ({label}, status={status})"
                ));
                self.record_op(
                    "select_options_multi",
                    &label,
                    started,
                    false,
                    Some(err.to_string()),
                );
                Err(err)
            }
        }
    }

    async fn wait_for_locator_state(
        &self,
        locator: &SemanticLocator,
        state: WaitElementState,
        timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        if state == WaitElementState::Visible {
            return self.wait_for_locator(locator, timeout_ms).await;
        }
        let started = Instant::now();
        let label = locator.display_label();
        if locator.is_empty() {
            let err = BotBrowserError::LocatorNotFound("empty semantic locator".to_string());
            self.record_op(
                "wait_for_locator_state",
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
            let probe = self
                .resolve_locator_internal_with_options(locator, false, false, false, false)
                .await;
            let satisfied = match (&state, probe) {
                (WaitElementState::Attached, Ok(resolved)) => {
                    let duration_ms = self.record_op(
                        "wait_for_locator_state",
                        &label,
                        started,
                        true,
                        Some("state=attached".to_string()),
                    );
                    return Ok(ActionOutcome {
                        ok: true,
                        operation: "wait_for_locator_state".to_string(),
                        duration_ms,
                        matched_strategy: resolved.strategy,
                        matched_selector: resolved.selector,
                        x: resolved.center_x,
                        y: resolved.center_y,
                        extracted_text: None,
                    });
                }
                (WaitElementState::Hidden, Ok(resolved)) => {
                    if resolved.visible == Some(false) {
                        true
                    } else {
                        false
                    }
                }
                (WaitElementState::Hidden, Err(BotBrowserError::LocatorNotFound(_))) => true,
                // Multiple visible matches while waiting for Hidden means still visible -> keep waiting.
                (WaitElementState::Hidden, Err(BotBrowserError::AmbiguousLocator { .. })) => false,
                (WaitElementState::Detached, Ok(_)) => false,
                (WaitElementState::Detached, Err(BotBrowserError::LocatorNotFound(_))) => true,
                (WaitElementState::Detached, Err(BotBrowserError::AmbiguousLocator { .. })) => false,
                (WaitElementState::Attached, Err(BotBrowserError::LocatorNotFound(_))) => false,
                (_, Err(err))
                    if is_transient_navigation_cdp_error(&err)
                        && consecutive_transient_cdp < MAX_CONSECUTIVE_TRANSIENT_CDP_RETRIES =>
                {
                    consecutive_transient_cdp += 1;
                    let now = tokio::time::Instant::now();
                    if deadline.is_some_and(|d| now >= d) {
                        self.record_op(
                            "wait_for_locator_state",
                            &label,
                            started,
                            false,
                            Some(err.to_string()),
                        );
                        return Err(err);
                    }
                    tokio::time::sleep(WAIT_FOR_TRANSIENT_CDP_BACKOFF).await;
                    continue;
                }
                (_, Err(fatal)) => {
                    self.record_op(
                        "wait_for_locator_state",
                        &label,
                        started,
                        false,
                        Some(fatal.to_string()),
                    );
                    return Err(fatal);
                }
                (WaitElementState::Visible, _) => unreachable!(),
            };

            if satisfied {
                let duration_ms = self.record_op(
                    "wait_for_locator_state",
                    &label,
                    started,
                    true,
                    Some(format!("state={state:?}")),
                );
                return Ok(ActionOutcome {
                    ok: true,
                    operation: "wait_for_locator_state".to_string(),
                    duration_ms,
                    matched_strategy: None,
                    matched_selector: None,
                    x: None,
                    y: None,
                    extracted_text: None,
                });
            }

            consecutive_transient_cdp = 0;
            if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                let err = BotBrowserError::SidecarTimeout {
                    method: format!("wait_for_locator_state({state:?}:{label})"),
                    timeout_ms,
                };
                self.record_op(
                    "wait_for_locator_state",
                    &label,
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
            tokio::time::sleep(WAIT_FOR_POLL_INTERVAL).await;
        }
    }

    async fn wait_for_function(
        &self,
        expression: &str,
        timeout_ms: u64,
        polling_ms: u64,
    ) -> Result<ReadOnlyEvalResult, BotBrowserError> {
        let started = Instant::now();
        crate::readonly_eval::validate_readonly_eval_expression(expression)?;
        let deadline = tokio::time::Instant::now()
            .checked_add(Duration::from_millis(timeout_ms.max(1)));
        let poll_interval = Duration::from_millis(polling_ms.clamp(25, 2_000));
        let mut consecutive_transient_cdp: u32 = 0;

        loop {
            match self.evaluate_readonly_isolated(expression).await {
                Ok(res) => {
                    if is_js_value_truthy(&res.value) {
                        self.record_op("wait_for_function", "predicate", started, true, None);
                        return Ok(res);
                    }
                    consecutive_transient_cdp = 0;
                }
                Err(err)
                    if is_transient_navigation_cdp_error(&err)
                        && consecutive_transient_cdp < MAX_CONSECUTIVE_TRANSIENT_CDP_RETRIES =>
                {
                    consecutive_transient_cdp += 1;
                }
                Err(fatal) => {
                    self.record_op(
                        "wait_for_function",
                        "predicate",
                        started,
                        false,
                        Some(fatal.to_string()),
                    );
                    return Err(fatal);
                }
            }

            if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                let err = BotBrowserError::SidecarTimeout {
                    method: "wait_for_function".to_string(),
                    timeout_ms,
                };
                self.record_op(
                    "wait_for_function",
                    "predicate",
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
            tokio::time::sleep(poll_interval).await;
        }
    }

    async fn wait_for_url_match(
        &self,
        pattern: &str,
        timeout_ms: u64,
    ) -> Result<String, BotBrowserError> {
        let started = Instant::now();
        // Pre-validate pattern syntax so invalid regexes fail immediately instead of timing out.
        let _ = url_matches_pattern("", pattern)?;
        let deadline = tokio::time::Instant::now()
            .checked_add(Duration::from_millis(timeout_ms.max(1)));
        let mut last_url = String::new();
        let mut consecutive_transient_cdp: u32 = 0;

        loop {
            match self.current_url().await {
                Ok(url) => {
                    last_url = url.clone();
                    if url_matches_pattern(&url, pattern)? {
                        self.record_op("wait_for_url_match", pattern, started, true, None);
                        return Ok(url);
                    }
                    consecutive_transient_cdp = 0;
                }
                Err(err)
                    if is_transient_navigation_cdp_error(&err)
                        && consecutive_transient_cdp < MAX_CONSECUTIVE_TRANSIENT_CDP_RETRIES =>
                {
                    consecutive_transient_cdp += 1;
                }
                Err(fatal) => {
                    self.record_op(
                        "wait_for_url_match",
                        pattern,
                        started,
                        false,
                        Some(fatal.to_string()),
                    );
                    return Err(fatal);
                }
            }

            if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                let err = BotBrowserError::SidecarTimeout {
                    method: format!(
                        "wait_for_url_match(pattern='{pattern}', last_url='{}')",
                        crate::host_facts::redact_sensitive_url(&last_url)
                    ),
                    timeout_ms,
                };
                self.record_op(
                    "wait_for_url_match",
                    pattern,
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
            tokio::time::sleep(WAIT_FOR_POLL_INTERVAL).await;
        }
    }

    async fn wait_for_file_chooser(
        &self,
        timeout_ms: u64,
    ) -> Result<FileChooserEvent, BotBrowserError> {
        let started = Instant::now();
        let _ = self.intercept_unexpected_file_chooser(true).await;
        let deadline = tokio::time::Instant::now()
            .checked_add(Duration::from_millis(timeout_ms.max(1)));

        loop {
            let events = self.bridge.take_recent_file_choosers();
            if let Some(ev) = events.into_iter().next() {
                if let (Some(bid), Some(sid)) = (ev.backend_node_id, ev.session_id.as_ref()) {
                    let mut map = self.file_chooser_sessions.lock();
                    if map.len() >= 32 {
                        map.clear();
                    }
                    map.insert(bid, sid.clone());
                }
                self.record_op("wait_for_file_chooser", &ev.mode, started, true, None);
                return Ok(ev);
            }
            if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                let err = BotBrowserError::SidecarTimeout {
                    method: "wait_for_file_chooser".to_string(),
                    timeout_ms,
                };
                self.record_op(
                    "wait_for_file_chooser",
                    "file_chooser",
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
            tokio::time::sleep(WAIT_FOR_POLL_INTERVAL).await;
        }
    }

    async fn set_file_chooser_files(
        &self,
        backend_node_id: i64,
        verified_paths: &[PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = format!("backend_node:{backend_node_id}");
        let Some(sandbox) = self.sandbox() else {
            let err = BotBrowserError::Sandbox(
                "refusing set_file_chooser_files: no SessionSandbox is bound to this backend"
                    .to_string(),
            );
            self.record_op(
                "set_file_chooser_files",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        };
        match self.sync_origin_and_cleanup_uploads().await {
            Ok((_, true)) => {
                let err = BotBrowserError::Sandbox(
                    "refusing set_file_chooser_files: cross-origin transition detected; sandbox uploads/ cleared"
                        .to_string(),
                );
                self.record_op(
                    "set_file_chooser_files",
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
                    "refusing set_file_chooser_files: unable to verify authoritative origin ({origin_err})"
                ));
                self.record_op(
                    "set_file_chooser_files",
                    &label,
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
        }
        let canonical_paths = verify_sandboxed_upload_paths(&sandbox, verified_paths)?;
        let session_id = self.file_chooser_sessions.lock().get(&backend_node_id).cloned();
        if let Err(err) = self
            .bridge
            .upload_sandboxed_files_by_backend_node(
                &sandbox,
                backend_node_id,
                &canonical_paths,
                session_id.as_deref(),
            )
            .await
        {
            self.record_op(
                "set_file_chooser_files",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        }
        let duration_ms = self.record_op(
            "set_file_chooser_files",
            &label,
            started,
            true,
            Some(format!("files={}", canonical_paths.len())),
        );
        Ok(ActionOutcome {
            ok: true,
            operation: "set_file_chooser_files".to_string(),
            duration_ms,
            matched_strategy: Some("file_chooser_backend_node".to_string()),
            matched_selector: Some(format!("ax:backend:{backend_node_id}")),
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn wait_for_download(
        &self,
        timeout_ms: u64,
    ) -> Result<SandboxDownloadRecord, BotBrowserError> {
        let started = Instant::now();
        let Some(sandbox) = self.sandbox() else {
            let err = BotBrowserError::Sandbox(
                "wait_for_download requires a bound SessionSandbox".to_string(),
            );
            self.record_op("wait_for_download", "download", started, false, Some(err.to_string()));
            return Err(err);
        };
        if !self.sandbox_download_configured.load(Ordering::Acquire) {
            let _ = self.configure_sandbox_download_dir().await;
        }
        let call_started_ms = Utc::now().timestamp_millis();
        let last_action_ms = self.last_action_started_ms();
        let recent_cutoff_ms = if last_action_ms > 0
            && call_started_ms.saturating_sub(last_action_ms) <= 15_000
        {
            last_action_ms.saturating_sub(500)
        } else {
            call_started_ms.saturating_sub(3_000)
        };
        let baseline_paths: HashSet<PathBuf> = {
            let consumed = self.consumed_download_paths.lock();
            sandbox
                .downloads()
                .into_iter()
                .filter(|rec| {
                    consumed.contains(&rec.sandbox_path)
                        || rec.downloaded_at_ms < recent_cutoff_ms
                })
                .map(|rec| rec.sandbox_path)
                .collect()
        };
        let seen_failed_guids: HashSet<String> = self
            .bridge
            .recent_download_events()
            .into_iter()
            .filter(|ev| matches!(ev.state.as_str(), "canceled" | "failed" | "interrupted"))
            .map(|ev| ev.guid)
            .collect();
        let mut last_progress_bytes: HashMap<String, u64> = HashMap::new();
        let base_timeout = Duration::from_millis(timeout_ms.max(1));
        let now_tok = tokio::time::Instant::now();
        let hard_deadline = now_tok
            + Duration::from_millis(
                timeout_ms
                    .max(1)
                    .saturating_mul(4)
                    .clamp(timeout_ms.max(1), 600_000),
            );
        let mut stall_deadline = now_tok + base_timeout;

        loop {
            // 1. Check `sandbox.downloads()` for newly recorded entries (immediately catches CEF
            //    `isolate_agent_download_to_sandbox` and Chrome CDP post-action ingest!).
            let newly_recorded = {
                let consumed = self.consumed_download_paths.lock();
                sandbox
                    .downloads()
                    .into_iter()
                    .rev()
                    .find(|rec| {
                        !baseline_paths.contains(&rec.sandbox_path)
                            && !consumed.contains(&rec.sandbox_path)
                    })
            };
            if let Some(record) = newly_recorded {
                self.consumed_download_paths
                    .lock()
                    .insert(record.sandbox_path.clone());
                if let Some(facts) = self.host_facts() {
                    facts.record_download(record.clone());
                }
                self.record_op(
                    "wait_for_download",
                    &record.file_name,
                    started,
                    true,
                    None,
                );
                return Ok(record);
            }

            let source_origin = self
                .current_url()
                .await
                .ok()
                .and_then(|u| NormalizedOrigin::parse(&u).ok())
                .map(|o| o.as_str().to_string())
                .or_else(|| sandbox.active_origin());

            let cdp_events = self.bridge.recent_download_events();
            let mut has_in_progress = false;
            let mut progress_advanced = false;
            for ev in &cdp_events {
                if ev.state == "inProgress" {
                    has_in_progress = true;
                    let prev = last_progress_bytes.get(&ev.guid).copied().unwrap_or(0);
                    if ev.received_bytes > prev {
                        last_progress_bytes.insert(ev.guid.clone(), ev.received_bytes);
                        progress_advanced = true;
                    }
                }
            }
            if progress_advanced {
                stall_deadline = (tokio::time::Instant::now() + base_timeout).min(hard_deadline);
            }

            if let Some(failed) = cdp_events.iter().find(|ev| {
                matches!(ev.state.as_str(), "canceled" | "failed" | "interrupted")
                    && !seen_failed_guids.contains(&ev.guid)
            }) {
                let name = if failed.suggested_filename.trim().is_empty() {
                    failed.guid.as_str()
                } else {
                    failed.suggested_filename.as_str()
                };
                let err = BotBrowserError::Cdp(format!(
                    "download '{}' {} (received {} bytes)",
                    name, failed.state, failed.received_bytes
                ));
                self.record_op("wait_for_download", name, started, false, Some(err.to_string()));
                return Err(err);
            }

            // 2. Also ingest any files landed directly in `sandbox.downloads_dir()` (Chrome CDP).
            if !has_in_progress {
                if let Ok(records) = sandbox.ingest_downloads_dir(source_origin.as_deref()) {
                    if let Some(record) = records.into_iter().next() {
                        self.consumed_download_paths
                            .lock()
                            .insert(record.sandbox_path.clone());
                        if let Some(facts) = self.host_facts() {
                            facts.record_download(record.clone());
                        }
                        self.record_op(
                            "wait_for_download",
                            &record.file_name,
                            started,
                            true,
                            None,
                        );
                        return Ok(record);
                    }
                }
            }

            if tokio::time::Instant::now() >= stall_deadline {
                let err = BotBrowserError::SidecarTimeout {
                    method: "wait_for_download".to_string(),
                    timeout_ms,
                };
                self.record_op("wait_for_download", "download", started, false, Some(err.to_string()));
                return Err(err);
            }
            tokio::time::sleep(WAIT_FOR_POLL_INTERVAL).await;
        }
    }

    async fn trigger_browser_download(
        &self,
        url: &str,
        suggested_filename: Option<&str>,
    ) -> Result<(), BotBrowserError> {
        let started = Instant::now();
        let trimmed = url.trim();
        if trimmed.is_empty() {
            let err = BotBrowserError::OriginDenied {
                code: "invalid_scheme_or_credentials".to_string(),
                reason: "trigger_browser_download requires a non-empty URL".to_string(),
            };
            self.record_op("trigger_browser_download", url, started, false, Some(err.to_string()));
            return Err(err);
        }
        if let Some(name) = suggested_filename.map(str::trim).filter(|s| !s.is_empty()) {
            if browser_policy::is_dangerous_download(name, "") {
                let err = BotBrowserError::PermissionDenied(format!(
                    "trigger_browser_download refused dangerous filename '{name}'"
                ));
                self.record_op("trigger_browser_download", name, started, false, Some(err.to_string()));
                return Err(err);
            }
        }
        if !browser_policy::download_url_allowed(trimmed) {
            let err = BotBrowserError::OriginDenied {
                code: "invalid_scheme_or_credentials".to_string(),
                reason: "download URL scheme or credentials are not permitted".to_string(),
            };
            self.record_blocked_if_facts(trimmed, &err);
            self.record_op("trigger_browser_download", trimmed, started, false, Some(err.to_string()));
            return Err(err);
        }
        if is_unsafe_data_download_url(trimmed) {
            let err = BotBrowserError::PermissionDenied(
                "trigger_browser_download refused executable/HTML/script data: URL".to_string(),
            );
            self.record_op("trigger_browser_download", "data:", started, false, Some(err.to_string()));
            return Err(err);
        }

        if self.sandbox().is_some() && !self.sandbox_download_configured.load(Ordering::Acquire) {
            let _ = self.configure_sandbox_download_dir().await;
        }
        self.mark_action_started();

        let lower = trimmed.to_ascii_lowercase();
        let target_url = if lower.starts_with("blob:") {
            let inner = &trimmed[5..];
            if !inner.to_ascii_lowercase().starts_with("null/") {
                let mut cached_src = None;
                if let Err(err) = self
                    .validate_download_or_fetch_url(inner, &mut cached_src)
                    .await
                {
                    self.record_blocked_if_facts(inner, &err);
                    self.record_op(
                        "trigger_browser_download",
                        trimmed,
                        started,
                        false,
                        Some(err.to_string()),
                    );
                    return Err(err);
                }
            }
            trimmed.to_string()
        } else if lower.starts_with("data:") {
            trimmed.to_string()
        } else {
            let mut cached_src = None;
            let (canon, _) = match self
                .validate_download_or_fetch_url(trimmed, &mut cached_src)
                .await
            {
                Ok(pair) => pair,
                Err(err) => {
                    self.record_blocked_if_facts(trimmed, &err);
                    self.record_op(
                        "trigger_browser_download",
                        trimmed,
                        started,
                        false,
                        Some(err.to_string()),
                    );
                    return Err(err);
                }
            };
            if canon.eq_ignore_ascii_case("about:blank") {
                let err = BotBrowserError::OriginDenied {
                    code: "invalid_scheme_or_credentials".to_string(),
                    reason: "trigger_browser_download cannot download about:blank".to_string(),
                };
                self.record_op("trigger_browser_download", trimmed, started, false, Some(err.to_string()));
                return Err(err);
            }
            if self.bridge.transport().is_real_browser_transport() {
                let policy_opt = self.origin_policy();
                if let Err(err) = validate_navigation_dns_ips_with_offline_opt_in(
                    &canon,
                    policy_opt.as_ref(),
                    self.effective_allow_offline_dns(),
                )
                .await
                {
                    self.record_blocked_if_facts(&canon, &err);
                    self.record_op(
                        "trigger_browser_download",
                        &canon,
                        started,
                        false,
                        Some(err.to_string()),
                    );
                    return Err(err);
                }
            }
            canon
        };

        let script = build_in_page_download_trigger_js(&target_url, suggested_filename)?;
        let eval_res = self
            .bridge
            .send_guarded_command(
                "Runtime.evaluate",
                json!({
                    "expression": script,
                    "returnByValue": true
                }),
            )
            .await;
        match eval_res {
            Ok(val) => {
                check_eval_exception(&val, "trigger_browser_download")?;
                self.record_op("trigger_browser_download", &target_url, started, true, None);
                Ok(())
            }
            Err(err) => {
                self.record_op(
                    "trigger_browser_download",
                    &target_url,
                    started,
                    false,
                    Some(err.to_string()),
                );
                Err(err)
            }
        }
    }

    async fn wait_for_popup(&self, timeout_ms: u64) -> Result<PopupEvent, BotBrowserError> {
        let started = Instant::now();
        let deadline = tokio::time::Instant::now()
            .checked_add(Duration::from_millis(timeout_ms.max(1)));
        loop {
            if let Some(popup) = self.bridge.take_recent_popups().into_iter().next() {
                self.record_op("wait_for_popup", &popup.target_id, started, true, None);
                return Ok(popup);
            }
            if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                let err = BotBrowserError::SidecarTimeout {
                    method: "wait_for_popup".to_string(),
                    timeout_ms,
                };
                self.record_op("wait_for_popup", "popup", started, false, Some(err.to_string()));
                return Err(err);
            }
            tokio::time::sleep(WAIT_FOR_POLL_INTERVAL).await;
        }
    }

    async fn import_local_storage(
        &self,
        storage: &LocalStorageMap,
    ) -> Result<usize, BotBrowserError> {
        const MAX_IMPORT_KEYS: usize = 512;
        const MAX_IMPORT_BYTES: usize = 2 * 1024 * 1024;
        let started = Instant::now();
        let cur_url = self.current_url().await?;
        let cur_origin = NormalizedOrigin::parse(&cur_url).map_err(|e| {
            BotBrowserError::InvalidOrigin(format!(
                "cannot import localStorage on non-HTTP(S) page '{cur_url}': {e}"
            ))
        })?;

        let mut matching_entries: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        let mut total_bytes = 0usize;
        for (raw_origin, entries) in storage {
            let Ok(norm) = NormalizedOrigin::parse(raw_origin) else {
                continue;
            };
            if norm != cur_origin {
                continue;
            }
            for (k, v) in entries {
                if matching_entries.len() >= MAX_IMPORT_KEYS {
                    break;
                }
                total_bytes = total_bytes.saturating_add(k.len()).saturating_add(v.len());
                if total_bytes > MAX_IMPORT_BYTES {
                    break;
                }
                matching_entries.insert(k.clone(), v.clone());
            }
        }

        if matching_entries.is_empty() {
            self.record_op("import_local_storage", cur_origin.as_str(), started, true, None);
            return Ok(0);
        }

        let entries_json = serde_json::to_string(&matching_entries)
            .map_err(|e| BotBrowserError::Cdp(format!("failed serializing localStorage: {e}")))?
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        let script = format!(
            r#"(() => {{
  const entries = {entries_json};
  let count = 0;
  for (const [k, v] of Object.entries(entries)) {{
    window.localStorage.setItem(k, String(v));
    count++;
  }}
  return count;
}})()"#
        );
        let val = self.eval_js(&script).await?;
        let count = val
            .as_u64()
            .map(|n| n as usize)
            .unwrap_or(matching_entries.len());
        self.record_op(
            "import_local_storage",
            cur_origin.as_str(),
            started,
            true,
            Some(format!("keys={count}")),
        );
        Ok(count)
    }

    async fn export_local_storage(&self) -> Result<LocalStorageMap, BotBrowserError> {
        let started = Instant::now();
        let cur_url = self.current_url().await?;
        let cur_origin = NormalizedOrigin::parse(&cur_url).map_err(|e| {
            BotBrowserError::InvalidOrigin(format!(
                "cannot export localStorage on non-HTTP(S) page '{cur_url}': {e}"
            ))
        })?;

        let script = r#"(() => {
  const out = {};
  let totalBytes = 0;
  const maxKeys = 512;
  const maxBytes = 2 * 1024 * 1024;
  const len = Math.min(window.localStorage.length || 0, maxKeys);
  for (let i = 0; i < len; i++) {
    const k = window.localStorage.key(i);
    if (k === null) continue;
    const v = window.localStorage.getItem(k);
    if (v === null) continue;
    totalBytes += k.length + v.length;
    if (totalBytes > maxBytes) break;
    out[k] = v;
  }
  return out;
})()"#;
        let val = self.eval_js(script).await?;
        let mut entries = std::collections::BTreeMap::new();
        if let Some(obj) = val.as_object() {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    entries.insert(k.clone(), s.to_string());
                }
            }
        }
        let mut out = LocalStorageMap::new();
        if !entries.is_empty() {
            out.insert(cur_origin.as_str().to_string(), entries);
        }
        self.record_op("export_local_storage", cur_origin.as_str(), started, true, None);
        Ok(out)
    }

    async fn drop_sandboxed_files(
        &self,
        locator: &SemanticLocator,
        verified_paths: &[PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        let started = Instant::now();
        let label = locator.display_label();
        let Some(sandbox) = self.sandbox() else {
            let err = BotBrowserError::Sandbox(
                "refusing drop_sandboxed_files: no SessionSandbox is bound to this backend"
                    .to_string(),
            );
            self.record_op(
                "drop_sandboxed_files",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        };
        match self.sync_origin_and_cleanup_uploads().await {
            Ok((_, true)) => {
                let err = BotBrowserError::Sandbox(
                    "refusing drop_sandboxed_files: cross-origin transition detected; sandbox uploads/ cleared"
                        .to_string(),
                );
                self.record_op(
                    "drop_sandboxed_files",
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
                    "refusing drop_sandboxed_files: unable to verify authoritative origin ({origin_err})"
                ));
                self.record_op(
                    "drop_sandboxed_files",
                    &label,
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            }
        }

        let canonical_paths = verify_sandboxed_upload_paths(&sandbox, verified_paths)?;
        let resolved = self.resolve_locator_internal(locator, true, false).await?;
        let (Some(cx), Some(cy)) = (resolved.center_x, resolved.center_y) else {
            let err = BotBrowserError::LocatorNotFound(format!(
                "drop target has no visible coordinates ({label})"
            ));
            self.record_op(
                "drop_sandboxed_files",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        };
        if let Err(err) = self
            .bridge
            .host_drop_files_sandboxed(&sandbox, cx, cy, &canonical_paths)
            .await
        {
            self.record_op(
                "drop_sandboxed_files",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        }
        let duration_ms = self.record_op(
            "drop_sandboxed_files",
            &label,
            started,
            true,
            Some(format!("files={}", canonical_paths.len())),
        );
        Ok(ActionOutcome {
            ok: true,
            operation: "drop_sandboxed_files".to_string(),
            duration_ms,
            matched_strategy: resolved.strategy,
            matched_selector: resolved.selector,
            x: Some(cx),
            y: Some(cy),
            extracted_text: None,
        })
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

const MOVE_CARET_TO_END_FOCUSED_JS: &str = r####"(() => {
  let el = window.__fabushiLastResolved || document.activeElement;
  if (!el || !el.isConnected) return false;
  try { el.focus(); } catch (_) {}
  const tag = String(el.tagName || "").toLowerCase();
  if ((tag === "input" || tag === "textarea") && typeof el.setSelectionRange === "function") {
    try {
      const len = typeof el.value === "string" ? el.value.length : 0;
      el.setSelectionRange(len, len);
      return true;
    } catch (_) {}
  }
  if (el.isContentEditable) {
    try {
      const doc = el.ownerDocument || document;
      const win = doc.defaultView || window;
      const sel = win.getSelection && win.getSelection();
      if (sel) {
        const range = doc.createRange();
        range.selectNodeContents(el);
        range.collapse(false);
        sel.removeAllRanges();
        sel.addRange(range);
        return true;
      }
    } catch (_) {}
  }
  return false;
})()"####;

fn build_set_html5_input_value_js(value: &str) -> Result<String, BotBrowserError> {
    let val_json = serde_json::to_string(value)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing HTML5 input value: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    Ok(format!(
        r####"(() => {{
  const el = window.__fabushiLastResolved;
  if (!el || !el.isConnected) return false;
  const tp = String((el.getAttribute && el.getAttribute("type")) || el.type || "").toLowerCase();
  if (tp === "password") return false;
  const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
  const desc = win.HTMLInputElement && Object.getOwnPropertyDescriptor(win.HTMLInputElement.prototype, "value");
  const nextVal = {val_json};
  if (desc && typeof desc.set === "function") {{
    desc.set.call(el, nextVal);
  }} else {{
    el.value = nextVal;
  }}
  el.dispatchEvent(new Event("input", {{ bubbles: true, composed: true }}));
  el.dispatchEvent(new Event("change", {{ bubbles: true, composed: true }}));
  return true;
}})()"####
    ))
}

fn build_select_options_multi_js(
    locator: &SemanticLocator,
    selections: &[SelectChoice],
) -> Result<String, BotBrowserError> {
    let loc_json = serde_json::to_string(locator)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing locator: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let choices: Vec<Value> = selections
        .iter()
        .map(|choice| match choice {
            SelectChoice::Value(v) => json!({ "kind": "value", "value": v }),
            SelectChoice::Label(l) => json!({ "kind": "label", "label": l }),
            SelectChoice::Index(i) => json!({ "kind": "index", "index": i }),
        })
        .collect();
    let choices_json = serde_json::to_string(&choices)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing select choices: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    const BODY: &str = r####"
  function deepQueryAll(sel) {
    const out = [];
    const queue = [document];
    let guard = 0;
    while (queue.length > 0 && guard < 48) {
      guard++;
      const root = queue.shift();
      try { for (const el of root.querySelectorAll(sel)) out.push(el); } catch (_) {}
      try {
        for (const n of root.querySelectorAll("*")) {
          if (n.shadowRoot) queue.push(n.shadowRoot);
          if (String(n.tagName || "").toLowerCase() === "iframe") {
            try { if (n.contentDocument) queue.push(n.contentDocument); } catch (_) {}
          }
        }
      } catch (_) {}
    }
    return out;
  }
  function parseRefId(raw) {
    const base = String(raw || "").split("@rev=")[0].trim().replace(/^@/, "");
    if (/^el_\d+$/.test(base)) return base;
    const m = /^e(\d+)$/i.exec(base);
    if (m) return "el_" + m[1];
    return base;
  }
  let target = null;
  if (loc.ref_id && window.__fabushiSnapshot && window.__fabushiSnapshot.refs) {
    const e = window.__fabushiSnapshot.refs.get(String(loc.ref_id)) || window.__fabushiSnapshot.refs.get(parseRefId(loc.ref_id));
    if (e && e.el && e.el.isConnected) target = e.el;
  }
  if (!target && loc.css_selector) {
    const baseCss = String(loc.css_selector).split(">>")[0].trim();
    const list = deepQueryAll(baseCss);
    if (list.length > 0) target = list[0];
  }
  if (!target && loc.test_id) {
    const list = deepQueryAll('[data-testid="' + String(loc.test_id).replace(/\\/g, "\\\\").replace(/"/g, '\\"') + '"]');
    if (list.length > 0) target = list[0];
  }
  if (!target && loc.name_attr) {
    const list = deepQueryAll('select[name="' + String(loc.name_attr).replace(/\\/g, "\\\\").replace(/"/g, '\\"') + '"]');
    if (list.length > 0) target = list[0];
  }
  if (!target) return JSON.stringify({ status: "not_found" });
  if (String(target.tagName || "").toUpperCase() !== "SELECT") {
    const nested = target.querySelector && target.querySelector("select");
    if (nested) target = nested;
    else return JSON.stringify({ status: "not_select" });
  }
  const opts = Array.from(target.options || []);
  if (choices.length > 1 && !target.multiple) {
    return JSON.stringify({ status: "not_multiple" });
  }
  const avail = opts.map((o) => String(o.textContent || o.label || o.value || "").trim());
  const matchedIndices = new Set();
  for (const ch of choices) {
    let foundIdx = -1;
    if (ch.kind === "index") {
      if (ch.index >= 0 && ch.index < opts.length) foundIdx = ch.index;
    } else if (ch.kind === "value") {
      foundIdx = opts.findIndex((o) => String(o.value) === String(ch.value));
    } else if (ch.kind === "label") {
      const want = String(ch.label || "").trim().toLowerCase();
      foundIdx = opts.findIndex((o) => String(o.textContent || o.label || "").replace(/\s+/g, " ").trim().toLowerCase() === want);
      if (foundIdx < 0) {
        foundIdx = opts.findIndex((o) => String(o.textContent || o.label || "").replace(/\s+/g, " ").trim().toLowerCase().includes(want));
      }
    }
    if (foundIdx < 0) {
      return JSON.stringify({ status: "option_not_found", available_options: avail });
    }
    matchedIndices.add(foundIdx);
  }
  for (let i = 0; i < opts.length; i++) {
    opts[i].selected = matchedIndices.has(i);
  }
  if (matchedIndices.size === 0) {
    target.selectedIndex = -1;
  }
  target.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
  target.dispatchEvent(new Event("change", { bubbles: true, composed: true }));
  const selectedLabels = opts.filter((o) => o.selected).map((o) => String(o.textContent || o.label || o.value || "").trim());
  return JSON.stringify({ status: "selected_multi", selected_labels: selectedLabels });
})()"####;
    Ok(format!(
        "(() => {{\n  const loc = {loc_json};\n  const choices = {choices_json};\n{BODY}"
    ))
}

fn is_js_value_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn modifier_bit_for_key_name(key: &str) -> u8 {
    match key {
        "Alt" => 1,
        "Control" => 2,
        "Meta" => 4,
        "Shift" => 8,
        _ => 0,
    }
}

#[derive(Deserialize)]
struct TrustedClickProbeResult {
    #[serde(default)]
    seen: bool,
}

#[derive(Deserialize)]
struct ScrollableAncestorRequest {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    needs_scroll: bool,
    #[serde(default)]
    x: f64,
    #[serde(default)]
    y: f64,
    #[serde(default)]
    delta_x: f64,
    #[serde(default)]
    delta_y: f64,
    #[serde(default)]
    selector: Option<String>,
}

#[derive(Deserialize)]
struct SyntheticPasteResult {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    needs_insert_text: bool,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct RawPageFetchPayload {
    #[serde(default)]
    status: u16,
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    url: String,
    #[serde(default)]
    content_type: Option<String>,
    #[serde(default)]
    headers: HashMap<String, String>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct ResolvedLocatorPayload {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    stale_ref: bool,
    #[serde(default)]
    expected_rev: Option<u64>,
    #[serde(default)]
    current_rev: Option<u64>,
    #[serde(default)]
    ambiguous: bool,
    #[serde(default)]
    match_count: usize,
    #[serde(default)]
    samples: Vec<String>,
    #[serde(default)]
    visible: Option<bool>,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    readonly: bool,
    #[serde(default)]
    strategy: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    input_type: Option<String>,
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
    obstructed_by: Option<String>,
    #[serde(default)]
    current_value: Option<String>,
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
    build_resolve_locator_js_with_options(locator, scroll_into_view, focus, focus, false)
}

pub(crate) fn build_resolve_locator_js_with_options(
    locator: &SemanticLocator,
    scroll_into_view: bool,
    focus: bool,
    prefer_editable: bool,
    require_visible: bool,
) -> Result<String, BotBrowserError> {
    let loc_json = serde_json::to_string(locator)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing SemanticLocator: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let scroll_flag = if scroll_into_view { "true" } else { "false" };
    let focus_flag = if focus { "true" } else { "false" };
    let prefer_editable_flag = if prefer_editable { "true" } else { "false" };
    let require_visible_flag = if require_visible { "true" } else { "false" };

    const BODY: &str = r####"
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
    const w = Number(r.width || 0);
    const h = Number(r.height || 0);
    if (w <= 0 || h <= 0) return false;
    const cx = x + w / 2;
    const cy = y + h / 2;
    if (cx >= 0 && cx <= vw && cy >= 0 && cy <= vh) return true;
    const visW = Math.max(0, Math.min(x + w, vw) - Math.max(x, 0));
    const visH = Math.max(0, Math.min(y + h, vh) - Math.max(y, 0));
    return visW >= Math.min(w * 0.5, 24) && visH >= Math.min(h * 0.5, 24);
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
      let padX = Number(frameEl.clientLeft || 0);
      let padY = Number(frameEl.clientTop || 0);
      try {
        const fwin = (frameEl.ownerDocument && frameEl.ownerDocument.defaultView) || window;
        const fst = fwin && fwin.getComputedStyle ? fwin.getComputedStyle(frameEl) : null;
        if (fst) {
          padX += parseFloat(fst.paddingLeft || "0") || 0;
          padY += parseFloat(fst.paddingTop || "0") || 0;
        }
      } catch (_) {}
      ox += Number(fr.x || 0) + padX;
      oy += Number(fr.y || 0) + padY;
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
      return '[data-testid="' + String(tid).replace(/\\/g, "\\\\").replace(/"/g, '\\"') + '"]';
    }
    const nm = el.getAttribute("name");
    const tag = (el.tagName || "div").toLowerCase();
    if (nm) {
      return tag + '[name="' + String(nm).replace(/\\/g, "\\\\").replace(/"/g, '\\"') + '"]';
    }
    if (tag === "input") {
      const tp = String(el.getAttribute("type") || el.type || "").trim().toLowerCase();
      if (tp === "file") {
        const doc = el.ownerDocument || document;
        try {
          const allFiles = Array.from(doc.querySelectorAll('input[type="file"]'));
          if (allFiles.length === 1 && allFiles[0] === el) {
            return 'input[type="file"]';
          }
        } catch (_) {}
      }
    }
    const parts = [];
    let cur = el;
    let depth = 0;
    while (cur && cur.nodeType === 1 && depth < 5) {
      const ctag = String(cur.tagName || "div").toLowerCase();
      if (cur.id) {
        try { parts.unshift("#" + CSS.escape(cur.id)); } catch (_) { parts.unshift("#" + cur.id); }
        break;
      }
      let seg = ctag;
      if (ctag === "input" && cur === el) {
        const tp = String(cur.getAttribute("type") || cur.type || "").trim().toLowerCase();
        if (tp) seg += '[type="' + tp.replace(/"/g, '\\"') + '"]';
      }
      if (cur.parentElement) {
        const siblings = Array.from(cur.parentElement.children).filter(
          (ch) => String(ch.tagName || "").toLowerCase() === ctag
        );
        if (siblings.length > 1) {
          const idx = siblings.indexOf(cur);
          if (idx >= 0) seg += ":nth-of-type(" + (idx + 1) + ")";
        }
      }
      parts.unshift(seg);
      cur = cur.parentElement;
      depth++;
    }
    return parts.length > 0 ? parts.join(" > ") : tag;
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

  function parseRefIdAndRev(raw) {
    const str = String(raw || "").trim();
    const parts = str.split("@rev=");
    const base = parts[0].trim().replace(/^@/, "");
    let norm = base;
    if (/^el_\d+$/.test(base)) norm = base;
    else {
      const m = /^e(\d+)$/i.exec(base);
      if (m) norm = "el_" + m[1];
      else if (/^\d+$/.test(base)) norm = "el_" + base;
    }
    const rev = parts.length > 1 ? Number(parts[1]) : null;
    return { id: norm, expectedRev: (Number.isFinite(rev) && rev > 0) ? rev : null };
  }

  function parseNthSuffix(raw) {
    const s = String(raw || "").trim();
    const m = /^(.*?)\s*>>\s*nth\s*=\s*(-?\d+)\s*$/i.exec(s);
    if (m) {
      return { base: m[1].trim(), nth: parseInt(m[2], 10) };
    }
    return { base: s, nth: null };
  }

  function describeCandidate(el) {
    if (!el || el.nodeType !== 1) return "<unknown>";
    const tag = String(el.tagName || "div").toLowerCase();
    const idPart = el.id ? ("#" + el.id) : "";
    const txt = elementText(el).slice(0, 48);
    return txt ? ("<" + tag + idPart + ">" + txt + "</" + tag + ">") : ("<" + tag + idPart + ">");
  }

  function selectStrictOrNth(cands, nth, anchorLower) {
    if (!cands || cands.length === 0) return { el: null, ambiguous: false, count: 0, samples: [] };
    // Deduplicate preserving DOM order.
    const uniq = [];
    const seenSet = new Set();
    for (const el of cands) {
      if (el && !seenSet.has(el)) {
        seenSet.add(el);
        uniq.push(el);
      }
    }
    if (uniq.length === 0) return { el: null, ambiguous: false, count: 0, samples: [] };
    if (nth !== null && Number.isFinite(nth)) {
      const idx = nth < 0 ? (uniq.length + nth) : nth;
      if (idx < 0 || idx >= uniq.length) return { el: null, ambiguous: false, count: 0, samples: [] };
      return { el: uniq[idx], ambiguous: false, count: 1, samples: [] };
    }
    const vis = uniq.filter(isVisible);
    let pool = vis.length > 0 ? vis : uniq;
    if (pool.length > 1) {
      const overlayCands = pool.filter(isInActiveOverlay);
      if (overlayCands.length > 0 && overlayCands.length < pool.length) {
        pool = overlayCands;
      }
    }
    if (pool.length > 1 && anchorLower) {
      const exactPool = pool.filter(el => elementText(el).toLowerCase() === anchorLower);
      if (exactPool.length === 1) {
        pool = exactPool;
      }
    }
    if (pool.length > 1) {
      return {
        el: null,
        ambiguous: true,
        count: pool.length,
        samples: pool.slice(0, 5).map(describeCandidate)
      };
    }
    return { el: pool[0] || pickPreferred(uniq, anchorLower), ambiguous: false, count: 1, samples: [] };
  }

  function deepXPathAll(xpathExpr) {
    const out = [];
    const docs = [document];
    for (const r of getDeepRoots()) {
      if (r && r.nodeType === 9 && !docs.includes(r)) docs.push(r);
    }
    for (const doc of docs) {
      try {
        if (typeof doc.evaluate !== "function" || typeof XPathResult === "undefined") continue;
        const snap = doc.evaluate(xpathExpr, doc, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
        const cap = Math.min(snap.snapshotLength || 0, 128);
        for (let i = 0; i < cap; i++) {
          const item = snap.snapshotItem(i);
          if (item && item.nodeType === 1) out.push(item);
        }
      } catch (_) {}
    }
    return out;
  }

  function unquoteArg(raw) {
    const t = String(raw || "").trim();
    if (t.length >= 2 && ((t[0] === '"' && t[t.length - 1] === '"') || (t[0] === "'" && t[t.length - 1] === "'"))) {
      try {
        if (t[0] === '"') return JSON.parse(t);
      } catch (_) {}
      return t.slice(1, -1).replace(/\\(.)/g, "$1");
    }
    return t;
  }

  function queryExtendedCss(rawSelector) {
    const parsed = parseNthSuffix(rawSelector);
    const expr = parsed.base;
    const nth = parsed.nth;

    // 1. XPath selector (`xpath=...` or `xpath:...`)
    if (/^xpath[=:]/i.test(expr)) {
      const xp = expr.replace(/^xpath[=:]/i, "").trim();
      return { cands: deepXPathAll(xp), nth, strat: "xpath", anchorLower: null };
    }

    // 2. Role selector with exact `[name="..."]` or substring `[name*="..."]`
    const roleMatch = /^role:([a-z0-9_-]+)(?:\[name(\*)?=(.+)\])?$/i.exec(expr);
    if (roleMatch) {
      const roleWant = roleMatch[1].toLowerCase();
      const isSubstr = roleMatch[2] === "*";
      const hasName = roleMatch[3] !== undefined;
      const targeted = deepQueryAll('a, button, input, select, textarea, summary, h1, h2, h3, h4, h5, h6, [role], [contenteditable]:not([contenteditable="false"])');
      const roleCands = targeted.filter(el => implicitRole(el) === roleWant);
      if (!hasName) {
        return { cands: roleCands, nth, strat: "role", anchorLower: null };
      }
      const wantName = unquoteArg(roleMatch[3]).replace(/\s+/g, " ").trim().toLowerCase();
      const matchedRole = isSubstr
        ? roleCands.filter(el => elementText(el).toLowerCase().includes(wantName))
        : roleCands.filter(el => elementText(el).toLowerCase() === wantName);
      return {
        cands: matchedRole,
        nth,
        strat: isSubstr ? "role_name_substring" : "role_and_text",
        anchorLower: isSubstr ? null : wantName
      };
    }

    // 3. `:has-text("...")` pseudo-selector
    const hasTextMatch = /^(.*?):has-text\((.+)\)\s*$/i.exec(expr);
    if (hasTextMatch) {
      const baseSel = hasTextMatch[1].trim();
      const needle = unquoteArg(hasTextMatch[2]).replace(/\s+/g, " ").trim().toLowerCase();
      const pool = baseSel ? deepQueryAll(baseSel) : getAllEls();
      const filtered = pool.filter(el => {
        const tag = String(el.tagName || "").toLowerCase();
        if (tag === "html" || tag === "body" || tag === "script" || tag === "style") return false;
        return elementText(el).toLowerCase().includes(needle);
      });
      const leaves = baseSel ? filtered : filterLeafElements(filtered);
      return { cands: leaves.length > 0 ? leaves : filtered, nth, strat: "has_text", anchorLower: null };
    }

    // 4. `:text-is("...")` exact case-sensitive pseudo-selector
    const textIsMatch = /^(.*?):text-is\((.+)\)\s*$/i.exec(expr);
    if (textIsMatch) {
      const baseSel = textIsMatch[1].trim();
      const needle = unquoteArg(textIsMatch[2]).replace(/\s+/g, " ").trim();
      const pool = baseSel ? deepQueryAll(baseSel) : getAllEls();
      const filtered = pool.filter(el => {
        const tag = String(el.tagName || "").toLowerCase();
        if (tag === "html" || tag === "body" || tag === "script" || tag === "style") return false;
        return elementText(el) === needle;
      });
      const leaves = baseSel ? filtered : filterLeafElements(filtered);
      return { cands: leaves.length > 0 ? leaves : filtered, nth, strat: "text_is", anchorLower: null };
    }

    // 5. Standard CSS selector (with optional `>> nth=N`)
    return { cands: deepQueryAll(expr), nth, strat: "css_selector", anchorLower: null };
  }

  let matched = null;
  let strategy = null;

  // 0. Direct O(1) ref_id lookup from latest snapshot (supports el_1, e1, @e1, @el_1, el_1@rev=2)
  if (loc.ref_id && window.__fabushiSnapshot && window.__fabushiSnapshot.refs) {
    const parsedRef = parseRefIdAndRev(loc.ref_id);
    const curRev = Number(window.__fabushiSnapshot.rev || 0);
    if (parsedRef.expectedRev !== null && curRev > 0 && parsedRef.expectedRev !== curRev) {
      return JSON.stringify({
        found: false,
        stale_ref: true,
        expected_rev: parsedRef.expectedRev,
        current_rev: curRev
      });
    }
    const refs = window.__fabushiSnapshot.refs;
    const entry = refs.get(String(loc.ref_id)) || refs.get(parsedRef.id);
    if (entry && entry.el && entry.el.isConnected) {
      matched = entry.el;
      strategy = "ref_id";
    } else if (entry && entry.el && !entry.el.isConnected) {
      return JSON.stringify({
        found: false,
        stale_ref: true,
        expected_rev: parsedRef.expectedRev || curRev,
        current_rev: curRev
      });
    }
  }

  function applyPick(res, stratName) {
    if (res.ambiguous) {
      return JSON.stringify({
        found: false,
        ambiguous: true,
        match_count: res.count,
        samples: res.samples
      });
    }
    if (res.el) {
      matched = res.el;
      strategy = stratName;
    }
    return null;
  }

  if (!matched && loc.test_id) {
    const p = parseNthSuffix(loc.test_id);
    let cands = deepQueryAll('[data-testid="' + escapeAttrVal(p.base) + '"]');
    if (cands.length === 0) {
      cands = getAllEls().filter(el => el.getAttribute && el.getAttribute("data-testid") === p.base);
    }
    const amb = applyPick(selectStrictOrNth(cands, p.nth, null), "test_id");
    if (amb) return amb;
  }

  if (!matched && loc.aria_label) {
    const p = parseNthSuffix(loc.aria_label);
    const roleWant = loc.role ? parseNthSuffix(loc.role).base.toLowerCase() : null;
    let cands = deepQueryAll('[aria-label="' + escapeAttrVal(p.base) + '"]');
    if (cands.length === 0) {
      const wantLower = p.base.toLowerCase();
      cands = getAllEls().filter(el => {
        const al = el.getAttribute && el.getAttribute("aria-label");
        return al && String(al).trim().toLowerCase() === wantLower;
      });
    }
    if (roleWant) {
      const roleFiltered = cands.filter(el => implicitRole(el) === roleWant);
      if (roleFiltered.length > 0) cands = roleFiltered;
    }
    const amb = applyPick(selectStrictOrNth(cands, p.nth, null), "aria_label");
    if (amb) return amb;
  }

  if (!matched && loc.name_attr) {
    const p = parseNthSuffix(loc.name_attr);
    let cands = deepQueryAll('[name="' + escapeAttrVal(p.base) + '"]');
    if (cands.length === 0) {
      cands = getAllEls().filter(el => el.getAttribute && el.getAttribute("name") === p.base);
    }
    const amb = applyPick(selectStrictOrNth(cands, p.nth, null), "name_attr");
    if (amb) return amb;
  }

  if (!matched && loc.role && loc.text_anchor) {
    const roleWant = parseNthSuffix(loc.role).base.toLowerCase();
    const tp = parseNthSuffix(loc.text_anchor);
    const anchor = tp.base.replace(/\s+/g, " ").trim().toLowerCase();
    const targeted = deepQueryAll('a, button, input, select, textarea, summary, h1, h2, h3, h4, h5, h6, [role], [contenteditable]:not([contenteditable="false"])');
    const roleCands = targeted.filter(el => implicitRole(el) === roleWant);
    const exact = roleCands.filter(el => elementText(el).toLowerCase() === anchor);
    const partial = exact.length > 0 ? exact : roleCands.filter(el => elementText(el).toLowerCase().includes(anchor));
    const amb = applyPick(selectStrictOrNth(partial, tp.nth, anchor), "role_and_text");
    if (amb) return amb;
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
    const tp = parseNthSuffix(loc.text_anchor);
    const anchor = tp.base.replace(/\s+/g, " ").trim().toLowerCase();
    const rawInteractive = deepQueryAll('a, button, input, select, textarea, summary, [role], label, [tabindex]:not([tabindex="-1"]), [aria-haspopup], [contenteditable]:not([contenteditable="false"])');
    const interactive = rawInteractive.filter(isActionableInteractive);
    const iExact = interactive.filter(el => elementText(el).toLowerCase() === anchor);
    const iPart = iExact.length > 0 ? iExact : interactive.filter(el => elementText(el).toLowerCase().includes(anchor));
    const leafInteractive = filterLeafElements(iPart);
    const primary = leafInteractive.length > 0 ? leafInteractive : iPart;
    if (primary.length > 0) {
      const amb = applyPick(selectStrictOrNth(primary, tp.nth, anchor), "text_anchor");
      if (amb) return amb;
    } else {
      const leafCands = getAllEls().filter(el => {
        const tag = String(el.tagName || "").toLowerCase();
        if (tag === "html" || tag === "body" || tag === "script" || tag === "style" || tag === "svg") return false;
        const r = String(el.getAttribute("role") || "").toLowerCase();
        if (r && CONTAINER_ROLES.has(r)) return false;
        return elementText(el).toLowerCase().includes(anchor);
      });
      const deepest = filterLeafElements(leafCands);
      const pool = (deepest.length > 0 ? deepest : leafCands).slice(0, 64);
      const amb = applyPick(selectStrictOrNth(pool, tp.nth, anchor), "text_anchor");
      if (amb) return amb;
    }
  }

  if (!matched && loc.css_selector) {
    const ext = queryExtendedCss(loc.css_selector);
    const amb = applyPick(selectStrictOrNth(ext.cands, ext.nth, ext.anchorLower), ext.strat);
    if (amb) return amb;
  }

  if (!matched && loc.role) {
    const rp = parseNthSuffix(loc.role);
    const roleWant = rp.base.toLowerCase();
    const targeted = deepQueryAll('a, button, input, select, textarea, summary, h1, h2, h3, h4, h5, h6, [role], [contenteditable]:not([contenteditable="false"])');
    const cands = targeted.filter(el => implicitRole(el) === roleWant);
    const amb = applyPick(selectStrictOrNth(cands, rp.nth, null), "role");
    if (amb) return amb;
  }

  if (!matched) {
    return JSON.stringify({ found: false });
  }

  function isEditableEl(el) {
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || "").toLowerCase();
    if (tag === "textarea" || el.isContentEditable) return true;
    if (tag === "input") {
      const tp = String((el.getAttribute && el.getAttribute("type")) || el.type || "text").toLowerCase();
      return !["hidden", "button", "submit", "reset", "checkbox", "radio", "file", "image"].includes(tp);
    }
    return false;
  }

  function unwrapEditableTarget(el) {
    if (!el || isEditableEl(el)) return el;
    const tag = String(el.tagName || "").toLowerCase();
    if (tag === "label") {
      if (el.control && isEditableEl(el.control) && isVisible(el.control)) return el.control;
      const forId = el.getAttribute && el.getAttribute("for");
      const doc = el.ownerDocument || document;
      if (forId && doc && typeof doc.getElementById === "function") {
        const linked = doc.getElementById(forId);
        if (linked && isEditableEl(linked) && isVisible(linked)) return linked;
      }
    }
    const editableSel = 'input:not([type="hidden"]):not([type="button"]):not([type="submit"]):not([type="reset"]):not([type="checkbox"]):not([type="radio"]):not([type="file"]), textarea, [contenteditable]:not([contenteditable="false"])';
    const cands = [];
    try {
      if (typeof el.querySelectorAll === "function") {
        for (const inner of el.querySelectorAll(editableSel)) {
          if (isEditableEl(inner) && isVisible(inner)) cands.push(inner);
        }
      }
      if (el.shadowRoot && typeof el.shadowRoot.querySelectorAll === "function") {
        for (const inner of el.shadowRoot.querySelectorAll(editableSel)) {
          if (isEditableEl(inner) && isVisible(inner)) cands.push(inner);
        }
      }
    } catch (_) {}
    if (cands.length === 1) return cands[0];
    if (cands.length > 1) {
      const doc = el.ownerDocument || document;
      const active = doc && doc.activeElement;
      const activeMatch = cands.find((c) => c === active);
      return activeMatch || cands[0];
    }
    return el;
  }

  if (preferEditable) {
    matched = unwrapEditableTarget(matched);
  }

  const matchedVisible = isVisible(matched);
  if (requireVisible && !matchedVisible) {
    return JSON.stringify({ found: false, hidden: true });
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
            const fwin = (hit.ownerDocument && hit.ownerDocument.defaultView) || window;
            const fst = fwin && fwin.getComputedStyle ? fwin.getComputedStyle(hit) : null;
            const padX = Number(hit.clientLeft || 0) + (fst ? (parseFloat(fst.paddingLeft || "0") || 0) : 0);
            const padY = Number(hit.clientTop || 0) + (fst ? (parseFloat(fst.paddingTop || "0") || 0) : 0);
            lx -= Number(fr.x || 0) + padX;
            ly -= Number(fr.y || 0) + padY;
            doc = hit.contentDocument;
            continue;
          }
        } catch (_) {}
      }
      break;
    }
    return cur;
  }

  function composedParent(el) {
    if (!el) return null;
    if (el.assignedSlot) return el.assignedSlot;
    if (el.parentElement) return el.parentElement;
    const r = typeof el.getRootNode === "function" ? el.getRootNode() : null;
    return r && r.nodeType === 11 ? r.host : null;
  }

  function isTargetHit(target, hit) {
    if (!target || !hit) return false;
    if (target === hit) return true;
    try {
      if (typeof target.contains === "function" && target.contains(hit)) return true;
      if (typeof hit.contains === "function" && hit.contains(target)) return true;
    } catch (_) {}
    let cur = hit;
    let guard = 0;
    while (cur && guard < 16) {
      guard++;
      if (cur === target) return true;
      cur = composedParent(cur);
    }
    cur = target;
    guard = 0;
    while (cur && guard < 16) {
      guard++;
      if (cur === hit) return true;
      cur = composedParent(cur);
    }
    return false;
  }

  function describeHitTarget(el) {
    if (!el || el.nodeType !== 1) return "unknown";
    let modal = el;
    let guard = 0;
    while (modal && guard < 16) {
      guard++;
      const role = String((modal.getAttribute && modal.getAttribute("role")) || "").toLowerCase();
      const ariaModal = modal.getAttribute && modal.getAttribute("aria-modal");
      const tag = String(modal.tagName || "").toLowerCase();
      if (role === "dialog" || role === "alertdialog" || ariaModal === "true" || (tag === "dialog" && modal.hasAttribute && modal.hasAttribute("open"))) {
        const heading = modal.querySelector && modal.querySelector("h1,h2,h3,h4,h5,h6");
        const name = String(
          (modal.getAttribute && modal.getAttribute("aria-label")) ||
          (heading && heading.textContent) ||
          (modal.getAttribute && modal.getAttribute("title")) ||
          ""
        ).replace(/\s+/g, " ").trim().slice(0, 120);
        return name ? 'dialog "' + name.replace(/"/g, '\\"') + '"' : "dialog";
      }
      modal = composedParent(modal);
    }
    const tag = String(el.tagName || "unknown").toLowerCase();
    const id = el.id ? ' id="' + String(el.id).slice(0, 80).replace(/"/g, "&quot;") + '"' : "";
    const role = (el.getAttribute && el.getAttribute("role"))
      ? ' role="' + String(el.getAttribute("role")).slice(0, 80).replace(/"/g, "&quot;") + '"'
      : "";
    return "<" + tag + id + role + ">";
  }

  let cx = rect && rect.width > 0 ? rect.x + rect.width / 2 : null;
  let cy = rect && rect.height > 0 ? rect.y + rect.height / 2 : null;
  let hitVerified = null;
  let obstructedBy = null;
  if (rect && rect.width > 0 && rect.height > 0 && typeof document.elementFromPoint === "function") {
    // Clamp probe box to the visible viewport intersection so tall/wide elements still hit-test cleanly.
    const visLeft = vw > 0 ? Math.max(0, rect.x) : rect.x;
    const visTop = vh > 0 ? Math.max(0, rect.y) : rect.y;
    const visRight = vw > 0 ? Math.min(vw, rect.x + rect.width) : (rect.x + rect.width);
    const visBottom = vh > 0 ? Math.min(vh, rect.y + rect.height) : (rect.y + rect.height);
    const pxBase = visRight > visLeft ? visLeft : rect.x;
    const pyBase = visBottom > visTop ? visTop : rect.y;
    const pW = visRight > visLeft ? (visRight - visLeft) : rect.width;
    const pH = visBottom > visTop ? (visBottom - visTop) : rect.height;
    const probes = [
      [pxBase + pW * 0.5, pyBase + pH * 0.5],
      [pxBase + pW * 0.25, pyBase + pH * 0.5],
      [pxBase + pW * 0.75, pyBase + pH * 0.5],
      [pxBase + pW * 0.5, pyBase + pH * 0.25],
      [pxBase + pW * 0.5, pyBase + pH * 0.75]
    ];
    hitVerified = false;
    let firstInterceptor = null;
    for (const [px, py] of probes) {
      const hit = deepElementFromPoint(px, py);
      if (isTargetHit(matched, hit)) {
        cx = px;
        cy = py;
        hitVerified = true;
        break;
      }
      if (!firstInterceptor && hit) {
        firstInterceptor = hit;
      }
    }
    if (!hitVerified && firstInterceptor) {
      obstructedBy = describeHitTarget(firstInterceptor);
    }
  }

  const sensitive = isSensitive(matched);
  const tag = String(matched.tagName || "").toLowerCase();
  const inputType = tag === "input"
    ? String((matched.getAttribute && matched.getAttribute("type")) || matched.type || "text").toLowerCase()
    : null;
  const isDisabled = Boolean(matched.disabled) || (matched.getAttribute && matched.getAttribute("aria-disabled") === "true");
  const isReadonly = Boolean(matched.readOnly) || (matched.getAttribute && matched.getAttribute("aria-readonly") === "true");
  let safeText = "";
  let currentValue = null;
  if (!sensitive) {
    if ((tag === "input" || tag === "textarea" || tag === "select") && typeof matched.value === "string") {
      currentValue = matched.value;
      safeText = matched.value.length > 0 ? matched.value : elementText(matched);
    } else {
      safeText = elementText(matched);
      if (matched.isContentEditable) {
        currentValue = String(matched.innerText != null ? matched.innerText : (matched.textContent || ""));
      }
    }
  }

  return JSON.stringify({
    found: true,
    visible: matchedVisible,
    disabled: isDisabled,
    readonly: isReadonly,
    strategy,
    tag,
    input_type: inputType,
    is_sensitive: sensitive,
    selector: cssPath(matched),
    rect,
    center_x: cx,
    center_y: cy,
    hit_verified: hitVerified,
    obstructed_by: obstructedBy,
    current_value: currentValue,
    text: safeText
  });
})()"####;

    Ok(format!(
        "(() => {{\n  const loc = {loc_json};\n  const shouldScroll = {scroll_flag};\n  const shouldFocus = {focus_flag};\n  const preferEditable = {prefer_editable_flag};\n  const requireVisible = {require_visible_flag};\n{BODY}"
    ))
}

/// Plans smoothstep-eased incremental wheel deltas summing cleanly to `(delta_x, delta_y)`:
/// distances `<= 120px` execute in 1 immediate step; larger distances ease over up to 12 steps.
pub fn plan_eased_wheel_steps(delta_x: f64, delta_y: f64) -> Vec<(f64, f64)> {
    const SINGLE_EVENT_DISTANCE: f64 = 120.0;
    const PIXELS_PER_STEP: f64 = 80.0;
    const MAX_STEPS: usize = 12;

    if !delta_x.is_finite() || !delta_y.is_finite() {
        return Vec::new();
    }
    let distance = delta_x.abs().max(delta_y.abs());
    if distance == 0.0 {
        return Vec::new();
    }
    let steps = if distance <= SINGLE_EVENT_DISTANCE {
        1usize
    } else {
        ((distance / PIXELS_PER_STEP).ceil() as usize).clamp(1, MAX_STEPS)
    };
    let mut out = Vec::with_capacity(steps);
    let mut emitted_x = 0.0;
    let mut emitted_y = 0.0;
    for step in 1..=steps {
        let progress = (step as f64) / (steps as f64);
        let eased = progress * progress * (3.0 - 2.0 * progress);
        let cum_x = if step == steps { delta_x } else { delta_x * eased };
        let cum_y = if step == steps { delta_y } else { delta_y * eased };
        out.push((cum_x - emitted_x, cum_y - emitted_y));
        emitted_x = cum_x;
        emitted_y = cum_y;
    }
    out
}

/// Builds a TTL-expiring capturing `click` probe that records whether a browser-trusted
/// (`event.isTrusted === true`) click reached the target at `(x, y)` (piercing open Shadow DOM
/// and same-origin iframes) before any timeout fallback.
pub fn build_install_trusted_click_probe_js(
    probe_id: &str,
    x: f64,
    y: f64,
    ttl_ms: u64,
) -> String {
    let id_json = serde_json::to_string(probe_id).unwrap_or_else(|_| "\"probe\"".to_string());
    let clamped_ttl = ttl_ms.clamp(250, 30_000);
    format!(
        r####"(() => {{
  const id = {id_json};
  window.__fabushiClickProbes = window.__fabushiClickProbes || {{}};
  function deepElementFromPoint(px, py) {{
    if (typeof document.elementFromPoint !== "function") return null;
    let doc = document;
    let lx = px;
    let ly = py;
    let cur = null;
    for (let i = 0; i < 8; i++) {{
      let hit = null;
      try {{ hit = doc.elementFromPoint(lx, ly); }} catch (_) {{ break; }}
      if (!hit || hit === cur) break;
      cur = hit;
      if (hit.shadowRoot && typeof hit.shadowRoot.elementFromPoint === "function") {{
        doc = hit.shadowRoot;
        continue;
      }}
      if (String(hit.tagName || "").toLowerCase() === "iframe") {{
        try {{
          if (hit.contentDocument && typeof hit.contentDocument.elementFromPoint === "function") {{
            const fr = hit.getBoundingClientRect();
            const fwin = (hit.ownerDocument && hit.ownerDocument.defaultView) || window;
            const fst = fwin && fwin.getComputedStyle ? fwin.getComputedStyle(hit) : null;
            const padX = Number(hit.clientLeft || 0) + (fst ? (parseFloat(fst.paddingLeft || "0") || 0) : 0);
            const padY = Number(hit.clientTop || 0) + (fst ? (parseFloat(fst.paddingTop || "0") || 0) : 0);
            lx -= Number(fr.x || 0) + padX;
            ly -= Number(fr.y || 0) + padY;
            doc = hit.contentDocument;
            continue;
          }}
        }} catch (_) {{}}
      }}
      break;
    }}
    return cur;
  }}
  const target = deepElementFromPoint({x}, {y});
  const targetDoc = (target && target.ownerDocument) || document;
  const probe = {{ seen: false, target, targetDoc }};
  probe.dispose = () => {{
    try {{ targetDoc.removeEventListener("click", probe.handler, true); }} catch (_) {{}}
    if (targetDoc !== document) {{
      try {{ document.removeEventListener("click", probe.handler, true); }} catch (_) {{}}
    }}
    clearTimeout(probe.timer);
  }};
  probe.handler = (event) => {{
    if (event && event.isTrusted === true) {{
      const path = typeof event.composedPath === "function" ? event.composedPath() : [];
      const matched = probe.target && (
        event.target === probe.target ||
        (probe.target.contains && probe.target.contains(event.target)) ||
        (event.target && event.target.contains && event.target.contains(probe.target)) ||
        path.includes(probe.target)
      );
      if (matched) {{
        probe.seen = true;
        probe.dispose();
      }}
    }}
  }};
  probe.timer = setTimeout(() => {{
    probe.dispose();
    if (window.__fabushiClickProbes) delete window.__fabushiClickProbes[id];
  }}, {clamped_ttl});
  try {{ targetDoc.addEventListener("click", probe.handler, true); }} catch (_) {{}}
  if (targetDoc !== document) {{
    try {{ document.addEventListener("click", probe.handler, true); }} catch (_) {{}}
  }}
  window.__fabushiClickProbes[id] = probe;
  return Boolean(target);
}})()"####
    )
}

/// Reads and disposes a previously installed trusted-click probe.
pub fn build_read_trusted_click_probe_js(probe_id: &str) -> String {
    let id_json = serde_json::to_string(probe_id).unwrap_or_else(|_| "\"probe\"".to_string());
    format!(
        r####"(() => {{
  const id = {id_json};
  const bag = window.__fabushiClickProbes;
  const probe = bag && bag[id];
  if (!probe) return JSON.stringify({{ seen: false }});
  const seen = Boolean(probe.seen);
  try {{ probe.dispose(); }} catch (_) {{}}
  delete bag[id];
  return JSON.stringify({{ seen }});
}})()"####
    )
}

/// Builds a JS snippet that locates `locator` (supporting all [`SemanticLocator`] strategies,
/// open Shadow DOM, same-origin iframes, and `@rev` freshness) and computes the wheel scroll
/// vector needed on the nearest scrollable composed ancestor container (or viewport) to bring
/// the target into view.
pub fn build_scrollable_ancestor_request_js(
    locator: &SemanticLocator,
) -> Result<String, BotBrowserError> {
    let loc_json = serde_json::to_string(locator)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing locator: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let template = r####"(() => {
  const loc = __LOC_JSON__;
  function composedParent(el) {
    if (!el) return null;
    if (el.assignedSlot) return el.assignedSlot;
    if (el.parentElement) return el.parentElement;
    const r = typeof el.getRootNode === "function" ? el.getRootNode() : null;
    return r && r.nodeType === 11 ? r.host : null;
  }
  function parseRefSpec(raw) {
    const trimmed = String(raw || "").trim();
    const parts = trimmed.split("@rev=");
    let expectedRev = null;
    if (parts.length === 2) {
      const n = parseInt(parts[1].trim(), 10);
      if (Number.isFinite(n) && n > 0) expectedRev = n;
    }
    const base = parts[0].trim().replace(/^@/, "");
    let refId = base;
    if (/^el_\d+$/.test(base)) refId = base;
    else {
      const m = /^e(\d+)$/i.exec(base);
      if (m) refId = "el_" + m[1];
      else if (/^\d+$/.test(base)) refId = "el_" + base;
    }
    return { refId, expectedRev };
  }
  function escapeAttr(v) {
    return String(v).replace(/\\/g, "\\\\").replace(/"/g, '\\"');
  }
  function deepQueryAll(sel) {
    const out = [];
    const queue = [document];
    let guard = 0;
    while (queue.length > 0 && guard < 48) {
      guard++;
      const root = queue.shift();
      try {
        for (const el of root.querySelectorAll(sel)) out.push(el);
      } catch (_) {}
      let all = [];
      try { all = Array.from(root.querySelectorAll("*")); } catch (_) {}
      for (const n of all) {
        if (n.shadowRoot) queue.push(n.shadowRoot);
        if (String(n.tagName || "").toLowerCase() === "iframe") {
          try { if (n.contentDocument) queue.push(n.contentDocument); } catch (_) {}
        }
      }
    }
    return out;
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
      let padX = Number(frameEl.clientLeft || 0);
      let padY = Number(frameEl.clientTop || 0);
      try {
        const fwin = (frameEl.ownerDocument && frameEl.ownerDocument.defaultView) || window;
        const fst = fwin && fwin.getComputedStyle ? fwin.getComputedStyle(frameEl) : null;
        if (fst) {
          padX += parseFloat(fst.paddingLeft || "0") || 0;
          padY += parseFloat(fst.paddingTop || "0") || 0;
        }
      } catch (_) {}
      ox += Number(fr.x || 0) + padX;
      oy += Number(fr.y || 0) + padY;
      curDoc = frameEl.ownerDocument;
    }
    return { ox, oy };
  }
  function findEl() {
    if (loc.ref_id && window.__fabushiSnapshot && window.__fabushiSnapshot.refs) {
      const parsed = parseRefSpec(loc.ref_id);
      const curRev = Number(window.__fabushiSnapshot.rev || 0);
      if (parsed.expectedRev !== null && curRev > 0 && parsed.expectedRev !== curRev) {
        return { stale: true, expectedRev: parsed.expectedRev, currentRev: curRev };
      }
      const e = window.__fabushiSnapshot.refs.get(String(loc.ref_id)) || window.__fabushiSnapshot.refs.get(parsed.refId);
      if (e && e.el && e.el.isConnected) return { el: e.el };
    }
    if (loc.test_id) {
      const list = deepQueryAll('[data-testid="' + escapeAttr(loc.test_id) + '"]');
      if (list.length > 0) return { el: list[0] };
    }
    if (loc.aria_label) {
      const want = String(loc.aria_label).trim().toLowerCase();
      for (const el of deepQueryAll('[aria-label]')) {
        if (String(el.getAttribute('aria-label') || '').trim().toLowerCase() === want) return { el };
      }
    }
    if (loc.name_attr) {
      const list = deepQueryAll('[name="' + escapeAttr(loc.name_attr) + '"]');
      if (list.length > 0) return { el: list[0] };
    }
    if (loc.text_anchor) {
      const want = String(loc.text_anchor).replace(/\s+/g, ' ').trim().toLowerCase();
      const wantRole = loc.role ? String(loc.role).trim().toLowerCase() : null;
      for (const el of deepQueryAll('a, button, input, select, textarea, summary, h1, h2, h3, h4, h5, h6, [role], [tabindex], li, label, span, div')) {
        if (wantRole) {
          const r = String(el.getAttribute('role') || el.tagName || '').toLowerCase();
          if (r !== wantRole) continue;
        }
        const txt = String(el.textContent || el.getAttribute('aria-label') || el.getAttribute('placeholder') || '').replace(/\s+/g, ' ').trim().toLowerCase();
        if (txt === want || (txt.length > 0 && txt.length <= 240 && txt.includes(want))) return { el };
      }
    }
    if (loc.css_selector) {
      const list = deepQueryAll(loc.css_selector);
      if (list.length > 0) return { el: list[0] };
    }
    if (loc.role) {
      const list = deepQueryAll('[role="' + escapeAttr(loc.role) + '"]');
      if (list.length > 0) return { el: list[0] };
    }
    return { el: null };
  }
  const res = findEl();
  if (res && res.stale) {
    return JSON.stringify({ found: false, stale_ref: true, expected_rev: res.expectedRev, current_rev: res.currentRev });
  }
  const target = res && res.el;
  if (!target) return JSON.stringify({ found: false });
  const off = getFrameOffset(target);
  const r = target.getBoundingClientRect();
  const px = r.left + r.width / 2 + off.ox;
  const py = r.top + r.height / 2 + off.oy;
  const vw = Number(window.innerWidth || 0);
  const vh = Number(window.innerHeight || 0);
  const sel = target.id ? ("#" + target.id) : String(target.tagName || "div").toLowerCase();

  let anc = composedParent(target);
  let guard = 0;
  while (anc && guard < 32) {
    guard++;
    if (anc !== document.body && anc !== document.documentElement) {
      try {
        const awin = (anc.ownerDocument && anc.ownerDocument.defaultView) || window;
        const st = awin.getComputedStyle(anc);
        const canX = /^(auto|scroll|overlay)$/.test(st.overflowX) && anc.scrollWidth > anc.clientWidth + 1;
        const canY = /^(auto|scroll|overlay)$/.test(st.overflowY) && anc.scrollHeight > anc.clientHeight + 1;
        if (canX || canY) {
          const aOff = getFrameOffset(anc);
          const ar = anc.getBoundingClientRect();
          const left = Math.max(0, ar.left + aOff.ox);
          const top = Math.max(0, ar.top + aOff.oy);
          const right = Math.min(vw, ar.right + aOff.ox);
          const bottom = Math.min(vh, ar.bottom + aOff.oy);
          if (right > left && bottom > top) {
            let dx = canX && (px < left || px >= right) ? (px - (left + right) / 2) : 0;
            let dy = canY && (py < top || py >= bottom) ? (py - (top + bottom) / 2) : 0;
            if ((dx < 0 && anc.scrollLeft <= 0) || (dx > 0 && anc.scrollLeft >= anc.scrollWidth - anc.clientWidth - 1)) dx = 0;
            if ((dy < 0 && anc.scrollTop <= 0) || (dy > 0 && anc.scrollTop >= anc.scrollHeight - anc.clientHeight - 1)) dy = 0;
            if (dx !== 0 || dy !== 0) {
              return JSON.stringify({
                found: true,
                needs_scroll: true,
                x: (left + right) / 2,
                y: (top + bottom) / 2,
                delta_x: dx,
                delta_y: dy,
                selector: sel
              });
            }
          }
        }
      } catch (_) {}
    }
    anc = composedParent(anc);
  }
  if (px >= 0 && py >= 0 && px < vw && py < vh) {
    return JSON.stringify({ found: true, needs_scroll: false, x: px, y: py, delta_x: 0, delta_y: 0, selector: sel });
  }
  return JSON.stringify({
    found: true,
    needs_scroll: true,
    x: Math.max(0, Math.min(vw - 1, px)),
    y: Math.max(0, Math.min(vh - 1, py)),
    delta_x: px - vw / 2,
    delta_y: py - vh / 2,
    selector: sel
  });
})()"####;
    Ok(template.replace("__LOC_JSON__", &loc_json))
}

/// Builds a synthetic in-page `ClipboardEvent("paste")` using a fresh in-memory `DataTransfer`
/// (`text/plain` + optional `text/html`). NEVER reads or writes the OS system clipboard.
pub fn build_synthetic_paste_rich_text_js(
    text: &str,
    html: Option<&str>,
) -> Result<String, BotBrowserError> {
    let text_json = serde_json::to_string(text)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing paste text: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let html_json = match html {
        Some(h) => serde_json::to_string(h)
            .map_err(|e| BotBrowserError::Cdp(format!("failed serializing paste html: {e}")))?
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029"),
        None => "null".to_string(),
    };
    const BODY: &str = r####"
  const el = window.__fabushiLastResolved || document.activeElement;
  if (!el || !el.isConnected) {
    return JSON.stringify({ ok: false, error: "no connected target element for paste_rich_text" });
  }
  const tag = String(el.tagName || "").toLowerCase();
  const tp = String((el.getAttribute && el.getAttribute("type")) || el.type || "").toLowerCase();
  if (tp === "password") {
    return JSON.stringify({ ok: false, error: "refusing paste_rich_text into password field" });
  }
  try { el.focus(); } catch (_) {}

  let defaultPrevented = false;
  try {
    if (typeof DataTransfer === "function" && typeof ClipboardEvent === "function") {
      const dt = new DataTransfer();
      dt.setData("text/plain", plainText);
      if (htmlText !== null) {
        dt.setData("text/html", htmlText);
      }
      const ev = new ClipboardEvent("paste", {
        bubbles: true,
        cancelable: true,
        clipboardData: dt
      });
      defaultPrevented = !el.dispatchEvent(ev);
    }
  } catch (_) {}

  if (defaultPrevented) {
    return JSON.stringify({ ok: true, needs_insert_text: false });
  }
  if (htmlText !== null && el.isContentEditable && typeof document.execCommand === "function") {
    try {
      if (document.execCommand("insertHTML", false, htmlText)) {
        return JSON.stringify({ ok: true, needs_insert_text: false });
      }
    } catch (_) {}
  }
  if (tag === "input" || tag === "textarea" || el.isContentEditable) {
    return JSON.stringify({ ok: true, needs_insert_text: true });
  }
  return JSON.stringify({ ok: true, needs_insert_text: false });
})()"####;
    Ok(format!(
        "(() => {{\n  const plainText = {text_json};\n  const htmlText = {html_json};\n{BODY}"
    ))
}

/// Builds a bounded in-page `fetch()` expression executed inside the authenticated page context
/// after host-side SSRF/origin/DNS validation has succeeded.
pub fn build_in_page_fetch_js(
    canonical_url: &str,
    method: &str,
    headers: &HashMap<String, String>,
    body: Option<&str>,
    max_body_bytes: usize,
) -> Result<String, BotBrowserError> {
    let url_json = serde_json::to_string(canonical_url)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing fetch url: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let method_json = serde_json::to_string(method)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing fetch method: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let headers_json = serde_json::to_string(headers)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing fetch headers: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let body_json = match body {
        Some(b) => serde_json::to_string(b)
            .map_err(|e| BotBrowserError::Cdp(format!("failed serializing fetch body: {e}")))?
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029"),
        None => "null".to_string(),
    };
    let cap = max_body_bytes.clamp(1024, 256 * 1024);
    const BODY: &str = r####"
  try {
    const opts = {
      method: fetchMethod,
      headers: fetchHeaders,
      credentials: "same-origin",
      redirect: "manual"
    };
    if (reqBody !== null && opts.method !== "GET" && opts.method !== "HEAD") {
      opts.body = reqBody;
    }
    const resp = await fetch(fetchUrl, opts);
    if (resp.type === "opaqueredirect") {
      return JSON.stringify({
        error: "page_fetch blocked automatic HTTP redirect (re-request target URL directly so origin policy can validate it)"
      });
    }
    const outHeaders = {};
    try {
      resp.headers.forEach((v, k) => {
        outHeaders[String(k)] = String(v).slice(0, 512);
      });
    } catch (_) {}
    const rawText = await resp.text();
    const truncated = rawText.length > limit;
    return JSON.stringify({
      status: Number(resp.status || 0),
      ok: Boolean(resp.ok),
      url: String(resp.url || fetchUrl),
      content_type: resp.headers ? resp.headers.get("content-type") : null,
      headers: outHeaders,
      body: truncated ? rawText.slice(0, limit) : rawText,
      truncated
    });
  } catch (err) {
    return JSON.stringify({
      error: String((err && err.message) ? err.message : err)
    });
  }
})()"####;
    Ok(format!(
        "(async () => {{\n  const fetchUrl = {url_json};\n  const fetchMethod = {method_json};\n  const fetchHeaders = {headers_json};\n  const reqBody = {body_json};\n  const limit = {cap};\n{BODY}"
    ))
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

pub(crate) fn is_unsafe_data_download_url(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("data:") else {
        return false;
    };
    let header = rest.split(',').next().unwrap_or("");
    let mime = header.split(';').next().unwrap_or("").trim();
    if mime.is_empty() {
        return false;
    }
    browser_policy::is_dangerous_download_mime(mime)
        || matches!(
            mime,
            "text/html"
                | "application/xhtml+xml"
                | "image/svg+xml"
                | "text/javascript"
                | "application/javascript"
                | "application/x-javascript"
        )
}

fn build_in_page_download_trigger_js(
    url: &str,
    suggested_filename: Option<&str>,
) -> Result<String, BotBrowserError> {
    let url_json = serde_json::to_string(url)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing download url: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let clean_name = suggested_filename
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    let name_json = serde_json::to_string(clean_name)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing download filename: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    Ok(format!(
        r####"(() => {{
  const dlUrl = {url_json};
  const dlName = {name_json};
  const a = document.createElement("a");
  a.href = dlUrl;
  a.setAttribute("download", dlName);
  a.rel = "noopener noreferrer";
  a.style.display = "none";
  const host = document.body || document.documentElement;
  if (!host) return false;
  host.appendChild(a);
  try {{ a.click(); }} finally {{
    setTimeout(() => {{ try {{ a.remove(); }} catch (_) {{}} }}, 100);
  }}
  return true;
}})()"####
    ))
}

fn evaluate_single_download_url_policy(
    candidate: &str,
    source_origin_url: Option<&str>,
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

    match browser_policy::evaluate_download_origin_policy(
        trimmed,
        source_origin_url,
        config,
        session_allowed_origins,
    ) {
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

fn evaluate_download_url_policy(
    url: &str,
    source_origin_url: Option<&str>,
    config: &browser_policy::OriginPolicyConfig,
    session_allowed_origins: &[String],
) -> Result<Option<NormalizedOrigin>, BotBrowserError> {
    let trimmed = url.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(None);
    }

    let raw_res = evaluate_single_download_url_policy(
        trimmed,
        source_origin_url,
        config,
        session_allowed_origins,
    );
    let canonical_url = match canonicalize_navigation_url(trimmed) {
        Ok(canon) => canon,
        Err(canon_err) => {
            return match raw_res {
                Err(raw_err @ BotBrowserError::OriginDenied { .. }) => Err(raw_err),
                _ => Err(canon_err),
            };
        }
    };
    let canon_res = evaluate_single_download_url_policy(
        &canonical_url,
        source_origin_url,
        config,
        session_allowed_origins,
    );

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

/// Validates and canonicalizes a download / fetch target URL, consulting
/// [`browser_policy::evaluate_download_origin_policy`] so companion download hosts (e.g.
/// `contribution.usercontent.google.com` from an approved `gemini.google.com` page) succeed while
/// preserving all SSRF, blocklist, credential, and extension hard blocks.
pub(crate) fn validate_and_canonicalize_download_url(
    url: &str,
    source_origin_url: Option<&str>,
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

    let policy_outcome =
        evaluate_download_url_policy(trimmed, source_origin_url, policy_ref, allows_ref);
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

static DESKTOP_TUN_FAKE_IP_ALLOWED: AtomicBool = AtomicBool::new(false);

/// Enables or disables tolerating RFC 2544 `198.18.0.0/15` TUN Fake-IP DNS answers for public
/// multi-label domains on desktop runtimes (e.g. macOS/Windows Clash, Mihomo, Surge, sing-box).
///
/// Defaults to `false` (strictly off on servers and tests). Loopback, RFC 1918 LAN, CGNAT,
/// link-local / cloud IMDS, ULA, and literal IP URLs remain unconditionally blocked.
pub fn set_desktop_tun_fake_ip_allowed(allowed: bool) {
    DESKTOP_TUN_FAKE_IP_ALLOWED.store(allowed, Ordering::SeqCst);
}

/// Returns whether desktop TUN Fake-IP DNS resolution (`198.18.0.0/15`) is currently opted in.
pub fn is_desktop_tun_fake_ip_allowed() -> bool {
    DESKTOP_TUN_FAKE_IP_ALLOWED.load(Ordering::SeqCst)
}

/// Returns `true` when `ip` lies inside RFC 2544 `198.18.0.0/15`, the standard Fake-IP address
/// pool assigned by desktop TUN proxy/VPN stacks.
pub fn is_tun_fake_ip_v4(ip: std::net::Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 198 && (b & 0xfe) == 18
}

/// Validates a DNS-resolved IP address for `host`:
/// - Always permits globally routable public IPs (`browser_policy::is_public_ip`).
/// - Always rejects loopback, RFC 1918 LAN, CGNAT, link-local / cloud IMDS, ULA, unspecified,
///   multicast, and reserved ranges.
/// - When [`set_desktop_tun_fake_ip_allowed(true)`] is active on a desktop host, also permits
///   RFC 2544 `198.18.0.0/15` Fake-IPs strictly for validated multi-label public domain names
///   (never for literal IPs, `localhost`, `.local`, `.internal`, or `.arpa`).
pub fn is_safe_resolved_ip_for_host(host: &str, ip: std::net::IpAddr) -> bool {
    if browser_policy::is_public_ip(ip) {
        return true;
    }
    if !is_desktop_tun_fake_ip_allowed() {
        return false;
    }
    let clean = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    if clean.is_empty()
        || clean.parse::<std::net::IpAddr>().is_ok()
        || !clean.contains('.')
        || !browser_policy::is_public_http_url(&format!("https://{clean}/"))
    {
        return false;
    }
    match ip {
        std::net::IpAddr::V4(v4) => is_tun_fake_ip_v4(v4),
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().is_some_and(is_tun_fake_ip_v4),
    }
}

/// Validates every IP address returned by DNS resolution for `host` against
/// [`browser_policy::is_public_ip`] (plus optional desktop TUN Fake-IP opt-in) to block DNS
/// rebinding and public-domain-to-private-IP SSRF (RFC 1918, CGNAT, cloud IMDS `169.254.169.254` /
/// `fd00:ec2::254`, ULA, IPv4-mapped loopback, and unexpected loopback addresses).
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
        if is_safe_resolved_ip_for_host(trimmed_host, ip) {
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

static ALLOW_OFFLINE_DNS_RESOLUTION: AtomicBool = AtomicBool::new(false);

/// Explicitly enables or disables offline DNS failure bypass (for offline unit tests or explicit
/// air-gapped environments). Production defaults to `false` (strict fail-closed).
pub fn set_allow_offline_dns_resolution(allowed: bool) {
    ALLOW_OFFLINE_DNS_RESOLUTION.store(allowed, Ordering::Release);
}

/// Returns `true` only when explicit offline DNS bypass has been enabled via
/// [`set_allow_offline_dns_resolution`] or `FABUSHI_BROWSER_ALLOW_OFFLINE_DNS=1`.
pub fn is_allow_offline_dns_resolution() -> bool {
    ALLOW_OFFLINE_DNS_RESOLUTION.load(Ordering::Acquire)
        || std::env::var("FABUSHI_BROWSER_ALLOW_OFFLINE_DNS")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Resolves DNS for `canonical_url` and enforces private/loopback/IMDS IP checks.
///
/// Production mode is **strictly fail-closed**: DNS lookup failures, timeouts, or empty address
/// sets return `BotBrowserError::OriginDenied { code: "dns_resolution_failed", .. }` unless
/// offline bypass was explicitly opted in via [`set_allow_offline_dns_resolution`] or
/// `FABUSHI_BROWSER_ALLOW_OFFLINE_DNS=1`.
pub async fn validate_navigation_dns_ips(
    canonical_url: &str,
    config: Option<&browser_policy::OriginPolicyConfig>,
) -> Result<(), BotBrowserError> {
    validate_navigation_dns_ips_with_offline_opt_in(
        canonical_url,
        config,
        is_allow_offline_dns_resolution(),
    )
    .await
}

/// Same as [`validate_navigation_dns_ips`], with an explicit per-call `allow_offline_dns` flag
/// so isolated offline/mock tests never mutate process-global DNS settings.
pub async fn validate_navigation_dns_ips_with_offline_opt_in(
    canonical_url: &str,
    config: Option<&browser_policy::OriginPolicyConfig>,
    allow_offline_dns: bool,
) -> Result<(), BotBrowserError> {
    let trimmed = canonical_url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(());
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return Err(BotBrowserError::OriginDenied {
            code: "invalid_url".to_string(),
            reason: "cannot resolve DNS for unparseable URL".to_string(),
        });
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

    let ips: Vec<std::net::IpAddr> = match lookup {
        Ok(Ok(addrs)) => addrs.map(|sa| sa.ip()).collect(),
        Ok(Err(err)) => {
            if allow_offline_dns {
                return Ok(());
            }
            return Err(BotBrowserError::OriginDenied {
                code: "dns_resolution_failed".to_string(),
                reason: format!("DNS resolution failed for host '{domain}': {err}"),
            });
        }
        Err(_) => {
            if allow_offline_dns {
                return Ok(());
            }
            return Err(BotBrowserError::OriginDenied {
                code: "dns_resolution_failed".to_string(),
                reason: format!("DNS resolution timed out for host '{domain}'"),
            });
        }
    };
    if ips.is_empty() {
        if allow_offline_dns {
            return Ok(());
        }
        return Err(BotBrowserError::OriginDenied {
            code: "dns_resolution_failed".to_string(),
            reason: format!("DNS resolution returned no IP addresses for host '{domain}'"),
        });
    }
    validate_resolved_ips(&domain, &ips, config)
}

/// Matches a URL against an exact URL, path/substring, Playwright-style glob (`*` within a path
/// segment, `**` across `/`, `?` single char), or `regex:<pattern>` expression.
pub fn url_matches_pattern(url: &str, pattern: &str) -> Result<bool, BotBrowserError> {
    let pat = pattern.trim();
    if pat.is_empty() {
        return Err(BotBrowserError::Cdp(
            "URL wait pattern cannot be empty".to_string(),
        ));
    }
    if let Some(raw_re) = pat.strip_prefix("regex:").or_else(|| pat.strip_prefix("re:")) {
        let re_src = raw_re.trim();
        if re_src.is_empty() || re_src.len() > 512 {
            return Err(BotBrowserError::Cdp(
                "regex URL pattern must be 1..=512 bytes".to_string(),
            ));
        }
        let re = regex::RegexBuilder::new(re_src)
            .size_limit(1 << 20)
            .build()
            .map_err(|e| BotBrowserError::Cdp(format!("invalid URL regex '{re_src}': {e}")))?;
        return Ok(re.is_match(url));
    }
    if pat.contains('*') || pat.contains('?') {
        let mut re_str = String::with_capacity(pat.len() * 2 + 4);
        re_str.push('^');
        let chars: Vec<char> = pat.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
                if i + 2 < chars.len() && chars[i + 2] == '/' {
                    re_str.push_str("(?:.*/)?");
                    i += 3;
                } else {
                    re_str.push_str(".*");
                    i += 2;
                }
            } else if chars[i] == '*' {
                re_str.push_str("[^/]*");
                i += 1;
            } else if chars[i] == '?' {
                re_str.push('.');
                i += 1;
            } else {
                re_str.push_str(&regex::escape(&chars[i].to_string()));
                i += 1;
            }
        }
        re_str.push('$');
        let re = regex::RegexBuilder::new(&re_str)
            .size_limit(1 << 20)
            .build()
            .map_err(|e| BotBrowserError::Cdp(format!("invalid URL glob '{pat}': {e}")))?;
        if re.is_match(url) {
            return Ok(true);
        }
        if pat.starts_with('/') {
            if let Ok(parsed) = url::Url::parse(url) {
                let mut path_q = parsed.path().to_string();
                if let Some(q) = parsed.query() {
                    path_q.push('?');
                    path_q.push_str(q);
                }
                return Ok(re.is_match(&path_q));
            }
        }
        return Ok(false);
    }
    if pat.starts_with("http://") || pat.starts_with("https://") {
        Ok(url == pat)
    } else {
        Ok(url.contains(pat))
    }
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

/// Canonical cross-backend key descriptor shared by `CdpBrowserBackend`, `CefEngineBackend`,
/// `WkWebViewBackend`, `CdpViewportSurface`, and `ExtensionBridgeBackend`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedKeySpec {
    pub key: String,
    pub code: String,
    pub text: Option<String>,
    pub unmodified_text: Option<String>,
    pub windows_virtual_key_code: Option<u32>,
    pub mac_key_code: Option<u16>,
    pub modifiers: u8,
    pub is_enter: bool,
    pub is_printable: bool,
    pub needs_insert_text: bool,
}

fn parse_single_modifier_token(token: &str) -> Option<u8> {
    match token.trim().to_ascii_lowercase().as_str() {
        "alt" | "option" | "opt" => Some(1),
        "control" | "ctrl" => Some(2),
        "meta" | "cmd" | "command" | "super" | "win" | "os" => Some(4),
        "controlormeta" | "ctrlormeta" | "cmdorctrl" | "commandorcontrol" => {
            if cfg!(target_os = "macos") {
                Some(4)
            } else {
                Some(2)
            }
        }
        "shift" => Some(8),
        _ => None,
    }
}

/// Parses a list of modifier names (`Control`/`Ctrl`, `Meta`/`Cmd`/`Command`/`Super`,
/// `Alt`/`Option`, `Shift`) into a CDP modifier bitmask (`Alt=1, Control=2, Meta=4, Shift=8`).
pub fn parse_modifier_names(names: &[String]) -> Result<u8, BotBrowserError> {
    let mut mask: u8 = 0;
    for raw in names {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(BotBrowserError::Cdp(
                "modifier name cannot be empty".to_string(),
            ));
        }
        let bit = parse_single_modifier_token(trimmed).ok_or_else(|| {
            BotBrowserError::Cdp(format!(
                "unsupported key modifier '{trimmed}' (expected Alt, Control, Meta, or Shift)"
            ))
        })?;
        mask |= bit;
    }
    Ok(mask)
}

fn mac_ansi_letter_code(upper: char) -> Option<u16> {
    match upper {
        'A' => Some(0),
        'S' => Some(1),
        'D' => Some(2),
        'F' => Some(3),
        'H' => Some(4),
        'G' => Some(5),
        'Z' => Some(6),
        'X' => Some(7),
        'C' => Some(8),
        'V' => Some(9),
        'B' => Some(11),
        'Q' => Some(12),
        'W' => Some(13),
        'E' => Some(14),
        'R' => Some(15),
        'Y' => Some(16),
        'T' => Some(17),
        'O' => Some(31),
        'U' => Some(32),
        'I' => Some(34),
        'P' => Some(35),
        'L' => Some(37),
        'J' => Some(38),
        'K' => Some(40),
        'N' => Some(45),
        'M' => Some(46),
        _ => None,
    }
}

fn mac_ansi_digit_code(digit: char) -> Option<u16> {
    match digit {
        '0' => Some(29),
        '1' => Some(18),
        '2' => Some(19),
        '3' => Some(20),
        '4' => Some(21),
        '5' => Some(23),
        '6' => Some(22),
        '7' => Some(26),
        '8' => Some(28),
        '9' => Some(25),
        _ => None,
    }
}

fn resolve_ascii_punctuation(ch: char) -> Option<(&'static str, u32, u16, &'static str)> {
    match ch {
        '-' | '_' => Some(("Minus", 0xBD, 27, "-")),
        '=' | '+' => Some(("Equal", 0xBB, 24, "=")),
        '[' | '{' => Some(("BracketLeft", 0xDB, 33, "[")),
        ']' | '}' => Some(("BracketRight", 0xDD, 30, "]")),
        '\\' | '|' => Some(("Backslash", 0xDC, 42, "\\")),
        ';' | ':' => Some(("Semicolon", 0xBA, 41, ";")),
        '\'' | '"' => Some(("Quote", 0xDE, 39, "'")),
        '`' | '~' => Some(("Backquote", 0xC0, 50, "`")),
        ',' | '<' => Some(("Comma", 0xBC, 43, ",")),
        '.' | '>' => Some(("Period", 0xBE, 47, ".")),
        '/' | '?' => Some(("Slash", 0xBF, 44, "/")),
        '!' => Some(("Digit1", b'1' as u32, 18, "1")),
        '@' => Some(("Digit2", b'2' as u32, 19, "2")),
        '#' => Some(("Digit3", b'3' as u32, 20, "3")),
        '$' => Some(("Digit4", b'4' as u32, 21, "4")),
        '%' => Some(("Digit5", b'5' as u32, 23, "5")),
        '^' => Some(("Digit6", b'6' as u32, 22, "6")),
        '&' => Some(("Digit7", b'7' as u32, 26, "7")),
        '*' => Some(("Digit8", b'8' as u32, 28, "8")),
        '(' => Some(("Digit9", b'9' as u32, 25, "9")),
        ')' => Some(("Digit0", b'0' as u32, 29, "0")),
        _ => None,
    }
}

/// Resolves a key name or modifier chord (e.g. `"enter"`, `"Return"`, `"\n"`, `"Control+a"`,
/// `"Meta+Shift+Enter"`, `"Shift++"`) combined with `extra_modifiers` into a canonical
/// [`ResolvedKeySpec`].
pub fn resolve_key_chord(raw: &str, extra_modifiers: u8) -> Result<ResolvedKeySpec, BotBrowserError> {
    if raw.is_empty() {
        return Err(BotBrowserError::Cdp(
            "press_key requires a non-empty key name (e.g. 'Enter', 'Tab', 'Escape', 'Control+a')"
                .to_string(),
        ));
    }

    let mut modifiers = extra_modifiers & 0x0f;

    // Handle literal whitespace/control characters before trimming or chord splitting.
    if raw == " " {
        let suppress_text = (modifiers & 6) != 0;
        return Ok(ResolvedKeySpec {
            key: " ".into(),
            code: "Space".into(),
            text: (!suppress_text).then(|| " ".into()),
            unmodified_text: Some(" ".into()),
            windows_virtual_key_code: Some(32),
            mac_key_code: Some(49),
            modifiers,
            is_enter: false,
            is_printable: !suppress_text,
            needs_insert_text: false,
        });
    }
    if raw == "\r" || raw == "\n" || raw == "\r\n" {
        let suppress_text = (modifiers & 6) != 0;
        return Ok(ResolvedKeySpec {
            key: "Enter".into(),
            code: "Enter".into(),
            text: (!suppress_text).then(|| "\r".into()),
            unmodified_text: Some("\r".into()),
            windows_virtual_key_code: Some(13),
            mac_key_code: Some(36),
            modifiers,
            is_enter: true,
            is_printable: false,
            needs_insert_text: false,
        });
    }
    if raw == "\t" {
        return Ok(ResolvedKeySpec {
            key: "Tab".into(),
            code: "Tab".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(9),
            mac_key_code: Some(48),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        });
    }

    // Parse `+`-delimited modifier chords while preserving literal `"+"` and `"Shift++"`.
    let base_raw: &str = if raw == "+" {
        "+"
    } else if let Some(prefix) = raw.strip_suffix("++") {
        if prefix.trim().is_empty() {
            return Err(BotBrowserError::Cdp(format!(
                "invalid key chord '{raw}': missing modifier before '++'"
            )));
        }
        for part in prefix.split('+') {
            let bit = parse_single_modifier_token(part).ok_or_else(|| {
                BotBrowserError::Cdp(format!(
                    "unsupported modifier '{}' in key chord '{raw}'",
                    part.trim()
                ))
            })?;
            modifiers |= bit;
        }
        "+"
    } else if raw.contains('+') {
        let parts: Vec<&str> = raw.split('+').collect();
        let (mod_parts, last_part) = parts.split_at(parts.len() - 1);
        for part in mod_parts {
            let bit = parse_single_modifier_token(part).ok_or_else(|| {
                BotBrowserError::Cdp(format!(
                    "unsupported modifier '{}' in key chord '{raw}'",
                    part.trim()
                ))
            })?;
            modifiers |= bit;
        }
        let key_part = last_part[0];
        if key_part.is_empty() {
            return Err(BotBrowserError::Cdp(format!(
                "invalid key chord '{raw}': missing base key after '+'"
            )));
        }
        key_part
    } else {
        raw
    };

    if base_raw == " " {
        let suppress_text = (modifiers & 6) != 0;
        return Ok(ResolvedKeySpec {
            key: " ".into(),
            code: "Space".into(),
            text: (!suppress_text).then(|| " ".into()),
            unmodified_text: Some(" ".into()),
            windows_virtual_key_code: Some(32),
            mac_key_code: Some(49),
            modifiers,
            is_enter: false,
            is_printable: !suppress_text,
            needs_insert_text: false,
        });
    }
    if base_raw == "\r" || base_raw == "\n" || base_raw == "\r\n" {
        let suppress_text = (modifiers & 6) != 0;
        return Ok(ResolvedKeySpec {
            key: "Enter".into(),
            code: "Enter".into(),
            text: (!suppress_text).then(|| "\r".into()),
            unmodified_text: Some("\r".into()),
            windows_virtual_key_code: Some(13),
            mac_key_code: Some(36),
            modifiers,
            is_enter: true,
            is_printable: false,
            needs_insert_text: false,
        });
    }
    if base_raw == "\t" {
        return Ok(ResolvedKeySpec {
            key: "Tab".into(),
            code: "Tab".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(9),
            mac_key_code: Some(48),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        });
    }

    let trimmed = base_raw.trim();
    if trimmed.is_empty() {
        return Err(BotBrowserError::Cdp(format!(
            "invalid empty key specification '{raw}'"
        )));
    }

    let suppress_text = (modifiers & 6) != 0;
    let lower = trimmed.to_ascii_lowercase();
    let named: Option<ResolvedKeySpec> = match lower.as_str() {
        "enter" | "return" | "cr" | "lf" => Some(ResolvedKeySpec {
            key: "Enter".into(),
            code: "Enter".into(),
            text: (!suppress_text).then(|| "\r".into()),
            unmodified_text: Some("\r".into()),
            windows_virtual_key_code: Some(13),
            mac_key_code: Some(36),
            modifiers,
            is_enter: true,
            is_printable: false,
            needs_insert_text: false,
        }),
        "numpadenter" => Some(ResolvedKeySpec {
            key: "Enter".into(),
            code: "NumpadEnter".into(),
            text: (!suppress_text).then(|| "\r".into()),
            unmodified_text: Some("\r".into()),
            windows_virtual_key_code: Some(13),
            mac_key_code: Some(76),
            modifiers,
            is_enter: true,
            is_printable: false,
            needs_insert_text: false,
        }),
        "tab" => Some(ResolvedKeySpec {
            key: "Tab".into(),
            code: "Tab".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(9),
            mac_key_code: Some(48),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "escape" | "esc" => Some(ResolvedKeySpec {
            key: "Escape".into(),
            code: "Escape".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(27),
            mac_key_code: Some(53),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "backspace" | "bksp" => Some(ResolvedKeySpec {
            key: "Backspace".into(),
            code: "Backspace".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(8),
            mac_key_code: Some(51),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "delete" | "del" => Some(ResolvedKeySpec {
            key: "Delete".into(),
            code: "Delete".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(46),
            mac_key_code: Some(117),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "insert" | "ins" => Some(ResolvedKeySpec {
            key: "Insert".into(),
            code: "Insert".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(45),
            mac_key_code: Some(114),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "home" => Some(ResolvedKeySpec {
            key: "Home".into(),
            code: "Home".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(36),
            mac_key_code: Some(115),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "end" => Some(ResolvedKeySpec {
            key: "End".into(),
            code: "End".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(35),
            mac_key_code: Some(119),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "pageup" | "pgup" => Some(ResolvedKeySpec {
            key: "PageUp".into(),
            code: "PageUp".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(33),
            mac_key_code: Some(116),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "pagedown" | "pgdn" | "pgdown" => Some(ResolvedKeySpec {
            key: "PageDown".into(),
            code: "PageDown".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(34),
            mac_key_code: Some(121),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "arrowup" | "up" => Some(ResolvedKeySpec {
            key: "ArrowUp".into(),
            code: "ArrowUp".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(38),
            mac_key_code: Some(126),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "arrowdown" | "down" => Some(ResolvedKeySpec {
            key: "ArrowDown".into(),
            code: "ArrowDown".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(40),
            mac_key_code: Some(125),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "arrowleft" | "left" => Some(ResolvedKeySpec {
            key: "ArrowLeft".into(),
            code: "ArrowLeft".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(37),
            mac_key_code: Some(123),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "arrowright" | "right" => Some(ResolvedKeySpec {
            key: "ArrowRight".into(),
            code: "ArrowRight".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(39),
            mac_key_code: Some(124),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "space" | "spacebar" => Some(ResolvedKeySpec {
            key: " ".into(),
            code: "Space".into(),
            text: (!suppress_text).then(|| " ".into()),
            unmodified_text: Some(" ".into()),
            windows_virtual_key_code: Some(32),
            mac_key_code: Some(49),
            modifiers,
            is_enter: false,
            is_printable: !suppress_text,
            needs_insert_text: false,
        }),
        "shift" => Some(ResolvedKeySpec {
            key: "Shift".into(),
            code: "ShiftLeft".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(16),
            mac_key_code: Some(56),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "control" | "ctrl" => Some(ResolvedKeySpec {
            key: "Control".into(),
            code: "ControlLeft".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(17),
            mac_key_code: Some(59),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "alt" | "option" => Some(ResolvedKeySpec {
            key: "Alt".into(),
            code: "AltLeft".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(18),
            mac_key_code: Some(58),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "meta" | "cmd" | "command" | "super" => Some(ResolvedKeySpec {
            key: "Meta".into(),
            code: "MetaLeft".into(),
            text: None,
            unmodified_text: None,
            windows_virtual_key_code: Some(91),
            mac_key_code: Some(55),
            modifiers,
            is_enter: false,
            is_printable: false,
            needs_insert_text: false,
        }),
        "controlormeta" | "ctrlormeta" | "cmdorctrl" | "commandorcontrol" => {
            if cfg!(target_os = "macos") {
                Some(ResolvedKeySpec {
                    key: "Meta".into(),
                    code: "MetaLeft".into(),
                    text: None,
                    unmodified_text: None,
                    windows_virtual_key_code: Some(91),
                    mac_key_code: Some(55),
                    modifiers,
                    is_enter: false,
                    is_printable: false,
                    needs_insert_text: false,
                })
            } else {
                Some(ResolvedKeySpec {
                    key: "Control".into(),
                    code: "ControlLeft".into(),
                    text: None,
                    unmodified_text: None,
                    windows_virtual_key_code: Some(17),
                    mac_key_code: Some(59),
                    modifiers,
                    is_enter: false,
                    is_printable: false,
                    needs_insert_text: false,
                })
            }
        }
        "f1" | "f2" | "f3" | "f4" | "f5" | "f6" | "f7" | "f8" | "f9" | "f10" | "f11" | "f12" => {
            let num: u32 = lower[1..].parse().unwrap_or(1);
            let mac_f_codes: [u16; 12] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111];
            let key_label = format!("F{num}");
            Some(ResolvedKeySpec {
                key: key_label.clone(),
                code: key_label,
                text: None,
                unmodified_text: None,
                windows_virtual_key_code: Some(111 + num),
                mac_key_code: mac_f_codes.get((num - 1) as usize).copied(),
                modifiers,
                is_enter: false,
                is_printable: false,
                needs_insert_text: false,
            })
        }
        _ => None,
    };

    if let Some(spec) = named {
        return Ok(spec);
    }

    let mut chars = trimmed.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        if ch.is_ascii_alphabetic() {
            let upper = ch.to_ascii_uppercase();
            let lower_ch = ch.to_ascii_lowercase();
            return Ok(ResolvedKeySpec {
                key: ch.to_string(),
                code: format!("Key{upper}"),
                text: (!suppress_text).then(|| ch.to_string()),
                unmodified_text: Some(lower_ch.to_string()),
                windows_virtual_key_code: Some(upper as u32),
                mac_key_code: mac_ansi_letter_code(upper),
                modifiers,
                is_enter: false,
                is_printable: !suppress_text,
                needs_insert_text: false,
            });
        }
        if ch.is_ascii_digit() {
            return Ok(ResolvedKeySpec {
                key: ch.to_string(),
                code: format!("Digit{ch}"),
                text: (!suppress_text).then(|| ch.to_string()),
                unmodified_text: Some(ch.to_string()),
                windows_virtual_key_code: Some(ch as u32),
                mac_key_code: mac_ansi_digit_code(ch),
                modifiers,
                is_enter: false,
                is_printable: !suppress_text,
                needs_insert_text: false,
            });
        }
        if let Some((code_name, vk, mac_vk, unmod)) = resolve_ascii_punctuation(ch) {
            return Ok(ResolvedKeySpec {
                key: ch.to_string(),
                code: code_name.into(),
                text: (!suppress_text).then(|| ch.to_string()),
                unmodified_text: Some(unmod.into()),
                windows_virtual_key_code: Some(vk),
                mac_key_code: Some(mac_vk),
                modifiers,
                is_enter: false,
                is_printable: !suppress_text,
                needs_insert_text: false,
            });
        }
        if !ch.is_ascii() {
            return Ok(ResolvedKeySpec {
                key: ch.to_string(),
                code: ch.to_string(),
                text: (!suppress_text).then(|| ch.to_string()),
                unmodified_text: Some(ch.to_string()),
                windows_virtual_key_code: None,
                mac_key_code: None,
                modifiers,
                is_enter: false,
                is_printable: !suppress_text,
                needs_insert_text: !suppress_text,
            });
        }
    }

    Ok(ResolvedKeySpec {
        key: trimmed.to_string(),
        code: trimmed.to_string(),
        text: None,
        unmodified_text: None,
        windows_virtual_key_code: None,
        mac_key_code: None,
        modifiers,
        is_enter: false,
        is_printable: false,
        needs_insert_text: false,
    })
}

/// Formats a [`ResolvedKeySpec`] as a canonical modifier chord string (e.g. `"Control+Shift+a"`
/// or `"Enter"`), round-trippable through [`resolve_key_chord`].
pub fn format_key_chord_with_modifiers(spec: &ResolvedKeySpec) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if (spec.modifiers & 2) != 0 {
        parts.push("Control");
    }
    if (spec.modifiers & 1) != 0 {
        parts.push("Alt");
    }
    if (spec.modifiers & 8) != 0 {
        parts.push("Shift");
    }
    if (spec.modifiers & 4) != 0 {
        parts.push("Meta");
    }
    let base = if spec.key == " " {
        if parts.is_empty() { " " } else { "Space" }
    } else {
        spec.key.as_str()
    };
    if parts.is_empty() {
        base.to_string()
    } else {
        parts.push(base);
        parts.join("+")
    }
}

#[cfg(test)]
fn map_named_key(raw: &str) -> (String, String, Option<String>, Option<u32>) {
    match resolve_key_chord(raw, 0) {
        Ok(spec) => (spec.key, spec.code, spec.text, spec.windows_virtual_key_code),
        Err(_) => (raw.to_string(), raw.to_string(), None, None),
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
                                fingerprint_profiles: true,
                                host_file_dialogs: true,
                                profile_dir: None,
                                temporary_profile: false,
                                profile_fallback_reason: None,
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
                                fingerprint_profiles: true,
                                host_file_dialogs: true,
                                profile_dir: None,
                                temporary_profile: false,
                                profile_fallback_reason: None,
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

    #[test]
    fn download_origin_policy_allows_companion_hosts_and_preserves_blocklist_and_ssrf() {
        let policy = browser_policy::OriginPolicyConfig {
            allowlist: vec!["gemini.google.com".to_string()],
            blocklist: vec!["evil.usercontent.google.com".to_string()],
            ..Default::default()
        };

        // Companion download host from approved `gemini.google.com` is permitted.
        let allowed = validate_and_canonicalize_download_url(
            "https://contribution.usercontent.google.com/dl/video.mp4",
            Some("https://gemini.google.com/app"),
            Some(&policy),
            &[],
        )
        .expect("companion host for approved google.com origin must be allowed");
        assert_eq!(
            allowed.0,
            "https://contribution.usercontent.google.com/dl/video.mp4"
        );

        // Explicit blocklist MUST still deny even for a companion host!
        let blocked = validate_and_canonicalize_download_url(
            "https://evil.usercontent.google.com/dl/video.mp4",
            Some("https://gemini.google.com/app"),
            Some(&policy),
            &[],
        )
        .expect_err("blocklist must always take precedence over companion host matching");
        assert!(matches!(
            blocked,
            BotBrowserError::OriginDenied { ref code, .. } if code == "explicit_blocklist"
        ));

        // IMDS / SSRF MUST still deny!
        let ssrf = validate_and_canonicalize_download_url(
            "http://169.254.169.254/latest/meta-data/",
            Some("https://gemini.google.com/app"),
            Some(&policy),
            &[],
        )
        .expect_err("SSRF IMDS must always be denied");
        assert!(matches!(
            ssrf,
            BotBrowserError::OriginDenied { ref code, .. } if code == "private_or_metadata_network"
        ));

        // Unrelated third-party host still requires approval!
        let third_party = validate_and_canonicalize_download_url(
            "https://unapproved.attacker.org/file.zip",
            Some("https://gemini.google.com/app"),
            Some(&policy),
            &[],
        )
        .expect_err("unrelated third-party host must still require approval");
        assert!(matches!(
            third_party,
            BotBrowserError::OriginApprovalRequired { ref host, .. }
                if host == "unapproved.attacker.org"
        ));
    }

    #[test]
    fn unsafe_data_download_url_and_input_guard_helpers_classify_accurately() {
        assert!(is_unsafe_data_download_url("data:text/html;base64,PGh0bWw+"));
        assert!(is_unsafe_data_download_url("data:image/svg+xml,<svg/>"));
        assert!(is_unsafe_data_download_url(
            "data:application/x-apple-diskimage;base64,AAAA"
        ));
        assert!(!is_unsafe_data_download_url("data:video/mp4;base64,AAAA"));
        assert!(!is_unsafe_data_download_url(
            "data:application/zip;base64,UEsDBA=="
        ));

        assert!(is_transient_input_target_changed_error(
            &BotBrowserError::Cdp(
                "CEF CDP Input.dispatchMouseEvent: Input target changed or could not be verified."
                    .to_string()
            )
        ));
        assert!(!is_transient_input_target_changed_error(
            &BotBrowserError::Cdp("CEF CDP DOM.querySelector: node not found".to_string())
        ));
    }

    #[tokio::test]
    async fn cdp_trigger_browser_download_enforces_policy_and_triggers_in_page_anchor() {
        let transport = Arc::new(RecordingCdpTransport::new());
        let policy = browser_policy::OriginPolicyConfig {
            allowlist: vec!["gemini.google.com".to_string()],
            ..Default::default()
        };
        let backend = CdpBrowserBackend::new_mock(transport.clone()).with_origin_policy(policy);

        // Dangerous filename, disallowed schemes, and unsafe data: HTML must be blocked before CDP.
        assert!(
            backend
                .trigger_browser_download("https://gemini.google.com/a.dmg", Some("a.dmg"))
                .await
                .is_err()
        );
        assert!(
            backend
                .trigger_browser_download("javascript:alert(1)", None)
                .await
                .is_err()
        );
        assert!(
            backend
                .trigger_browser_download("file:///etc/passwd", None)
                .await
                .is_err()
        );
        assert!(
            backend
                .trigger_browser_download("data:text/html;base64,PGh0bWw+", None)
                .await
                .is_err()
        );
        assert!(
            transport.calls.lock().unwrap().is_empty(),
            "rejected download triggers must never dispatch CDP Runtime.evaluate"
        );

        // Allowed blob: and safe data: downloads dispatch Runtime.evaluate without forbidden userGesture.
        backend
            .trigger_browser_download(
                "blob:https://gemini.google.com/550e8400-e29b-41d4-a716-446655440000",
                Some("project.zip"),
            )
            .await
            .expect("allowed blob download must succeed");
        backend
            .trigger_browser_download("data:application/zip;base64,UEsDBA==", Some("a.zip"))
            .await
            .expect("safe data:zip download must succeed");

        let calls = transport.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "Runtime.evaluate");
        assert_eq!(calls[0].1.get("returnByValue").and_then(Value::as_bool), Some(true));
        assert!(calls[0].1.get("userGesture").is_none());
        let expr = calls[0].1.get("expression").and_then(Value::as_str).unwrap_or("");
        assert!(expr.contains("project.zip") && expr.contains("blob:https://gemini.google.com/"));
    }
}


