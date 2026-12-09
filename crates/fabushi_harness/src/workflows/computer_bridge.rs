//! Zero-Token Desktop & Software Automation Bridge (`ComputerScriptApp` + `WorkflowComputerBackend`).
//!
//! Provides a first-class deterministic Layer-1 abstraction for desktop/software automation
//! (`RunOp::ComputerScript`) running strictly at **0 LLM tokens**:
//! - Parameterized `{{ param }}` / `{{ $params.param }}` templates across app names, window titles,
//!   element labels, text inputs, verification predicates, and URLs.
//! - Pluggable [`WorkflowComputerBackend`] trait wired in Layer 2/3 to real native / remote CUA 2.0
//!   providers (background-first window & AX dispatch, fail-closed on kill-switch / permission denial).
//! - Clean `HumanCheckpoint` (`PausedCheckpoint` -> `WorkflowRunStatus::PausedForTakeover`) whenever
//!   OS permission, screen lock, or kill-switch blocks execution (NEVER fake success, NEVER bypass).

use std::collections::BTreeMap;
use std::path::PathBuf;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::workflows::browser_bridge::ExecutionSurface;
use crate::workflows::model::TakeoverRequest;

/// Current schema version for [`ComputerScriptApp`].
pub const COMPUTER_SCRIPT_SCHEMA_VERSION: u32 = 1;

fn default_computer_schema_version() -> u32 {
    COMPUTER_SCRIPT_SCHEMA_VERSION
}

fn default_app_version() -> String {
    "1.0.0".to_string()
}

fn default_wait_window_ms() -> u64 {
    5_000
}

fn default_true() -> bool {
    true
}

/// Typed input parameter accepted by a [`ComputerScriptApp`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerParameter {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    #[serde(default)]
    pub is_secret: bool,
}

/// Deterministic zero-token desktop/software automation step executed by [`WorkflowComputerBackend`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ComputerStep {
    LaunchApp {
        app_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bundle_id: Option<String>,
        #[serde(default)]
        args: Vec<String>,
    },
    FocusApp {
        app_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_title: Option<String>,
    },
    FindWindow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title_contains: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_as: Option<String>,
    },
    WaitWindow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title_contains: Option<String>,
        #[serde(default = "default_wait_window_ms")]
        timeout_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_as: Option<String>,
    },
    ClickElement {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        element_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    PressElement {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        element_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    SetElementValue {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        element_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        value_template: String,
    },
    ClickPoint {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        x: f64,
        y: f64,
    },
    DoubleClick {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        x: f64,
        y: f64,
    },
    RightClick {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        x: f64,
        y: f64,
    },
    MoveCursor {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        x: f64,
        y: f64,
    },
    Scroll {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        delta_x: f64,
        delta_y: f64,
    },
    Drag {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
    },
    TypeText {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        text_template: String,
        #[serde(default)]
        press_enter: bool,
    },
    PressKey {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        key: String,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    Hotkey {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        keys: Vec<String>,
    },
    WaitMs {
        ms: u64,
    },
    VerifyState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect_title_contains: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect_text_contains: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect_element_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_as: Option<String>,
    },
    CaptureScreenshot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_as: Option<String>,
    },
    OpenUrl {
        url_template: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_name: Option<String>,
    },
}

/// Reusable, parameterized, strictly zero-token desktop/software automation app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComputerScriptApp {
    #[serde(default = "default_computer_schema_version")]
    pub schema_version: u32,
    pub app_id: String,
    #[serde(default)]
    pub slug: String,
    pub name: String,
    #[serde(default = "default_app_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_node_id: Option<String>,
    #[serde(default = "default_true")]
    pub background_preferred: bool,
    #[serde(default)]
    pub parameters: Vec<ComputerParameter>,
    pub steps: Vec<ComputerStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_trace_summary: Option<String>,
}

impl ComputerScriptApp {
    /// Returns a cloned [`ComputerScriptApp`] with `{{ param }}` and `{{ $params.param }}`
    /// placeholders resolved using `params` (falling back to parameter `default_value`).
    pub fn render_with_params(&self, params: &BTreeMap<String, String>) -> Self {
        let mut effective = BTreeMap::new();
        for p in &self.parameters {
            if let Some(ref def) = p.default_value {
                effective.insert(p.name.clone(), def.clone());
            }
        }
        for (k, v) in params {
            effective.insert(k.clone(), v.clone());
        }

        let mut cloned = self.clone();
        cloned.target_app = cloned
            .target_app
            .as_deref()
            .map(|s| resolve_computer_param_template(s, &effective));
        cloned.target_bundle_id = cloned
            .target_bundle_id
            .as_deref()
            .map(|s| resolve_computer_param_template(s, &effective));
        cloned.computer_node_id = cloned
            .computer_node_id
            .as_deref()
            .map(|s| resolve_computer_param_template(s, &effective));
        cloned.steps = cloned
            .steps
            .iter()
            .map(|s| s.render_with_params(&effective))
            .collect();
        cloned
    }
}

impl ComputerStep {
    /// Resolves `{{ param }}` and `{{ $params.param }}` placeholders in this step's string fields.
    pub fn render_with_params(&self, params: &BTreeMap<String, String>) -> Self {
        let r = |s: &str| resolve_computer_param_template(s, params);
        let ro = |o: &Option<String>| o.as_deref().map(r);

        match self {
            Self::LaunchApp {
                app_name,
                bundle_id,
                args,
            } => Self::LaunchApp {
                app_name: r(app_name),
                bundle_id: ro(bundle_id),
                args: args.iter().map(|a| r(a)).collect(),
            },
            Self::FocusApp {
                app_name,
                window_title,
            } => Self::FocusApp {
                app_name: r(app_name),
                window_title: ro(window_title),
            },
            Self::FindWindow {
                app_name,
                title_contains,
                save_as,
            } => Self::FindWindow {
                app_name: ro(app_name),
                title_contains: ro(title_contains),
                save_as: save_as.clone(),
            },
            Self::WaitWindow {
                app_name,
                title_contains,
                timeout_ms,
                save_as,
            } => Self::WaitWindow {
                app_name: ro(app_name),
                title_contains: ro(title_contains),
                timeout_ms: *timeout_ms,
                save_as: save_as.clone(),
            },
            Self::ClickElement {
                window_id,
                element_id,
                role,
                label,
                title,
            } => Self::ClickElement {
                window_id: ro(window_id),
                element_id: ro(element_id),
                role: ro(role),
                label: ro(label),
                title: ro(title),
            },
            Self::PressElement {
                window_id,
                element_id,
                role,
                label,
                title,
            } => Self::PressElement {
                window_id: ro(window_id),
                element_id: ro(element_id),
                role: ro(role),
                label: ro(label),
                title: ro(title),
            },
            Self::SetElementValue {
                window_id,
                element_id,
                role,
                label,
                value_template,
            } => Self::SetElementValue {
                window_id: ro(window_id),
                element_id: ro(element_id),
                role: ro(role),
                label: ro(label),
                value_template: r(value_template),
            },
            Self::ClickPoint { window_id, x, y } => Self::ClickPoint {
                window_id: ro(window_id),
                x: *x,
                y: *y,
            },
            Self::DoubleClick { window_id, x, y } => Self::DoubleClick {
                window_id: ro(window_id),
                x: *x,
                y: *y,
            },
            Self::RightClick { window_id, x, y } => Self::RightClick {
                window_id: ro(window_id),
                x: *x,
                y: *y,
            },
            Self::MoveCursor { window_id, x, y } => Self::MoveCursor {
                window_id: ro(window_id),
                x: *x,
                y: *y,
            },
            Self::Scroll {
                window_id,
                x,
                y,
                delta_x,
                delta_y,
            } => Self::Scroll {
                window_id: ro(window_id),
                x: *x,
                y: *y,
                delta_x: *delta_x,
                delta_y: *delta_y,
            },
            Self::Drag {
                window_id,
                from_x,
                from_y,
                to_x,
                to_y,
            } => Self::Drag {
                window_id: ro(window_id),
                from_x: *from_x,
                from_y: *from_y,
                to_x: *to_x,
                to_y: *to_y,
            },
            Self::TypeText {
                window_id,
                text_template,
                press_enter,
            } => Self::TypeText {
                window_id: ro(window_id),
                text_template: r(text_template),
                press_enter: *press_enter,
            },
            Self::PressKey {
                window_id,
                key,
                modifiers,
            } => Self::PressKey {
                window_id: ro(window_id),
                key: r(key),
                modifiers: modifiers.iter().map(|m| r(m)).collect(),
            },
            Self::Hotkey { window_id, keys } => Self::Hotkey {
                window_id: ro(window_id),
                keys: keys.iter().map(|k| r(k)).collect(),
            },
            Self::WaitMs { ms } => Self::WaitMs { ms: *ms },
            Self::VerifyState {
                window_id,
                expect_title_contains,
                expect_text_contains,
                expect_element_label,
                save_as,
            } => Self::VerifyState {
                window_id: ro(window_id),
                expect_title_contains: ro(expect_title_contains),
                expect_text_contains: ro(expect_text_contains),
                expect_element_label: ro(expect_element_label),
                save_as: save_as.clone(),
            },
            Self::CaptureScreenshot {
                window_id,
                name,
                save_as,
            } => Self::CaptureScreenshot {
                window_id: ro(window_id),
                name: ro(name),
                save_as: save_as.clone(),
            },
            Self::OpenUrl {
                url_template,
                app_name,
            } => Self::OpenUrl {
                url_template: r(url_template),
                app_name: ro(app_name),
            },
        }
    }
}

/// Resolves `{{ param }}` and `{{ $params.param }}` templates deterministically without LLM calls.
pub fn resolve_computer_param_template(template: &str, params: &BTreeMap<String, String>) -> String {
    if !template.contains("{{") || params.is_empty() {
        return template.to_string();
    }
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let expr = after[..end].trim();
        let key = expr.strip_prefix("$params.").unwrap_or(expr);
        if let Some(val) = params.get(key) {
            out.push_str(val);
        } else {
            out.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// Terminal or checkpoint status returned by [`WorkflowComputerBackend::run_computer_script`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerWorkflowStatus {
    Completed,
    PausedCheckpoint,
    Failed,
}

/// Structured execution request passed to [`WorkflowComputerBackend::run_computer_script`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComputerRunRequest {
    pub run_id: String,
    pub workflow_id: String,
    pub node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_node_id: Option<String>,
    #[serde(default)]
    pub surface: ExecutionSurface,
    pub app: ComputerScriptApp,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default = "default_true")]
    pub auto_checkpoint_on_blocked: bool,
    /// Optional resume offset when continuing after a [`TakeoverRequest`] pause.
    #[serde(default)]
    pub start_step_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_dir: Option<PathBuf>,
}

/// Structured outcome returned by [`WorkflowComputerBackend::run_computer_script`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComputerRunOutcome {
    pub status: ComputerWorkflowStatus,
    #[serde(default)]
    pub outputs: Value,
    #[serde(default)]
    pub step_traces: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<TakeoverRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ComputerRunOutcome {
    pub fn completed(
        outputs: Value,
        step_traces: Vec<Value>,
        screenshot_path: Option<String>,
    ) -> Self {
        Self {
            status: ComputerWorkflowStatus::Completed,
            outputs,
            step_traces,
            screenshot_path,
            checkpoint: None,
            error: None,
        }
    }

    pub fn paused_checkpoint(checkpoint: TakeoverRequest, step_traces: Vec<Value>) -> Self {
        let screenshot_path = checkpoint.screenshot_path.clone();
        Self {
            status: ComputerWorkflowStatus::PausedCheckpoint,
            outputs: Value::Null,
            step_traces,
            screenshot_path,
            checkpoint: Some(checkpoint),
            error: None,
        }
    }

    pub fn failed(
        error: impl Into<String>,
        step_traces: Vec<Value>,
        screenshot_path: Option<String>,
    ) -> Self {
        Self {
            status: ComputerWorkflowStatus::Failed,
            outputs: Value::Null,
            step_traces,
            screenshot_path,
            checkpoint: None,
            error: Some(error.into()),
        }
    }
}

/// Pluggable zero-token desktop/software execution backend wired to real native / remote CUA 2.0.
///
/// Implementations MUST honor `dry_run` (verify permissions/readiness without side effects),
/// enforce local/bot computer-control kill-switches fail-closed, and NEVER fabricate success.
#[async_trait]
pub trait WorkflowComputerBackend: Send + Sync {
    async fn run_computer_script(
        &self,
        req: &ComputerRunRequest,
    ) -> Result<ComputerRunOutcome, String>;
}
