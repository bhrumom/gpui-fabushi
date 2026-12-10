//! Computer-Use 2.0 capability manifest, tool classification, recursive argument sanitization,
//! and immutable launch-time policy gating (`ComputerUsePolicyGate`).
//!
//! Security invariants:
//! 1. Browser/CDP tools (`browser_*`, `cdp_*`, `chromium_*`, `attach_browser`, etc.) are
//!    classified as [`CuaToolActionClass::BlockedBrowserShadow`] and unconditionally denied so
//!    `crates/bot-browser` remains Fabushi's sole browser stack.
//! 2. Untrusted LLM tool arguments are recursively stripped of all underscore-prefixed internal
//!    keys (`_*`) and forbidden trust-authority keys (`allowedRoots`, `approveNode`,
//!    `permissionMode`, `bypassApprovals`, `userControlled`, `costCredits`, `walletBalance`,
//!    `activeTurnOwner`, etc.).
//! 3. Mutating/high-risk tools under [`ComputerUsePermissionMode::Standard`] require value-bound
//!    SHA-256 approvals via [`ApprovalLedger`], while [`ComputerUsePermissionMode::Bounded`]
//!    enforces explicit manifest allowlists for tools, apps, delivery modes, verify predicates,
//!    pixel fallback, and text-only operation.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ComputerUsePermissionMode, PermissionLaunchError};
use crate::security::approval::{
    ApprovalCheckResult, ApprovalLedger, UNTRUSTED_ARG_TRUST_FIELDS, canonical_args_sha256,
};

/// Upper bound on ANDed semantic predicates accepted by `verify_state` / `computer_verify_state`.
pub const MAX_VERIFY_PREDICATES: usize = 8;

const MAX_SANITIZE_DEPTH: usize = 128;

/// Host-authority trust keys that MUST be recursively stripped from untrusted LLM tool arguments.
pub const FORBIDDEN_COMPUTER_TRUST_KEYS: &[&str] = &[
    "allowedRoots", "approveNode", "rejectNode", "permissionMode", "bypassApprovals",
    "dangerouslyBypassApprovals", "acknowledgedAtLaunch", "capabilityManifest", "allowedTools",
    "allowedApps", "bypassPolicy", "userControlled", "costCredits", "walletBalance",
    "activeTurnOwner", "approvalThreshold", "agentsCreditsAllowed", "overrideEpoch", "trustLevel",
    "approved", "bypass", "token", "authToken", "guestToken", "teleportApproval",
    "defaultSelected", "acknowledgedSensitiveIds",
];

const BROWSER_SHADOW_PREFIXES: &[&str] = &[
    "browser_", "browser.", "browser-", "cdp_", "cdp.", "cdp-", "chromium_", "chromium.",
    "chromium-", "chrome_", "chrome.", "chrome-", "playwright_", "puppeteer_", "webdriver_",
    "devtools_", "dom_",
];

const BROWSER_SHADOW_EXACT: &[&str] = &[
    "browser", "cdp", "chromium", "attach_browser", "launch_browser", "open_browser",
    "connect_cdp", "page_eval",
];

const READ_ONLY_TOOLS: &[&str] = &[
    "capabilities", "computer_capabilities", "get_capabilities", "host_capabilities",
    "computer_windows", "list_windows", "list_apps", "list_displays", "list_monitors",
    "list_presence", "get_presence", "computer_window_state", "get_window_state", "window_state",
    "get_ax_tree", "get_accessibility_tree", "ax_snapshot", "ax_tree", "inspect_window",
    "inspect_element", "find_element", "find_elements", "query_elements", "computer_verify_state",
    "verify_state", "wait_for_state", "screenshot", "computer_screenshot", "capture_screenshot",
    "capture_window", "capture_screen", "get_screen_size", "cursor_position",
    "computer_trajectory", "computer_teleport_prepare", "computer_sandbox_list",
    "computer_sandbox_status",
];

const SCREENSHOT_TOOLS: &[&str] = &[
    "screenshot", "computer_screenshot", "capture_screenshot", "capture_window", "capture_screen",
];

const MUTATING_SEMANTIC_TOOLS: &[&str] = &[
    "ax_click", "ax_press", "ax_set_value", "ax_focus", "ax_scroll", "ax_action", "ax_perform",
    "semantic_click", "semantic_action", "perform_element_action", "click_element",
    "set_element_value", "focus_window", "raise_window", "resize_window", "move_window",
    "minimize_window", "close_window", "targeted_action", "computer_targeted_action",
    "invoke_menu", "computer_invoke_menu", "window_manage", "computer_window_manage",
];

const MUTATING_INPUT_TOOLS: &[&str] = &[
    "click", "left_click", "right_click", "double_click", "triple_click", "middle_click",
    "mouse_move", "mouse_down", "mouse_up", "mouse_click", "mouse_drag", "parallel_mouse_drag",
    "drag", "scroll", "type", "type_text", "input_text", "focus_and_type", "key", "key_press",
    "key_down", "key_up", "hotkey", "shortcut", "press_key", "computer_use", "computer_run_steps",
    "computer_click", "computer_type", "computer_key", "computer_drag", "computer_scroll",
    "computer_move",
];

const PRIVILEGED_HOST_SUBSTRINGS: &[&str] = &[
    "exec", "shell", "bash", "terminal", "run_command", "launch_app", "kill_app", "terminate",
    "quit_app", "install", "uninstall", "clipboard", "write_file", "read_file", "delete_file",
    "file_", "fs_", "sandbox_", "vm_", "sudo", "admin", "system_", "reboot", "shutdown",
    "grant_permission", "tcc_", "keychain", "vault",
];

/// Input delivery channel governed by [`ComputerCapabilityManifest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerDeliveryMode {
    Background,
    Foreground,
}

impl ComputerDeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Foreground => "foreground",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "background" => Some(Self::Background),
            "foreground" => Some(Self::Foreground),
            _ => None,
        }
    }
}

/// Risk/governance classification for Computer-Use tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CuaToolActionClass {
    /// Safe read-only inspection (capabilities, window list, AX snapshot, state verification).
    ReadOnly,
    /// Accessibility-tree or window-scoped semantic mutation.
    MutatingSemantic,
    /// Raw coordinate mouse/keyboard input mutation.
    MutatingInput,
    /// High-risk host operation (process/shell/filesystem/clipboard/sandbox/unknown tool).
    PrivilegedHost,
    /// Forbidden browser/CDP tool duplicating `crates/bot-browser`. Always denied.
    BlockedBrowserShadow,
}

impl CuaToolActionClass {
    pub fn is_mutating(self) -> bool {
        matches!(
            self,
            Self::MutatingSemantic | Self::MutatingInput | Self::PrivilegedHost
        )
    }

    pub fn is_blocked_browser_shadow(self) -> bool {
        matches!(self, Self::BlockedBrowserShadow)
    }
}

fn normalize_tool_name(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    for prefix in ["cua-driver:", "cua_driver:", "cua-driver.", "cua.", "mcp."] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return rest.to_string();
        }
    }
    lower
}

/// Classifies a Computer-Use tool name deterministically and fail-closed.
///
/// Any browser/CDP tool is unconditionally classified as [`CuaToolActionClass::BlockedBrowserShadow`]
/// so `crates/bot-browser` remains Fabushi's sole browser automation stack. Unknown tools default
/// to [`CuaToolActionClass::PrivilegedHost`] (never `ReadOnly`).
pub fn classify_computer_tool(tool_name: &str) -> CuaToolActionClass {
    let full = tool_name.trim().to_ascii_lowercase();
    let stripped = normalize_tool_name(tool_name);
    if full.is_empty() || stripped.is_empty() {
        return CuaToolActionClass::PrivilegedHost;
    }

    for candidate in [full.as_str(), stripped.as_str()] {
        if BROWSER_SHADOW_EXACT.contains(&candidate)
            || BROWSER_SHADOW_PREFIXES.iter().any(|p| candidate.starts_with(p))
            || candidate.contains("browser_")
            || candidate.contains("_browser")
            || candidate.contains("cdp_")
            || candidate.contains("_cdp")
            || candidate.contains("chromium")
            || candidate.contains("devtools")
            || candidate.contains("playwright")
            || candidate.contains("puppeteer")
        {
            return CuaToolActionClass::BlockedBrowserShadow;
        }
    }

    if READ_ONLY_TOOLS.contains(&stripped.as_str()) {
        return CuaToolActionClass::ReadOnly;
    }
    if PRIVILEGED_HOST_SUBSTRINGS.iter().any(|m| stripped.contains(m)) {
        return CuaToolActionClass::PrivilegedHost;
    }
    if MUTATING_SEMANTIC_TOOLS.contains(&stripped.as_str()) {
        return CuaToolActionClass::MutatingSemantic;
    }
    if MUTATING_INPUT_TOOLS.contains(&stripped.as_str()) {
        return CuaToolActionClass::MutatingInput;
    }
    CuaToolActionClass::PrivilegedHost
}

fn is_screenshot_tool(tool_name: &str) -> bool {
    SCREENSHOT_TOOLS.contains(&normalize_tool_name(tool_name).as_str())
}

fn normalize_field_key(key: &str) -> String {
    key.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_forbidden_computer_arg_key(key: &str) -> bool {
    let trimmed = key.trim();
    if trimmed.starts_with('_') {
        return true;
    }
    let normalized = normalize_field_key(trimmed);
    FORBIDDEN_COMPUTER_TRUST_KEYS
        .iter()
        .chain(UNTRUSTED_ARG_TRUST_FIELDS.iter())
        .any(|forbidden| normalize_field_key(forbidden) == normalized)
}

/// Recursively strips all underscore-prefixed internal args (`_*`) and forbidden host-trust keys
/// from untrusted LLM tool arguments, returning `(sanitized_value, stripped_field_paths)`.
pub fn sanitize_computer_tool_args(raw: &Value) -> (Value, Vec<String>) {
    let mut stripped = Vec::new();
    let cleaned = sanitize_value_rec(raw, "", 0, &mut stripped);
    (cleaned, stripped)
}

fn sanitize_value_rec(
    value: &Value,
    path_prefix: &str,
    depth: usize,
    stripped: &mut Vec<String>,
) -> Value {
    if depth >= MAX_SANITIZE_DEPTH {
        let label = if path_prefix.is_empty() {
            "<max_depth_pruned>".to_string()
        } else {
            format!("{path_prefix}.<max_depth_pruned>")
        };
        stripped.push(label);
        return Value::Null;
    }
    match value {
        Value::Object(map) => {
            let mut clean = serde_json::Map::with_capacity(map.len());
            for (key, val) in map {
                let full_path = if path_prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{path_prefix}.{key}")
                };
                if is_forbidden_computer_arg_key(key) {
                    stripped.push(full_path);
                } else {
                    clean.insert(
                        key.clone(),
                        sanitize_value_rec(val, &full_path, depth + 1, stripped),
                    );
                }
            }
            Value::Object(clean)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(idx, item)| {
                    let elem_path = format!("{path_prefix}[{idx}]");
                    sanitize_value_rec(item, &elem_path, depth + 1, stripped)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Trusted host-defined manifest constraining Computer-Use under `Bounded` mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerCapabilityManifest {
    #[serde(default)]
    pub allowed_tools: BTreeSet<String>,
    #[serde(default)]
    pub allowed_apps: BTreeSet<String>,
    #[serde(default)]
    pub allowed_delivery_modes: BTreeSet<ComputerDeliveryMode>,
    #[serde(default = "default_max_verify_predicates")]
    pub max_verify_predicates: usize,
    #[serde(default)]
    pub allow_pixel_fallback: bool,
    #[serde(default)]
    pub text_only_mode: bool,
}

fn default_max_verify_predicates() -> usize {
    MAX_VERIFY_PREDICATES
}

impl Default for ComputerCapabilityManifest {
    fn default() -> Self {
        Self {
            allowed_tools: BTreeSet::new(),
            allowed_apps: BTreeSet::new(),
            allowed_delivery_modes: BTreeSet::new(),
            max_verify_predicates: MAX_VERIFY_PREDICATES,
            allow_pixel_fallback: false,
            text_only_mode: false,
        }
    }
}

impl ComputerCapabilityManifest {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn allow_tool(mut self, tool_name: impl Into<String>) -> Self {
        self.allowed_tools.insert(normalize_tool_name(&tool_name.into()));
        self
    }

    pub fn allow_app(mut self, bundle_or_process: impl Into<String>) -> Self {
        self.allowed_apps
            .insert(bundle_or_process.into().trim().to_ascii_lowercase());
        self
    }

    pub fn allow_delivery(mut self, mode: ComputerDeliveryMode) -> Self {
        self.allowed_delivery_modes.insert(mode);
        self
    }

    pub fn with_max_verify_predicates(mut self, max: usize) -> Self {
        self.max_verify_predicates = max;
        self
    }

    pub fn with_pixel_fallback(mut self, allow: bool) -> Self {
        self.allow_pixel_fallback = allow;
        self
    }

    pub fn with_text_only_mode(mut self, text_only: bool) -> Self {
        self.text_only_mode = text_only;
        self
    }

    /// Validates manifest invariants fail-closed at launch.
    pub fn validate(&self) -> Result<(), PermissionLaunchError> {
        if self.max_verify_predicates > MAX_VERIFY_PREDICATES {
            return Err(PermissionLaunchError::InvalidManifest(format!(
                "max_verify_predicates ({}) exceeds hard cap of {}",
                self.max_verify_predicates, MAX_VERIFY_PREDICATES
            )));
        }
        for tool in &self.allowed_tools {
            if tool.trim().is_empty() {
                return Err(PermissionLaunchError::InvalidManifest(
                    "allowed_tools contains an empty tool name".to_string(),
                ));
            }
            if classify_computer_tool(tool) == CuaToolActionClass::BlockedBrowserShadow {
                return Err(PermissionLaunchError::InvalidManifest(format!(
                    "allowed_tools cannot whitelist blocked browser shadow tool `{tool}` (use crates/bot-browser instead)"
                )));
            }
        }
        for app in &self.allowed_apps {
            if app.trim().is_empty() {
                return Err(PermissionLaunchError::InvalidManifest(
                    "allowed_apps contains an empty app identifier".to_string(),
                ));
            }
        }
        Ok(())
    }

    pub fn is_tool_allowed(&self, tool_name: &str) -> bool {
        let normalized = normalize_tool_name(tool_name);
        self.allowed_tools
            .iter()
            .any(|allowed| normalize_tool_name(allowed) == normalized)
    }

    pub fn is_app_allowed(&self, app_id: &str) -> bool {
        let needle = app_id.trim().to_ascii_lowercase();
        !needle.is_empty()
            && self
                .allowed_apps
                .iter()
                .any(|allowed| allowed.trim().to_ascii_lowercase() == needle)
    }

    pub fn is_delivery_allowed(&self, mode: ComputerDeliveryMode) -> bool {
        self.allowed_delivery_modes.contains(&mode)
    }
}

/// Evaluation inputs for [`ComputerUsePolicyGate`].
#[derive(Debug, Clone)]
pub struct ComputerToolEvalRequest<'a> {
    pub session_id: &'a str,
    pub tool_name: &'a str,
    pub raw_args: &'a Value,
    pub target_app: Option<&'a str>,
    pub delivery_mode: Option<ComputerDeliveryMode>,
    pub verify_predicate_count: Option<usize>,
    pub is_pixel_fallback: bool,
    pub requires_screenshot: bool,
}

impl<'a> ComputerToolEvalRequest<'a> {
    pub fn new(session_id: &'a str, tool_name: &'a str, raw_args: &'a Value) -> Self {
        Self {
            session_id,
            tool_name,
            raw_args,
            target_app: None,
            delivery_mode: None,
            verify_predicate_count: None,
            is_pixel_fallback: false,
            requires_screenshot: false,
        }
    }

    pub fn with_target_app(mut self, app: &'a str) -> Self {
        self.target_app = Some(app);
        self
    }

    pub fn with_delivery_mode(mut self, mode: ComputerDeliveryMode) -> Self {
        self.delivery_mode = Some(mode);
        self
    }

    pub fn with_verify_predicate_count(mut self, count: usize) -> Self {
        self.verify_predicate_count = Some(count);
        self
    }

    pub fn with_pixel_fallback(mut self, is_fallback: bool) -> Self {
        self.is_pixel_fallback = is_fallback;
        self
    }

    pub fn with_requires_screenshot(mut self, requires_screenshot: bool) -> Self {
        self.requires_screenshot = requires_screenshot;
        self
    }
}

/// Decision emitted by [`ComputerUsePolicyGate`].
#[derive(Debug, Clone, PartialEq)]
pub enum ComputerPolicyDecision {
    Allowed {
        action_class: CuaToolActionClass,
        sanitized_args: Value,
        stripped_fields: Vec<String>,
        args_sha256: String,
        approval_consumed: bool,
    },
    ApprovalRequired {
        tool_name: String,
        action_class: CuaToolActionClass,
        args_sha256: String,
        sanitized_args: Value,
        stripped_fields: Vec<String>,
        reason: String,
    },
    PolicyDenied {
        code: String,
        reason: String,
    },
}

/// Non-consuming preflight check output allowing callers to verify backend feasibility before
/// atomically consuming a single-use approval token.
#[derive(Debug, Clone, PartialEq)]
pub struct PreflightEvaluation {
    pub action_class: CuaToolActionClass,
    pub sanitized_args: Value,
    pub stripped_fields: Vec<String>,
    pub args_sha256: String,
    pub requires_ledger_approval: bool,
}

/// Launch-immutable Computer-Use policy gate combining [`ComputerUsePermissionMode`],
/// [`ComputerCapabilityManifest`], and value-bound [`ApprovalLedger`] gating.
pub struct ComputerUsePolicyGate {
    mode: ComputerUsePermissionMode,
    approvals: Arc<ApprovalLedger>,
}

impl ComputerUsePolicyGate {
    /// Creates a policy gate after strictly validating the launch permission contract.
    pub fn new(
        mode: ComputerUsePermissionMode,
        approvals: Arc<ApprovalLedger>,
    ) -> Result<Self, PermissionLaunchError> {
        mode.validate_launch()?;
        Ok(Self { mode, approvals })
    }

    pub fn mode(&self) -> &ComputerUsePermissionMode {
        &self.mode
    }

    pub fn approvals(&self) -> &Arc<ApprovalLedger> {
        &self.approvals
    }

    /// Evaluates browser-shadow blocking, argument sanitization, and manifest constraints WITHOUT
    /// consuming any `ApprovalLedger` grant.
    pub fn preflight(
        &self,
        req: &ComputerToolEvalRequest<'_>,
    ) -> Result<PreflightEvaluation, ComputerPolicyDecision> {
        let session_clean = req.session_id.trim();
        let tool_clean = req.tool_name.trim();
        if session_clean.is_empty() || tool_clean.is_empty() {
            return Err(deny("invalid_request", "session_id and tool_name must be non-empty"));
        }

        let action_class = classify_computer_tool(tool_clean);
        if action_class == CuaToolActionClass::BlockedBrowserShadow {
            return Err(deny(
                "blocked_browser_shadow",
                format!(
                    "Tool `{tool_clean}` is unconditionally blocked: browser and CDP automation must use Fabushi's sole browser stack (`crates/bot-browser`), never Computer-Use sidecars."
                ),
            ));
        }

        if !req.raw_args.is_object() && !req.raw_args.is_null() {
            return Err(deny(
                "invalid_arguments",
                format!("Computer-Use tool `{tool_clean}` arguments must be a JSON object or null"),
            ));
        }

        let (sanitized_args, stripped_fields) = sanitize_computer_tool_args(req.raw_args);
        let args_sha256 = canonical_args_sha256(&sanitized_args);

        let predicate_count = req.verify_predicate_count.or_else(|| {
            sanitized_args
                .get("predicates")
                .and_then(Value::as_array)
                .map(Vec::len)
        });
        if let Some(count) = predicate_count {
            if count > MAX_VERIFY_PREDICATES {
                return Err(deny(
                    "verify_predicate_limit_exceeded",
                    format!(
                        "verify_state requested {count} predicates, exceeding hard cap of {}",
                        MAX_VERIFY_PREDICATES
                    ),
                ));
            }
        }

        let extracted_app = req
            .target_app
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| extract_target_app(&sanitized_args));
        let extracted_delivery = req
            .delivery_mode
            .or_else(|| extract_delivery_mode(&sanitized_args));
        let wants_screenshot = req.requires_screenshot
            || is_screenshot_tool(tool_clean)
            || sanitized_args.get("include_screenshot").and_then(Value::as_bool) == Some(true);

        let requires_ledger_approval = match &self.mode {
            ComputerUsePermissionMode::Unrestricted { acknowledged_at_launch: true } => false,
            ComputerUsePermissionMode::Unrestricted { acknowledged_at_launch: false } => {
                return Err(deny(
                    "unacknowledged_unrestricted_mode",
                    "Unrestricted mode requires explicit launch acknowledgement",
                ));
            }
            ComputerUsePermissionMode::Bounded { manifest } => {
                enforce_bounded_manifest(
                    manifest,
                    tool_clean,
                    action_class,
                    extracted_app,
                    extracted_delivery,
                    predicate_count,
                    req.is_pixel_fallback,
                    wants_screenshot,
                )?;
                action_class == CuaToolActionClass::PrivilegedHost
            }
            ComputerUsePermissionMode::Standard => action_class != CuaToolActionClass::ReadOnly,
        };

        Ok(PreflightEvaluation {
            action_class,
            sanitized_args,
            stripped_fields,
            args_sha256,
            requires_ledger_approval,
        })
    }

    /// Completes a preflight evaluation by atomically checking/consuming `ApprovalLedger` when
    /// required by the active permission mode.
    pub fn finalize_preflight(
        &self,
        session_id: &str,
        tool_name: &str,
        preflight: PreflightEvaluation,
    ) -> ComputerPolicyDecision {
        if !preflight.requires_ledger_approval {
            return ComputerPolicyDecision::Allowed {
                action_class: preflight.action_class,
                sanitized_args: preflight.sanitized_args,
                stripped_fields: preflight.stripped_fields,
                args_sha256: preflight.args_sha256,
                approval_consumed: false,
            };
        }

        let tool_clean = tool_name.trim();
        let session_clean = session_id.trim();
        match self.approvals.check_and_consume(
            session_clean,
            tool_clean,
            &preflight.sanitized_args,
            None,
        ) {
            ApprovalCheckResult::ApprovedOnceConsumed { .. }
            | ApprovalCheckResult::ApprovedSessionExact { .. } => ComputerPolicyDecision::Allowed {
                action_class: preflight.action_class,
                sanitized_args: preflight.sanitized_args,
                stripped_fields: preflight.stripped_fields,
                args_sha256: preflight.args_sha256,
                approval_consumed: true,
            },
            ApprovalCheckResult::ApprovedSafeReadOnly { .. }
            | ApprovalCheckResult::ApprovedSessionPrefix { .. }
            | ApprovalCheckResult::RequiresApproval { .. } => {
                ComputerPolicyDecision::ApprovalRequired {
                    tool_name: tool_clean.to_string(),
                    action_class: preflight.action_class,
                    args_sha256: preflight.args_sha256,
                    sanitized_args: preflight.sanitized_args,
                    stripped_fields: preflight.stripped_fields,
                    reason: format!(
                        "Computer-Use tool `{tool_clean}` ({:?}) requires explicit value-bound approval under `{}` mode",
                        preflight.action_class,
                        self.mode.as_str()
                    ),
                }
            }
        }
    }

    /// Full policy evaluation (preflight + atomic approval check/consumption).
    pub fn evaluate(&self, req: &ComputerToolEvalRequest<'_>) -> ComputerPolicyDecision {
        match self.preflight(req) {
            Ok(preflight) => self.finalize_preflight(req.session_id, req.tool_name, preflight),
            Err(denied) => denied,
        }
    }

    /// Convenience wrapper evaluating a call with metadata inferred from `raw_args`.
    pub fn evaluate_call(
        &self,
        session_id: &str,
        tool_name: &str,
        raw_args: &Value,
    ) -> ComputerPolicyDecision {
        self.evaluate(&ComputerToolEvalRequest::new(session_id, tool_name, raw_args))
    }
}

fn deny(code: &str, reason: impl Into<String>) -> ComputerPolicyDecision {
    ComputerPolicyDecision::PolicyDenied {
        code: code.to_string(),
        reason: reason.into(),
    }
}

#[allow(clippy::too_many_arguments)]
fn enforce_bounded_manifest(
    manifest: &ComputerCapabilityManifest,
    tool_name: &str,
    action_class: CuaToolActionClass,
    target_app: Option<&str>,
    delivery_mode: Option<ComputerDeliveryMode>,
    predicate_count: Option<usize>,
    is_pixel_fallback: bool,
    wants_screenshot: bool,
) -> Result<(), ComputerPolicyDecision> {
    if !manifest.is_tool_allowed(tool_name) {
        return Err(deny(
            "tool_not_in_manifest",
            format!("Tool `{tool_name}` is not permitted by the launch ComputerCapabilityManifest"),
        ));
    }
    if manifest.text_only_mode && wants_screenshot {
        return Err(deny(
            "text_only_mode_violation",
            format!("Tool `{tool_name}` requested screenshot capture while `text_only_mode` is enabled"),
        ));
    }
    if !manifest.allow_pixel_fallback
        && (is_pixel_fallback || action_class == CuaToolActionClass::MutatingInput)
    {
        return Err(deny(
            "pixel_fallback_disabled",
            format!("Tool `{tool_name}` requires pixel input, which is disabled by `allow_pixel_fallback = false`"),
        ));
    }
    if let Some(count) = predicate_count {
        if count > manifest.max_verify_predicates {
            return Err(deny(
                "verify_predicate_limit_exceeded",
                format!(
                    "Requested {count} verify predicates exceeds manifest limit of {}",
                    manifest.max_verify_predicates
                ),
            ));
        }
    }
    if let Some(delivery) = delivery_mode {
        if !manifest.is_delivery_allowed(delivery) {
            return Err(deny(
                "delivery_mode_not_allowed",
                format!(
                    "Delivery mode `{}` is not permitted by the launch ComputerCapabilityManifest",
                    delivery.as_str()
                ),
            ));
        }
    } else if action_class.is_mutating() && manifest.allowed_delivery_modes.is_empty() {
        return Err(deny(
            "delivery_mode_not_allowed",
            "No input delivery modes are enabled in the launch ComputerCapabilityManifest",
        ));
    }
    if !manifest.allowed_apps.is_empty() {
        match target_app {
            Some(app) if !manifest.is_app_allowed(app) => {
                return Err(deny(
                    "app_not_in_manifest",
                    format!("Target app `{app}` is not permitted by the launch ComputerCapabilityManifest"),
                ));
            }
            None if action_class.is_mutating() => {
                return Err(deny(
                    "target_app_required_by_manifest",
                    format!("Mutating tool `{tool_name}` must specify an allowed target app under the bounded manifest"),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn extract_target_app(args: &Value) -> Option<&str> {
    let obj = args.as_object()?;
    for key in ["bundle_id", "app_bundle_id", "app", "app_name", "process_name"] {
        if let Some(val) = obj
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(val);
        }
    }
    None
}

fn extract_delivery_mode(args: &Value) -> Option<ComputerDeliveryMode> {
    let obj = args.as_object()?;
    for key in ["delivery", "delivery_mode"] {
        if let Some(raw) = obj.get(key).and_then(Value::as_str) {
            if let Some(parsed) = ComputerDeliveryMode::parse_str(raw) {
                return Some(parsed);
            }
        }
    }
    None
}
