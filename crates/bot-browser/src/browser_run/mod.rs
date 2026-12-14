//! Sandboxed multi-step browser workflow execution engine (`browser_run`) with Hard-Stop Output
//! Quarantine, per-step `BrowserRunGuard` hooks, conditional `if_visible` / `if_var`, bounded
//! `for_each` iteration, variable capture (`save_as` / `{{var}}`), real popup/dialog receipts,
//! compact round-end status summary, and `BrowserActionTrace` distillation recording.

use std::collections::{BTreeMap, HashMap};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::script_app::BrowserActionTrace;
use crate::snapshot_v2::SnapshotCaptureOptions;
use crate::types::{
    BotBrowserError, BrowserSnapshot, BrowserTransientEvent, SemanticLocator, TakeoverReason,
    WaitElementState,
};

mod engine;
mod steps;
pub use engine::BrowserRunEngine;

/// Upper bound on top-level steps accepted in a single `browser_run` call.
pub const MAX_BROWSER_RUN_STEPS: usize = 50;

/// Hard upper bound on iterations executed by a single `ForEach` step.
pub const MAX_FOR_EACH_ITERATIONS: usize = 25;

/// Maximum nesting depth for control-flow blocks (`ForEach` / `IfVar`).
pub const MAX_CONTROL_FLOW_DEPTH: usize = 4;

fn default_for_each_item_var() -> String {
    "item".to_string()
}

/// Structured reason for immediately aborting a `browser_run` workflow and quarantining output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HardStopKind {
    Takeover(TakeoverReason),
    UserControl {
        #[serde(default)]
        origin: String,
        reason: String,
    },
    PermissionPrompt {
        #[serde(default)]
        origin: String,
        permission: String,
    },
    DialogBlocked {
        #[serde(default)]
        origin: String,
        dialog_type: String,
        message: String,
    },
}

impl HardStopKind {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Takeover(reason) => reason.code(),
            Self::UserControl { .. } => "USER_CONTROL_ACTIVE",
            Self::PermissionPrompt { .. } => "PERMISSION_PROMPT",
            Self::DialogBlocked { .. } => "DIALOG_BLOCKED",
        }
    }
}

/// Owned hard-stop guidance emitted once when a takeover, user handoff, permission prompt, or
/// blocking dialog interrupts a workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardStopReceipt {
    pub code: String,
    pub reason: HardStopKind,
    pub step_index: usize,
    pub step_name: String,
    pub guidance: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_url: Option<String>,
}

/// Final drained output from [`HardStopQuarantine`].
#[derive(Debug, Clone, PartialEq)]
pub enum QuarantineOutput {
    Completed {
        logs: Vec<String>,
        receipts: Vec<ActionReceipt>,
    },
    HardStopped(HardStopReceipt),
}

/// Buffers workflow logs and step receipts until completion so a mid-run hard stop can discard
/// all partial business logs and emit ONLY the first owned hard-stop guidance once.
#[derive(Debug, Clone, Default)]
pub struct HardStopQuarantine {
    buffered_logs: Vec<String>,
    buffered_receipts: Vec<ActionReceipt>,
    hard_stop: Option<HardStopReceipt>,
}

impl HardStopQuarantine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_log(&mut self, line: impl Into<String>) {
        if self.hard_stop.is_none() {
            self.buffered_logs.push(line.into());
        }
    }

    pub fn push_receipt(&mut self, receipt: ActionReceipt) {
        if self.hard_stop.is_none() {
            self.buffered_receipts.push(receipt);
        }
    }

    /// Records the first hard-stop receipt and immediately drops all buffered logs and receipts.
    /// Subsequent hard-stop calls are ignored so the agent sees the owned guidance exactly once.
    pub fn mark_hard_stop(&mut self, receipt: HardStopReceipt) {
        if self.hard_stop.is_none() {
            self.buffered_logs.clear();
            self.buffered_receipts.clear();
            self.hard_stop = Some(receipt);
        }
    }

    pub fn is_hard_stopped(&self) -> bool {
        self.hard_stop.is_some()
    }

    pub fn hard_stop(&self) -> Option<&HardStopReceipt> {
        self.hard_stop.as_ref()
    }

    pub fn into_output(self) -> QuarantineOutput {
        match self.hard_stop {
            Some(receipt) => QuarantineOutput::HardStopped(receipt),
            None => QuarantineOutput::Completed {
                logs: self.buffered_logs,
                receipts: self.buffered_receipts,
            },
        }
    }
}

/// Structured per-step execution receipt returned by [`BrowserRunEngine::execute`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionReceipt {
    pub step_index: usize,
    pub action: String,
    pub ok: bool,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_var: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub popups: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transient_events: Vec<BrowserTransientEvent>,
}

/// Error-handling policy for an individual [`BrowserRunStep`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserRunStepErrorPolicy {
    #[default]
    Abort,
    Continue,
    RetryOnce,
}

/// Typed, policy-enforced step actions supported by [`BrowserRunEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BrowserRunStepAction {
    Navigate {
        url: String,
    },
    GoBack,
    GoForward,
    Reload,
    Fill {
        locator: SemanticLocator,
        value: String,
        #[serde(default)]
        is_secret: bool,
    },
    Click {
        locator: SemanticLocator,
    },
    DblClick {
        locator: SemanticLocator,
    },
    RightClick {
        locator: SemanticLocator,
    },
    ClickCoords {
        x: f64,
        y: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        button: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        click_count: Option<u8>,
    },
    Hover {
        locator: SemanticLocator,
    },
    Drag {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<SemanticLocator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<SemanticLocator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_y: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_y: Option<f64>,
    },
    SelectOption {
        locator: SemanticLocator,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
    },
    PressKey {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        locator: Option<SemanticLocator>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<String>,
    },
    Scroll {
        #[serde(default)]
        delta_x: f64,
        #[serde(default)]
        delta_y: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        locator: Option<SemanticLocator>,
    },
    PasteRich {
        locator: SemanticLocator,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        html: Option<String>,
    },
    UploadFiles {
        locator: SemanticLocator,
        paths: Vec<String>,
    },
    HandleDialog {
        accept: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_text: Option<String>,
    },
    WaitForSelector {
        locator: SemanticLocator,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    WaitForSelectorState {
        locator: SemanticLocator,
        #[serde(default)]
        state: WaitElementState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    WaitForUrl {
        pattern: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    WaitForText {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    WaitForFunction {
        expression: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        polling_ms: Option<u64>,
    },
    WaitForDownload {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    WaitForPopup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        #[serde(default)]
        auto_switch: bool,
    },
    WaitForNetworkIdle {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idle_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    ExtractText {
        locator: SemanticLocator,
    },
    EvalReadonly {
        expression: String,
    },
    PageFetch {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        method: Option<String>,
        #[serde(default)]
        headers: HashMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    AssertVisible {
        locator: SemanticLocator,
    },
    AssertText {
        locator: SemanticLocator,
        expected: String,
        #[serde(default)]
        exact: bool,
    },
    Snapshot {
        #[serde(default)]
        options: SnapshotCaptureOptions,
    },
    Screenshot {
        #[serde(default)]
        full_page: bool,
    },
    NewTab {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    SwitchTab {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    CloseTab {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_id: Option<String>,
    },
    ForEach {
        items_var: String,
        #[serde(default = "default_for_each_item_var")]
        item_var: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index_var: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_iterations: Option<usize>,
        steps: Vec<BrowserRunStep>,
    },
    IfVar {
        var: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        equals: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contains: Option<String>,
        #[serde(default)]
        negate: bool,
        then_steps: Vec<BrowserRunStep>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        else_steps: Vec<BrowserRunStep>,
    },
}

impl BrowserRunStepAction {
    pub fn action_name(&self) -> &'static str {
        match self {
            Self::Navigate { .. } => "navigate",
            Self::GoBack => "go_back",
            Self::GoForward => "go_forward",
            Self::Reload => "reload",
            Self::Fill { .. } => "fill",
            Self::Click { .. } => "click",
            Self::DblClick { .. } => "dbl_click",
            Self::RightClick { .. } => "right_click",
            Self::ClickCoords { .. } => "click_coords",
            Self::Hover { .. } => "hover",
            Self::Drag { .. } => "drag",
            Self::SelectOption { .. } => "select_option",
            Self::PressKey { .. } => "press_key",
            Self::Scroll { .. } => "scroll",
            Self::PasteRich { .. } => "paste_rich",
            Self::UploadFiles { .. } => "upload_files",
            Self::HandleDialog { .. } => "handle_dialog",
            Self::WaitForSelector { .. } => "wait_for_selector",
            Self::WaitForSelectorState { .. } => "wait_for_selector_state",
            Self::WaitForUrl { .. } => "wait_for_url",
            Self::WaitForText { .. } => "wait_for_text",
            Self::WaitForFunction { .. } => "wait_for_function",
            Self::WaitForDownload { .. } => "wait_for_download",
            Self::WaitForPopup { .. } => "wait_for_popup",
            Self::WaitForNetworkIdle { .. } => "wait_for_network_idle",
            Self::ExtractText { .. } => "extract_text",
            Self::EvalReadonly { .. } => "eval_readonly",
            Self::PageFetch { .. } => "page_fetch",
            Self::AssertVisible { .. } => "assert_visible",
            Self::AssertText { .. } => "assert_text",
            Self::Snapshot { .. } => "snapshot",
            Self::Screenshot { .. } => "screenshot",
            Self::NewTab { .. } => "new_tab",
            Self::SwitchTab { .. } => "switch_tab",
            Self::CloseTab { .. } => "close_tab",
            Self::ForEach { .. } => "for_each",
            Self::IfVar { .. } => "if_var",
        }
    }

    pub fn is_mutating(&self) -> bool {
        matches!(
            self,
            Self::Navigate { .. }
                | Self::GoBack
                | Self::GoForward
                | Self::Reload
                | Self::Fill { .. }
                | Self::Click { .. }
                | Self::DblClick { .. }
                | Self::RightClick { .. }
                | Self::ClickCoords { .. }
                | Self::Drag { .. }
                | Self::SelectOption { .. }
                | Self::PressKey { .. }
                | Self::PasteRich { .. }
                | Self::UploadFiles { .. }
                | Self::HandleDialog { .. }
                | Self::NewTab { .. }
                | Self::CloseTab { .. }
        )
    }

    pub fn is_navigation(&self) -> bool {
        matches!(
            self,
            Self::Navigate { .. } | Self::GoBack | Self::GoForward | Self::Reload
        )
    }

    pub fn default_status_label(&self) -> String {
        match self {
            Self::Navigate { .. } => "Navigating to page".to_string(),
            Self::GoBack => "Navigating back".to_string(),
            Self::GoForward => "Navigating forward".to_string(),
            Self::Reload => "Reloading page".to_string(),
            Self::Fill { .. } => "Filling field".to_string(),
            Self::Click { .. } => "Clicking element".to_string(),
            Self::DblClick { .. } => "Double-clicking element".to_string(),
            Self::RightClick { .. } => "Right-clicking element".to_string(),
            Self::ClickCoords { .. } => "Clicking coordinates".to_string(),
            Self::Hover { .. } => "Hovering element".to_string(),
            Self::Drag { .. } => "Dragging element".to_string(),
            Self::SelectOption { .. } => "Selecting option".to_string(),
            Self::PressKey { key, modifiers, .. } => {
                if modifiers.is_empty() {
                    format!("Pressing {key}")
                } else {
                    format!("Pressing {}+{key}", modifiers.join("+"))
                }
            }
            Self::Scroll { .. } => "Scrolling page".to_string(),
            Self::PasteRich { .. } => "Pasting rich content".to_string(),
            Self::UploadFiles { .. } => "Uploading files".to_string(),
            Self::HandleDialog { accept, .. } => {
                if *accept {
                    "Accepting dialog".to_string()
                } else {
                    "Dismissing dialog".to_string()
                }
            }
            Self::WaitForSelector { .. } | Self::WaitForSelectorState { .. } => {
                "Waiting for element".to_string()
            }
            Self::WaitForUrl { .. } => "Waiting for URL".to_string(),
            Self::WaitForText { .. } => "Waiting for text".to_string(),
            Self::WaitForFunction { .. } => "Waiting for condition".to_string(),
            Self::WaitForDownload { .. } => "Waiting for download".to_string(),
            Self::WaitForPopup { .. } => "Waiting for popup".to_string(),
            Self::WaitForNetworkIdle { .. } => "Waiting for network idle".to_string(),
            Self::ExtractText { .. } => "Reading text".to_string(),
            Self::EvalReadonly { .. } => "Evaluating read-only query".to_string(),
            Self::PageFetch { .. } => "Fetching endpoint".to_string(),
            Self::AssertVisible { .. } => "Verifying visibility".to_string(),
            Self::AssertText { .. } => "Verifying text".to_string(),
            Self::Snapshot { .. } => "Capturing page snapshot".to_string(),
            Self::Screenshot { .. } => "Capturing screenshot".to_string(),
            Self::NewTab { .. } => "Opening tab".to_string(),
            Self::SwitchTab { .. } => "Switching tab".to_string(),
            Self::CloseTab { .. } => "Closing tab".to_string(),
            Self::ForEach { .. } => "Iterating items".to_string(),
            Self::IfVar { .. } => "Evaluating branch".to_string(),
        }
    }
}

/// One step in a [`BrowserRunRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserRunStep {
    #[serde(flatten)]
    pub action: BrowserRunStepAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_visible: Option<SemanticLocator>,
    #[serde(default)]
    pub on_error: BrowserRunStepErrorPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_as: Option<String>,
}

/// Composable multi-step browser workflow request executed in a single tool round.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserRunRequest {
    pub steps: Vec<BrowserRunStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_snapshot: Option<SnapshotCaptureOptions>,
    #[serde(default)]
    pub record_trace: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<usize>,
}

/// Complete outcome of executing a [`BrowserRunRequest`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserRunResult {
    pub ok: bool,
    pub completed_steps: usize,
    pub total_steps: usize,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_stop: Option<HardStopReceipt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub receipts: Vec<ActionReceipt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_snapshot: Option<BrowserSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_screenshot_png_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_trace: Option<BrowserActionTrace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_status_line: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Metadata describing one accessible tab visible to [`BrowserRunEngine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserRunTabInfo {
    pub tab_id: String,
    pub label: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opener_tab_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cef_tab_id: Option<u64>,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub opened_by: crate::page_ledger::PageOrigin,
}

/// Flexible selector for switching or closing tabs inside [`BrowserRunEngine`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserRunTabQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Live resolved tab returned by [`BrowserRunTabHost`] so [`BrowserRunEngine`] can switch its
/// active [`crate::backend::BrowserSessionBackend`] mid-run across CEF, WKWebView, or CDP tabs.
#[derive(Clone)]
pub struct ResolvedRunTab {
    pub info: BrowserRunTabInfo,
    pub backend: std::sync::Arc<dyn crate::backend::BrowserSessionBackend>,
}

/// Multi-tab host bridge enabling [`BrowserRunEngine`] to enumerate, open, adopt popups, focus,
/// switch backends, and close tabs across any underlying browser engine (CEF, WKWebView, CDP).
#[async_trait]
pub trait BrowserRunTabHost: Send + Sync {
    async fn list_tabs(&self) -> Vec<BrowserRunTabInfo>;

    async fn open_tab(&self, url: Option<&str>) -> Result<ResolvedRunTab, BotBrowserError>;

    async fn switch_tab(
        &self,
        query: &BrowserRunTabQuery,
    ) -> Result<ResolvedRunTab, BotBrowserError>;

    async fn close_tab(
        &self,
        query: &BrowserRunTabQuery,
    ) -> Result<BrowserRunTabInfo, BotBrowserError>;

    async fn adopt_popup(
        &self,
        opener_tab_id: &str,
        popup: &crate::types::PopupEvent,
    ) -> Option<ResolvedRunTab> {
        let _ = (opener_tab_id, popup);
        None
    }

    async fn on_active_tab_changed(&self, _tab: &ResolvedRunTab) {}
}

/// Decision returned by [`BrowserRunGuard::before_step`] and [`BrowserRunGuard::after_step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardDecision {
    Allow,
    HardStop(HardStopReceipt),
}

/// Per-step host security guard hook enabling `gpui_telegram_agent` to run
/// `pre_action_block_payment_or_captcha`, `post_action_host_enforce_and_record`, user-takeover
/// checks, and live UI cursor/status updates on EVERY step inside `browser_run` and `browser_code`.
#[async_trait]
pub trait BrowserRunGuard: Send + Sync {
    async fn before_step(
        &self,
        step_index: usize,
        step: &BrowserRunStep,
        is_mutating: bool,
    ) -> Result<GuardDecision, BotBrowserError> {
        let _ = (step_index, step, is_mutating);
        Ok(GuardDecision::Allow)
    }

    async fn after_step(
        &self,
        step_index: usize,
        step: &BrowserRunStep,
        is_navigation: bool,
        is_mutating: bool,
        receipt: &ActionReceipt,
    ) -> Result<GuardDecision, BotBrowserError> {
        let _ = (step_index, step, is_navigation, is_mutating, receipt);
        Ok(GuardDecision::Allow)
    }

    async fn on_action_status(
        &self,
        _step_index: usize,
        _label: &str,
        _x: Option<f64>,
        _y: Option<f64>,
    ) {
    }

    /// Lightweight cooperative cancellation/user-takeover check polled inside long waits
    /// (`WaitForUrl`, `WaitForNetworkIdle`, `waitForLoadState`). Returns `true` when execution
    /// must stop immediately.
    async fn is_cancelled(&self) -> bool {
        false
    }
}

/// Default pass-through guard for direct library callers and unit tests.
pub struct NoopBrowserRunGuard;

#[async_trait]
impl BrowserRunGuard for NoopBrowserRunGuard {}
