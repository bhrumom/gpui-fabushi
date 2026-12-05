use crate::computer::{ComputerCloudProvider, ComputerLeaseBroker};
use crate::mcp::{McpRegistry, ToolPermissionDock, ToolRiskLevel};
use crate::multi_agent::GroupWorkspaceBridge;
use crate::opencode::agents_config::{
    AgentMode, BlockedError, DEFAULT_PLAN_REL_DIR, check_plan_mode_action, explore_mode_rules,
};
use crate::opencode::mcp_bridge::{McpCall, ReverseMcpBridge};
use crate::opencode::permissions::{
    EvaluateOptions, PermissionEffect, evaluate_permission_policy,
};
use crate::opencode::tool_io::{
    ToolInputRepair, ToolOutputSpiller, format_tool_repair_feedback,
};
use crate::talk::TalkCoordinator;
use fabushi_harness::tools::catalog::{
    FabushiToolCatalog, ToolDefinition, ToolExposureTier, ToolSource, META_TOOL_CALL,
    META_TOOL_DESCRIBE, META_TOOL_SEARCH,
};
use mahayana_host_runtime::agents::agent_messaging::{
    SAND_CREATE_AGENT_TOOL_NAME, SAND_SEND_TO_AGENT_TOOL_NAME, SAND_UPDATE_AGENT_TOOL_NAME,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use super::security::{
    ApprovalDecisionAction, ApprovalMode, PendingApproval, SecurityEngine, TirVerdict,
};
use super::tools_agentic::{execute_agentic_tool, LocalAgenticStore};
use super::tools_file::{execute_file_tool, FileCheckpointManager, TodoStore};
use super::tools_terminal::{execute_terminal_tool, ProcessRegistry, TerminalBackendConfig};
use super::tools_web_media::execute_web_media_tool;
use super::watch_runtime::{
    FileWatchCondition, RegisterWatchRequest, TurnSuspendSpec, WatchRuntime, WatchTarget,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// All 29 Hermes toolsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolsetId {
    Core,
    Web,
    Terminal,
    File,
    Memory,
    Skills,
    Vision,
    ImageGen,
    VideoGen,
    Browser,
    AudioTts,
    AudioStt,
    Cronjob,
    Subagents,
    CodeExecution,
    Clarify,
    Todo,
    Planning,
    Reasoning,
    Mcp,
    Kanban,
    DesktopUi,
    ComputerUse,
    Connections,
    Honcho,
    SessionSearch,
    Workspace,
    Voice,
    PlatformIm,
}

impl ToolsetId {
    pub const ALL: [ToolsetId; 29] = [
        Self::Core,
        Self::Web,
        Self::Terminal,
        Self::File,
        Self::Memory,
        Self::Skills,
        Self::Vision,
        Self::ImageGen,
        Self::VideoGen,
        Self::Browser,
        Self::AudioTts,
        Self::AudioStt,
        Self::Cronjob,
        Self::Subagents,
        Self::CodeExecution,
        Self::Clarify,
        Self::Todo,
        Self::Planning,
        Self::Reasoning,
        Self::Mcp,
        Self::Kanban,
        Self::DesktopUi,
        Self::ComputerUse,
        Self::Connections,
        Self::Honcho,
        Self::SessionSearch,
        Self::Workspace,
        Self::Voice,
        Self::PlatformIm,
    ];

    pub fn all() -> &'static [ToolsetId] {
        &Self::ALL
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Web => "web",
            Self::Terminal => "terminal",
            Self::File => "file",
            Self::Memory => "memory",
            Self::Skills => "skills",
            Self::Vision => "vision",
            Self::ImageGen => "image_gen",
            Self::VideoGen => "video_gen",
            Self::Browser => "browser",
            Self::AudioTts => "audio_tts",
            Self::AudioStt => "audio_stt",
            Self::Cronjob => "cronjob",
            Self::Subagents => "subagents",
            Self::CodeExecution => "code_execution",
            Self::Clarify => "clarify",
            Self::Todo => "todo",
            Self::Planning => "planning",
            Self::Reasoning => "reasoning",
            Self::Mcp => "mcp",
            Self::Kanban => "kanban",
            Self::DesktopUi => "desktop_ui",
            Self::ComputerUse => "computer_use",
            Self::Connections => "connections",
            Self::Honcho => "honcho",
            Self::SessionSearch => "session_search",
            Self::Workspace => "workspace",
            Self::Voice => "voice",
            Self::PlatformIm => "platform_im",
        }
    }

    pub fn from_str(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase().replace('-', "_");
        match norm.as_str() {
            "core" => Some(Self::Core),
            "web" => Some(Self::Web),
            "terminal" | "shell" => Some(Self::Terminal),
            "file" | "files" => Some(Self::File),
            "memory" => Some(Self::Memory),
            "skills" => Some(Self::Skills),
            "vision" => Some(Self::Vision),
            "image_gen" | "imagegen" => Some(Self::ImageGen),
            "video_gen" | "videogen" => Some(Self::VideoGen),
            "browser" => Some(Self::Browser),
            "audio_tts" | "audiotts" | "tts" => Some(Self::AudioTts),
            "audio_stt" | "audiostt" | "stt" => Some(Self::AudioStt),
            "cronjob" | "cron" => Some(Self::Cronjob),
            "subagents" | "delegate" => Some(Self::Subagents),
            "code_execution" | "codeexecution" => Some(Self::CodeExecution),
            "clarify" => Some(Self::Clarify),
            "todo" => Some(Self::Todo),
            "planning" | "plan" => Some(Self::Planning),
            "reasoning" | "think" => Some(Self::Reasoning),
            "mcp" => Some(Self::Mcp),
            "kanban" => Some(Self::Kanban),
            "desktop_ui" | "desktopui" => Some(Self::DesktopUi),
            "computer_use" | "computeruse" | "cua" => Some(Self::ComputerUse),
            "connections" => Some(Self::Connections),
            "honcho" => Some(Self::Honcho),
            "session_search" | "sessionsearch" => Some(Self::SessionSearch),
            "workspace" => Some(Self::Workspace),
            "voice" | "talk" => Some(Self::Voice),
            "platform_im" | "platformim" | "im" => Some(Self::PlatformIm),
            _ => None,
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            Self::Core => "Toolset introspection and dynamic toolset enable/disable controls",
            Self::Web => "Web search across providers and HTML-to-Markdown page extraction",
            Self::Terminal => "Foreground & background shell execution across 6 terminal backends",
            Self::File => "Workspace file reading, writing, fuzzy patching, regex search, and listing",
            Self::Memory => "Bounded dual-store persistent MEMORY.md and USER.md management",
            Self::Skills => "agentskills.io SKILL.md creation, patching, listing, and security scanning",
            Self::Vision => "Multimodal image inspection and metadata probing",
            Self::ImageGen => "Image generation via provider APIs or deterministic local synthesis",
            Self::VideoGen => "Video generation adapter and storyboard synthesis",
            Self::Browser => "Built-in CEF browser navigation, redacted DOM snapshot, zero-knowledge Vault login/fill, QR polling, and click captcha assist",
            Self::AudioTts => "Text-to-speech synthesis with local PCM/RIFF WAVE fallback",
            Self::AudioStt => "Speech-to-text transcription and WAV audio inspection",
            Self::Cronjob => "Scheduled recurring automation jobs, history, and immediate triggers",
            Self::Subagents => "Depth-bounded concurrent subagent task delegation and synthesis",
            Self::CodeExecution => "Sandboxed expression evaluation and RPC subprocess code runner",
            Self::Clarify => "Interactive user clarification prompts with Telegram inline buttons",
            Self::Todo => "Structured per-session task checklist management",
            Self::Planning => "Structured multi-step execution planning",
            Self::Reasoning => "Explicit scratchpad thinking and structured reasoning steps",
            Self::Mcp => "Model Context Protocol (MCP) tool discovery and execution bridge",
            Self::Kanban => "Full 14-tool Kanban boards, cards, comments, checklists, and search",
            Self::DesktopUi => "GPUI Desktop panel inspection and workbench UI action emission",
            Self::ComputerUse => "Generation-fenced Remote Computer (CUA) lease and input control",
            Self::Connections => "External integration credential connection management",
            Self::Honcho => "Dialectic user modeling, observation recording, and profile queries",
            Self::SessionSearch => "Full-text and CJK fallback search across past conversation sessions",
            Self::Workspace => "Workspace file checkpoint inspection and atomic turn rollback",
            Self::Voice => "Full-duplex Voice / Talk Mode coordinator state control",
            Self::PlatformIm => "Native platform IM messaging, channels, topics, reactions, pins, polls, MiniApps, and Community",
        }
    }
}

/// Built-in Hermes toolset preset bundles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolsetPreset {
    HermesCli,
    HermesTelegram,
    HermesAcp,
    Minimal,
    Safe,
    Full,
}

impl ToolsetPreset {
    pub fn from_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "fabushi-cli" | "hermes-cli" | "cli" => Some(Self::HermesCli),
            "fabushi-telegram" | "hermes-telegram" | "telegram" => Some(Self::HermesTelegram),
            "fabushi-acp" | "hermes-acp" | "acp" => Some(Self::HermesAcp),
            "minimal" => Some(Self::Minimal),
            "safe" => Some(Self::Safe),
            "full" | "all" => Some(Self::Full),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::HermesCli => "hermes-cli",
            Self::HermesTelegram => "hermes-telegram",
            Self::HermesAcp => "hermes-acp",
            Self::Minimal => "minimal",
            Self::Safe => "safe",
            Self::Full => "full",
        }
    }

    pub fn toolsets(&self) -> Vec<ToolsetId> {
        match self {
            Self::HermesCli => vec![
                ToolsetId::Core,
                ToolsetId::File,
                ToolsetId::Workspace,
                ToolsetId::Terminal,
                ToolsetId::CodeExecution,
                ToolsetId::Web,
                ToolsetId::Browser,
                ToolsetId::Memory,
                ToolsetId::Skills,
                ToolsetId::Todo,
                ToolsetId::Planning,
                ToolsetId::Reasoning,
                ToolsetId::Subagents,
                ToolsetId::SessionSearch,
                ToolsetId::Cronjob,
                ToolsetId::Mcp,
                ToolsetId::Clarify,
                ToolsetId::Vision,
                ToolsetId::Kanban,
                ToolsetId::ComputerUse,
                ToolsetId::PlatformIm,
            ],
            Self::HermesTelegram => vec![
                ToolsetId::Core,
                ToolsetId::File,
                ToolsetId::Workspace,
                ToolsetId::Web,
                ToolsetId::Browser,
                ToolsetId::Memory,
                ToolsetId::Skills,
                ToolsetId::AudioTts,
                ToolsetId::AudioStt,
                ToolsetId::Voice,
                ToolsetId::Vision,
                ToolsetId::ImageGen,
                ToolsetId::VideoGen,
                ToolsetId::Cronjob,
                ToolsetId::Kanban,
                ToolsetId::Clarify,
                ToolsetId::Todo,
                ToolsetId::Planning,
                ToolsetId::Reasoning,
                ToolsetId::Subagents,
                ToolsetId::SessionSearch,
                ToolsetId::Honcho,
                ToolsetId::Connections,
                ToolsetId::ComputerUse,
                ToolsetId::DesktopUi,
                ToolsetId::Mcp,
                ToolsetId::Terminal,
                ToolsetId::CodeExecution,
                ToolsetId::PlatformIm,
            ],
            Self::HermesAcp => vec![
                ToolsetId::Core,
                ToolsetId::File,
                ToolsetId::Workspace,
                ToolsetId::Terminal,
                ToolsetId::CodeExecution,
                ToolsetId::Memory,
                ToolsetId::Skills,
                ToolsetId::Todo,
                ToolsetId::Planning,
                ToolsetId::Reasoning,
                ToolsetId::Mcp,
                ToolsetId::Subagents,
                ToolsetId::SessionSearch,
                ToolsetId::ComputerUse,
                ToolsetId::DesktopUi,
                ToolsetId::PlatformIm,
            ],
            Self::Minimal => vec![ToolsetId::Core, ToolsetId::File, ToolsetId::Reasoning],
            Self::Safe => vec![
                ToolsetId::Core,
                ToolsetId::Web,
                ToolsetId::Memory,
                ToolsetId::Skills,
                ToolsetId::Todo,
                ToolsetId::Planning,
                ToolsetId::Reasoning,
                ToolsetId::Clarify,
                ToolsetId::SessionSearch,
                ToolsetId::Kanban,
                ToolsetId::Honcho,
                ToolsetId::PlatformIm,
            ],
            Self::Full => ToolsetId::ALL.to_vec(),
        }
    }
}

/// User-defined composite toolset definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomToolset {
    pub name: String,
    pub description: String,
    pub toolsets: Vec<ToolsetId>,
    #[serde(default)]
    pub included_tools: Vec<String>,
    #[serde(default)]
    pub excluded_tools: Vec<String>,
}

fn default_forbid_toolset_mutation() -> bool {
    true
}

/// Exact minimal allowlist of controlled tools exposed to the isolated browser subagent.
pub const BROWSER_SUBAGENT_ALLOWED_TOOLS: &[&str] = &[
    "browser_navigate",
    "browser_snapshot",
    "browser_click",
    "browser_type",
    "browser_press_key",
    "browser_scroll",
    "browser_select",
    "browser_wait",
    "browser_screenshot",
    "browser_upload_file",
    "browser_request_takeover",
    "browser_back",
    "browser_reload",
    "read_reference_file",
];

/// Tool names permanently prohibited from dynamic mutation or privilege escalation inside subagents.
pub const SUBAGENT_MUTATION_DENIED_TOOLS: &[&str] = &[
    "toolset_enable",
    "toolset_disable",
    "toolset_preset",
];

/// Immutable upper-bound tool policy attached to a `ToolsetRegistry`.
/// Once set, runtime toolset mutation (`toolset_enable`, `toolset_disable`, preset switching,
/// custom toolsets) cannot escape this boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedToolPolicy {
    pub allowed_toolsets: BTreeSet<ToolsetId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<HashSet<String>>,
    #[serde(default)]
    pub denied_tools: HashSet<String>,
    #[serde(default = "default_forbid_toolset_mutation")]
    pub forbid_toolset_mutation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_delegation_depth: Option<usize>,
}

impl LockedToolPolicy {
    /// Strict minimal-privilege policy for the isolated browser subagent.
    pub fn for_browser_subagent() -> Self {
        let mut allowed_toolsets = BTreeSet::new();
        allowed_toolsets.insert(ToolsetId::Browser);

        let allowed_tools: HashSet<String> = BROWSER_SUBAGENT_ALLOWED_TOOLS
            .iter()
            .map(|s| (*s).to_string())
            .collect();

        let denied_tools: HashSet<String> = [
            "toolset_enable",
            "toolset_disable",
            "toolset_preset",
            "toolset_list",
            "delegate_task",
            "browser_subagent",
            "browser_subagent_close",
            "terminal",
            "execute_code",
            "browser_evaluate",
            "eval_js",
            "read_file",
            "write_file",
            "patch",
            "search_files",
            "list_files",
            "computer_exec",
            "computer_file",
            "computer_screen",
            "computer_use",
            "mcp_call",
            "mcp_list_tools",
            "sleep_and_watch",
            "vault_fill",
            "vault_request_card",
            "human_assist_qr",
            "human_assist_click",
        ]
        .into_iter()
        .map(ToString::to_string)
        .collect();

        Self {
            allowed_toolsets,
            allowed_tools: Some(allowed_tools),
            denied_tools,
            forbid_toolset_mutation: true,
            max_delegation_depth: Some(0),
        }
    }

    /// Hardened policy for generic delegated subagents (forbids self-privilege-escalation).
    pub fn for_generic_subagent(toolsets: impl IntoIterator<Item = ToolsetId>) -> Self {
        let allowed_toolsets: BTreeSet<ToolsetId> = toolsets.into_iter().collect();
        let denied_tools: HashSet<String> = SUBAGENT_MUTATION_DENIED_TOOLS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        Self {
            allowed_toolsets,
            allowed_tools: None,
            denied_tools,
            forbid_toolset_mutation: true,
            max_delegation_depth: None,
        }
    }

    /// Monotonically narrows this locked policy for a nested child subagent.
    /// The child can NEVER widen `allowed_toolsets`, `allowed_tools`, or `max_delegation_depth`,
    /// nor lift any `denied_tools` or `forbid_toolset_mutation`.
    pub fn narrow_for_child(
        &self,
        requested_toolsets: Option<&[ToolsetId]>,
        requested_max_depth: Option<usize>,
    ) -> Self {
        let allowed_toolsets: BTreeSet<ToolsetId> = match requested_toolsets {
            Some(req) if !req.is_empty() => req
                .iter()
                .copied()
                .filter(|ts| self.allowed_toolsets.contains(ts))
                .collect(),
            _ => self.allowed_toolsets.clone(),
        };
        let mut denied_tools = self.denied_tools.clone();
        for name in SUBAGENT_MUTATION_DENIED_TOOLS {
            denied_tools.insert((*name).to_string());
        }
        let max_delegation_depth = match (self.max_delegation_depth, requested_max_depth) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        Self {
            allowed_toolsets,
            allowed_tools: self.allowed_tools.clone(),
            denied_tools,
            forbid_toolset_mutation: true,
            max_delegation_depth,
        }
    }

    pub fn is_mutation_tool_name(name: &str) -> bool {
        SUBAGENT_MUTATION_DENIED_TOOLS.contains(&name)
    }

    pub fn is_tool_permitted(&self, tool_name: &str, toolset: Option<ToolsetId>) -> bool {
        if self.forbid_toolset_mutation && Self::is_mutation_tool_name(tool_name) {
            return false;
        }
        if self.denied_tools.contains(tool_name) {
            return false;
        }
        if let Some(ts) = toolset {
            if !self.allowed_toolsets.contains(&ts) {
                return false;
            }
        }
        if let Some(ref allow) = self.allowed_tools {
            if !allow.contains(tool_name) {
                return false;
            }
        }
        true
    }
}

/// Manages active toolsets, presets, custom toolset compositions, and per-tool enablement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolsetRegistry {
    pub active_preset: Option<ToolsetPreset>,
    pub enabled_toolsets: BTreeSet<ToolsetId>,
    pub custom_toolsets: HashMap<String, CustomToolset>,
    pub active_custom_toolset: Option<String>,
    pub disabled_tools: HashSet<String>,
    pub extra_enabled_tools: HashSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_policy: Option<LockedToolPolicy>,
}

impl Default for ToolsetRegistry {
    fn default() -> Self {
        Self::from_preset(ToolsetPreset::Full)
    }
}

impl ToolsetRegistry {
    pub fn from_preset(preset: ToolsetPreset) -> Self {
        let enabled_toolsets: BTreeSet<ToolsetId> = preset.toolsets().into_iter().collect();
        Self {
            active_preset: Some(preset),
            enabled_toolsets,
            custom_toolsets: HashMap::new(),
            active_custom_toolset: None,
            disabled_tools: HashSet::new(),
            extra_enabled_tools: HashSet::new(),
            locked_policy: None,
        }
    }

    pub fn from_toolsets(toolsets: impl IntoIterator<Item = ToolsetId>) -> Self {
        let mut enabled: BTreeSet<ToolsetId> = toolsets.into_iter().collect();
        enabled.insert(ToolsetId::Core);
        Self {
            active_preset: None,
            enabled_toolsets: enabled,
            custom_toolsets: HashMap::new(),
            active_custom_toolset: None,
            disabled_tools: HashSet::new(),
            extra_enabled_tools: HashSet::new(),
            locked_policy: None,
        }
    }

    /// Creates a registry permanently bounded by `policy`.
    /// Deliberately does NOT auto-insert `ToolsetId::Core` or any mutation capability.
    pub fn new_locked(policy: LockedToolPolicy) -> Self {
        let enabled_toolsets = policy.allowed_toolsets.clone();
        let disabled_tools = policy.denied_tools.clone();
        Self {
            active_preset: None,
            enabled_toolsets,
            custom_toolsets: HashMap::new(),
            active_custom_toolset: None,
            disabled_tools,
            extra_enabled_tools: HashSet::new(),
            locked_policy: Some(policy),
        }
    }

    pub fn locked_policy(&self) -> Option<&LockedToolPolicy> {
        self.locked_policy.as_ref()
    }

    /// Returns the effective upper-bound set of enabled toolsets for this registry.
    pub fn effective_allowed_toolsets(&self) -> BTreeSet<ToolsetId> {
        if let Some(ref policy) = self.locked_policy {
            self.enabled_toolsets
                .intersection(&policy.allowed_toolsets)
                .copied()
                .collect()
        } else {
            self.enabled_toolsets.clone()
        }
    }

    /// Monotonically derives a locked child policy bounded by this parent registry.
    /// Child toolsets are always intersected with the parent's effective allowed toolsets.
    pub fn derive_child_locked_policy(
        &self,
        requested_toolsets: Option<&[ToolsetId]>,
        max_depth: Option<usize>,
    ) -> LockedToolPolicy {
        let effective_parent = self.effective_allowed_toolsets();
        let mut child_policy = if let Some(ref parent_locked) = self.locked_policy {
            let mut narrowed = parent_locked.narrow_for_child(requested_toolsets, max_depth);
            narrowed
                .allowed_toolsets
                .retain(|ts| effective_parent.contains(ts));
            narrowed
        } else {
            let allowed: BTreeSet<ToolsetId> = match requested_toolsets {
                Some(req) if !req.is_empty() => req
                    .iter()
                    .copied()
                    .filter(|ts| effective_parent.contains(ts))
                    .collect(),
                _ => effective_parent,
            };
            let mut pol = LockedToolPolicy::for_generic_subagent(allowed);
            pol.max_delegation_depth = max_depth;
            pol
        };
        for disabled in &self.disabled_tools {
            child_policy.denied_tools.insert(disabled.clone());
        }
        child_policy
    }

    pub fn is_mutation_locked(&self) -> bool {
        self.locked_policy
            .as_ref()
            .is_some_and(|p| p.forbid_toolset_mutation)
    }

    pub fn apply_preset(&mut self, preset: ToolsetPreset) {
        let _ = self.try_apply_preset(preset);
    }

    pub fn try_apply_preset(&mut self, preset: ToolsetPreset) -> Result<(), String> {
        if self.is_mutation_locked() {
            return Err("Toolset mutation is locked by immutable subagent policy".into());
        }
        let requested: BTreeSet<ToolsetId> = preset.toolsets().into_iter().collect();
        if let Some(ref policy) = self.locked_policy {
            if !requested.is_subset(&policy.allowed_toolsets) {
                return Err(format!(
                    "Preset '{}' exceeds locked subagent toolset policy",
                    preset.as_str()
                ));
            }
        }
        self.active_preset = Some(preset);
        self.active_custom_toolset = None;
        self.enabled_toolsets = requested;
        self.disabled_tools.clear();
        self.extra_enabled_tools.clear();
        Ok(())
    }

    pub fn register_custom_toolset(&mut self, custom: CustomToolset) {
        if self.is_mutation_locked() {
            return;
        }
        self.custom_toolsets.insert(custom.name.clone(), custom);
    }

    pub fn apply_custom_toolset(&mut self, name: &str) -> Result<(), String> {
        if self.is_mutation_locked() {
            return Err("Toolset mutation is locked by immutable subagent policy".into());
        }
        let custom = self
            .custom_toolsets
            .get(name)
            .cloned()
            .ok_or_else(|| format!("Custom toolset '{name}' not found"))?;
        let mut next_toolsets: BTreeSet<ToolsetId> = custom.toolsets.into_iter().collect();
        next_toolsets.insert(ToolsetId::Core);
        if let Some(ref policy) = self.locked_policy {
            if !next_toolsets.is_subset(&policy.allowed_toolsets) {
                return Err(format!(
                    "Custom toolset '{}' exceeds locked subagent toolset policy",
                    custom.name
                ));
            }
        }
        self.active_preset = None;
        self.active_custom_toolset = Some(custom.name);
        self.enabled_toolsets = next_toolsets;
        self.extra_enabled_tools = custom.included_tools.into_iter().collect();
        self.disabled_tools = custom.excluded_tools.into_iter().collect();
        Ok(())
    }

    pub fn enable(&mut self, toolset: ToolsetId) -> bool {
        if self.is_mutation_locked() {
            return false;
        }
        if let Some(ref policy) = self.locked_policy {
            if !policy.allowed_toolsets.contains(&toolset) {
                return false;
            }
        }
        self.enabled_toolsets.insert(toolset)
    }

    pub fn disable(&mut self, toolset: ToolsetId) -> bool {
        if self.is_mutation_locked() {
            return false;
        }
        self.enabled_toolsets.remove(&toolset)
    }

    pub fn enable_by_name(&mut self, name: &str) -> Result<Vec<ToolsetId>, String> {
        if self.is_mutation_locked() {
            return Err("Toolset mutation is locked by immutable subagent policy".into());
        }
        if let Some(preset) = ToolsetPreset::from_str(name) {
            self.try_apply_preset(preset)?;
            return Ok(self.enabled_toolsets.iter().copied().collect());
        }
        if self.custom_toolsets.contains_key(name) {
            self.apply_custom_toolset(name)?;
            return Ok(self.enabled_toolsets.iter().copied().collect());
        }
        let id = ToolsetId::from_str(name)
            .ok_or_else(|| format!("Unknown toolset or preset '{name}'"))?;
        if let Some(ref policy) = self.locked_policy {
            if !policy.allowed_toolsets.contains(&id) {
                return Err(format!(
                    "Toolset '{}' is blocked by immutable subagent policy",
                    id.as_str()
                ));
            }
        }
        self.enable(id);
        Ok(vec![id])
    }

    pub fn disable_by_name(&mut self, name: &str) -> Result<ToolsetId, String> {
        if self.is_mutation_locked() {
            return Err("Toolset mutation is locked by immutable subagent policy".into());
        }
        let id = ToolsetId::from_str(name)
            .ok_or_else(|| format!("Unknown toolset '{name}'"))?;
        if id == ToolsetId::Core {
            return Err("Cannot disable 'core' toolset".into());
        }
        self.disable(id);
        Ok(id)
    }

    pub fn is_toolset_enabled(&self, id: ToolsetId) -> bool {
        if let Some(ref policy) = self.locked_policy {
            if !policy.allowed_toolsets.contains(&id) {
                return false;
            }
        }
        self.enabled_toolsets.contains(&id)
    }

    pub fn is_tool_enabled(&self, spec: &HermesToolSpec) -> bool {
        if let Some(ref policy) = self.locked_policy {
            if !policy.is_tool_permitted(&spec.name, Some(spec.toolset)) {
                return false;
            }
        }
        if self.disabled_tools.contains(&spec.name) {
            return false;
        }
        if self.extra_enabled_tools.contains(&spec.name) {
            return true;
        }
        if self.locked_policy.is_none()
            && matches!(
                spec.name.as_str(),
                "browser_subagent" | "browser_subagent_close"
            )
            && self.enabled_toolsets.contains(&ToolsetId::Web)
        {
            return true;
        }
        self.enabled_toolsets.contains(&spec.toolset)
    }

    pub fn active_specs(&self) -> Vec<HermesToolSpec> {
        all_builtin_tool_specs()
            .into_iter()
            .filter(|spec| self.is_tool_enabled(spec))
            .collect()
    }

    pub fn summary_json(&self) -> Value {
        let all_specs = all_builtin_tool_specs();
        let toolsets: Vec<Value> = ToolsetId::ALL
            .iter()
            .map(|id| {
                let tools: Vec<&str> = all_specs
                    .iter()
                    .filter(|s| s.toolset == *id)
                    .map(|s| s.name.as_str())
                    .collect();
                json!({
                    "id": id.as_str(),
                    "enabled": self.enabled_toolsets.contains(id),
                    "description": id.description(),
                    "tools": tools,
                })
            })
            .collect();
        json!({
            "active_preset": self.active_preset.map(|p| p.as_str()),
            "active_custom_toolset": self.active_custom_toolset,
            "enabled_count": self.enabled_toolsets.len(),
            "total_toolsets": ToolsetId::ALL.len(),
            "active_tool_count": self.active_specs().len(),
            "toolsets": toolsets,
        })
    }
}

fn default_parallel_safe() -> bool {
    false
}

/// Complete specification of a Hermes tool, capable of emitting OpenAI & Anthropic JSON schemas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HermesToolSpec {
    pub name: String,
    pub toolset: ToolsetId,
    pub description: String,
    pub parameters_schema: Value,
    pub risk_level: ToolRiskLevel,
    pub requires_approval: bool,
    pub read_only: bool,
    /// Whether this tool can safely run concurrently with other read-only tools in a `JoinSet`.
    /// Stateful shared-session tools (e.g. `browser_snapshot`, `browser_screenshot`,
    /// `browser_wait_for`, `browser_extract_text`) keep `read_only = true` while setting
    /// `parallel_safe = false` to prevent concurrent contention on a single browser tab.
    #[serde(default = "default_parallel_safe")]
    pub parallel_safe: bool,
}

impl HermesToolSpec {
    pub fn new(
        name: impl Into<String>,
        toolset: ToolsetId,
        description: impl Into<String>,
        parameters_schema: Value,
        risk_level: ToolRiskLevel,
        read_only: bool,
    ) -> Self {
        let requires_approval = risk_level.requires_explicit_confirmation();
        Self {
            name: name.into(),
            toolset,
            description: description.into(),
            parameters_schema,
            risk_level,
            requires_approval,
            read_only,
            parallel_safe: read_only,
        }
    }

    pub fn with_parallel_safe(mut self, parallel_safe: bool) -> Self {
        self.parallel_safe = parallel_safe;
        self
    }

    /// Generates an OpenAI `/v1/chat/completions` function calling schema object.
    pub fn to_openai_tool(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.description,
                "parameters": self.parameters_schema,
            }
        })
    }

    /// Generates an Anthropic `/v1/messages` tool schema object.
    pub fn to_anthropic_tool(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "input_schema": self.parameters_schema,
        })
    }
}

pub fn export_openai_tools(specs: &[HermesToolSpec]) -> Vec<Value> {
    specs.iter().map(HermesToolSpec::to_openai_tool).collect()
}

pub fn export_anthropic_tools(specs: &[HermesToolSpec]) -> Vec<Value> {
    specs.iter().map(HermesToolSpec::to_anthropic_tool).collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HermesToolCall {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HermesToolArtifact {
    pub kind: String,
    pub name: String,
    pub mime_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
    #[serde(default)]
    pub metadata: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HermesUiAction {
    pub action_type: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HermesInlineButton {
    pub label: String,
    pub callback_data: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HermesToolResult {
    pub tool_call_id: String,
    pub tool_name: String,
    pub success: bool,
    pub output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<HermesToolArtifact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ui_actions: Vec<HermesUiAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline_buttons: Vec<HermesInlineButton>,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_turn: Option<TurnSuspendSpec>,
    /// Authoritative host-collected facts rendered out-of-band (never produced by untrusted tool/subagent prose).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_host_facts: Option<String>,
    /// Marks `output` as untrusted external content that `run_agent_loop` MUST wrap in a dynamic anti-escape fence.
    #[serde(default)]
    pub output_is_untrusted: bool,
}

impl HermesToolResult {
    pub fn ok(
        tool_name: impl Into<String>,
        output: impl Into<String>,
        structured: Option<Value>,
    ) -> Self {
        Self {
            tool_call_id: String::new(),
            tool_name: tool_name.into(),
            success: true,
            output: output.into(),
            structured,
            artifacts: Vec::new(),
            ui_actions: Vec::new(),
            inline_buttons: Vec::new(),
            duration_ms: 0,
            error: None,
            suspend_turn: None,
            trusted_host_facts: None,
            output_is_untrusted: false,
        }
    }

    pub fn err(tool_name: impl Into<String>, message: impl Into<String>) -> Self {
        let msg = message.into();
        Self {
            tool_call_id: String::new(),
            tool_name: tool_name.into(),
            success: false,
            output: format!("Error: {msg}"),
            structured: Some(json!({ "error": msg })),
            artifacts: Vec::new(),
            ui_actions: Vec::new(),
            inline_buttons: Vec::new(),
            duration_ms: 0,
            error: Some(msg),
            suspend_turn: None,
            trusted_host_facts: None,
            output_is_untrusted: false,
        }
    }

    pub fn with_call_id(mut self, id: impl Into<String>) -> Self {
        self.tool_call_id = id.into();
        self
    }

    pub fn with_duration(mut self, duration_ms: u64) -> Self {
        self.duration_ms = duration_ms;
        self
    }

    pub fn with_artifact(mut self, artifact: HermesToolArtifact) -> Self {
        self.artifacts.push(artifact);
        self
    }

    pub fn with_ui_action(mut self, action: HermesUiAction) -> Self {
        self.ui_actions.push(action);
        self
    }

    pub fn with_inline_buttons(mut self, buttons: Vec<HermesInlineButton>) -> Self {
        self.inline_buttons.extend(buttons);
        self
    }

    pub fn with_suspend_turn(mut self, spec: TurnSuspendSpec) -> Self {
        self.suspend_turn = Some(spec);
        self
    }

    pub fn with_trusted_host_facts(mut self, facts: impl Into<String>) -> Self {
        self.trusted_host_facts = Some(facts.into());
        self
    }

    pub fn with_untrusted_output(mut self, untrusted: bool) -> Self {
        self.output_is_untrusted = untrusted;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubagentDelegationRequest {
    pub task_id: String,
    pub parent_session_id: String,
    pub role: String,
    pub prompt: String,
    pub toolsets: Vec<ToolsetId>,
    pub model: Option<String>,
    pub depth: usize,
    pub max_depth: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubagentDelegationOutcome {
    pub task_id: String,
    pub role: String,
    pub success: bool,
    pub summary: String,
    pub tool_calls_used: usize,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClarifyPrompt {
    pub prompt_id: String,
    pub question: String,
    pub options: Vec<String>,
    pub allow_free_text: bool,
    pub multi_select: bool,
}

/// Decoupled async bridge allowing `hermes-runtime` to wire `HermesStateStore`,
/// `MemoryManager`, `SkillsManager`, real subagents, and UI event sinks into tools
/// without creating circular module dependencies.
pub trait HermesStateBridge: Send + Sync {
    fn memory_op<'a>(&'a self, args: &'a Value) -> BoxFuture<'a, Result<Value, String>>;
    fn skill_op<'a>(&'a self, args: &'a Value) -> BoxFuture<'a, Result<Value, String>>;
    fn session_search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Value, String>>;
    fn honcho_op<'a>(&'a self, args: &'a Value) -> BoxFuture<'a, Result<Value, String>>;
    fn cron_op<'a>(&'a self, args: &'a Value) -> BoxFuture<'a, Result<Value, String>>;
    fn kanban_op<'a>(&'a self, action: &'a str, args: &'a Value) -> BoxFuture<'a, Result<Value, String>>;
    fn delegate_subagent<'a>(
        &'a self,
        req: SubagentDelegationRequest,
    ) -> BoxFuture<'a, Result<SubagentDelegationOutcome, String>>;
    fn emit_ui_action<'a>(&'a self, action: HermesUiAction) -> BoxFuture<'a, Result<Value, String>>;
    fn record_checkpoint<'a>(
        &'a self,
        _session_id: &'a str,
        _turn_index: u64,
        _file_path: &'a str,
        _original_content: Option<&'a [u8]>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn record_approval<'a>(&'a self, _approval: PendingApproval) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn connections_op<'a>(&'a self, _args: &'a Value) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async { Err("connections_op not bridged".to_string()) })
    }
    fn desktop_ui_inspect<'a>(&'a self) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async { Err("desktop_ui_inspect not bridged".to_string()) })
    }
    fn record_lineage<'a>(
        &'a self,
        _task_id: &'a str,
        _parent_session_id: Option<&'a str>,
        _role: &'a str,
        _status: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// Persistent SQLite convergence backend (implemented by `ServerDatabase` in `gpui_telegram_server`).
pub trait AgenticStateBackend: Send + Sync {
    fn connections_op<'a>(
        &'a self,
        scope_key: &'a str,
        args: &'a Value,
    ) -> BoxFuture<'a, Result<Value, String>>;
    fn desktop_ui_inspect<'a>(&'a self, scope_key: &'a str) -> BoxFuture<'a, Result<Value, String>>;
    fn desktop_ui_act<'a>(
        &'a self,
        scope_key: &'a str,
        action: HermesUiAction,
    ) -> BoxFuture<'a, Result<Value, String>>;
    fn record_lineage<'a>(
        &'a self,
        scope_key: &'a str,
        task_id: &'a str,
        parent_session_id: Option<&'a str>,
        role: &'a str,
        status: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;
    fn cron_op<'a>(
        &'a self,
        scope_key: &'a str,
        args: &'a Value,
    ) -> BoxFuture<'a, Result<Value, String>>;
    fn kanban_op<'a>(
        &'a self,
        scope_key: &'a str,
        action: &'a str,
        args: &'a Value,
    ) -> BoxFuture<'a, Result<Value, String>>;
    fn kv_set<'a>(
        &'a self,
        namespace: &'a str,
        key: &'a str,
        value: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;
    fn kv_get<'a>(
        &'a self,
        namespace: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>>;
    fn record_checkpoint<'a>(
        &'a self,
        session_id: &'a str,
        turn_index: u64,
        file_path: &'a str,
        original_content: Option<&'a [u8]>,
    ) -> BoxFuture<'a, Result<(), String>>;
    fn record_approval<'a>(
        &'a self,
        approval: PendingApproval,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// Caller metadata forwarded to `PlatformImBridge`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlatformImCaller {
    pub user_id: Option<u64>,
    pub chat_id: Option<i64>,
    pub bot_id: Option<i64>,
    pub bound_agent_id: Option<String>,
    pub session_id: String,
}

/// Native platform IM toolbox bridge implemented by `gpui_telegram_server`.
pub trait PlatformImBridge: Send + Sync {
    fn execute_im_tool<'a>(
        &'a self,
        tool_name: &'a str,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, std::result::Result<Value, String>>;
}

pub type ApprovalCallback = Arc<
    dyn Fn(&PendingApproval) -> Option<ApprovalDecisionAction> + Send + Sync,
>;
pub type UiActionCallback = Arc<dyn Fn(&HermesUiAction) + Send + Sync>;

/// Callback bridge for Mahayana/Fabushi native agent-to-agent messaging & roster management tools.
pub trait FabushiTeammateHandler: Send + Sync {
    fn send_to_agent(
        &self,
        from_agent_id: &str,
        active_chat_id: Option<i64>,
        target_id: &str,
        message: &str,
        priority: bool,
        caller_depth: usize,
    ) -> std::result::Result<Value, String>;

    fn create_agent(
        &self,
        creator_agent_id: &str,
        active_chat_id: Option<i64>,
        name: &str,
        description: &str,
        avatar_shape: Option<&str>,
        avatar_color: Option<&str>,
    ) -> std::result::Result<Value, String>;

    fn update_agent(
        &self,
        caller_agent_id: &str,
        target_agent_id: &str,
        name: Option<&str>,
        description: Option<&str>,
        avatar_shape: Option<&str>,
        avatar_color: Option<&str>,
    ) -> std::result::Result<Value, String>;
}

/// Execution context passed to every Hermes tool invocation.
#[derive(Clone)]
pub struct HermesToolContext {
    pub workspace_root: PathBuf,
    pub session_id: String,
    pub chat_id: Option<i64>,
    pub bot_id: Option<i64>,
    pub bound_agent_id: Option<String>,
    pub user_id: Option<u64>,
    pub turn_index: u64,
    pub caller_depth: usize,
    pub max_depth: usize,
    pub max_concurrent_subagents: usize,
    pub security: Arc<RwLock<SecurityEngine>>,
    pub toolsets: Arc<RwLock<ToolsetRegistry>>,
    pub checkpoints: Arc<Mutex<FileCheckpointManager>>,
    pub processes: Arc<ProcessRegistry>,
    pub mcp_registry: Arc<RwLock<McpRegistry>>,
    pub computer_broker: Arc<Mutex<ComputerLeaseBroker>>,
    pub computer_provider: Option<Arc<dyn ComputerCloudProvider>>,
    pub talk_coordinator: Arc<Mutex<TalkCoordinator>>,
    pub todos: Arc<Mutex<TodoStore>>,
    pub agentic_store: Arc<Mutex<LocalAgenticStore>>,
    pub cancellation: Arc<AtomicBool>,
    /// Ancestor turn cancellation flags linked one-way into this context (parent cancel -> child sees cancelled;
    /// child cancel never mutates any parent flag).
    pub parent_cancellations: Vec<Arc<AtomicBool>>,
    pub approval_callback: Option<ApprovalCallback>,
    pub ui_action_emitter: Option<UiActionCallback>,
    pub state_bridge: Option<Arc<dyn HermesStateBridge>>,
    pub teammate_handler: Option<Arc<dyn FabushiTeammateHandler>>,
    pub platform_im_bridge: Option<Arc<dyn PlatformImBridge>>,
    pub group_workspace_bridge: Option<Arc<dyn GroupWorkspaceBridge>>,
    pub permission_dock: Option<Arc<ToolPermissionDock>>,
    pub http_client: reqwest::Client,
    pub browser_cdp_url: Option<String>,
    pub bot_browser: Option<Arc<bot_browser::orchestrator::BotBrowserOrchestrator>>,
    pub browser_sessions: Option<Arc<super::browser_session::BrowserSessionRegistry>>,
    pub browser_ai_guards: Option<super::browser_session::TurnBrowserGuardMap>,
    pub terminal_backend: TerminalBackendConfig,
    pub watch_runtime: Option<Arc<WatchRuntime>>,
    pub browser_subagent_manager: Option<Arc<super::browser_subagent::BrowserSubagentManager>>,
    pub browser_sandbox: Option<Arc<bot_browser::SessionSandbox>>,
    pub browser_host_facts: Option<Arc<bot_browser::HostFactsCollector>>,
    pub browser_subagent_session_id: Option<String>,
    pub browser_subagent_tab_session_id: Option<String>,
    pub browser_session_allowed_origins: Option<Arc<RwLock<HashSet<String>>>>,
    pub browser_parent_event_tx: Option<tokio::sync::mpsc::Sender<super::HermesEvent>>,
    pub active_model: Option<String>,
    pub current_tool_call_id: Option<String>,
    /// Tool names dynamically hydrated on demand via `tool_describe` / `tool_call` during this turn.
    pub hydrated_tools: Arc<RwLock<HashSet<String>>>,
    pub agent_mode: AgentMode,
    pub plan_dir: PathBuf,
    pub tool_output_spiller: Option<Arc<ToolOutputSpiller>>,
    pub reverse_mcp_bridge: Option<Arc<ReverseMcpBridge>>,
}

impl HermesToolContext {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        let root = workspace_root.into();
        let plan_dir = root.join(DEFAULT_PLAN_REL_DIR);
        let default_spiller = Arc::new(ToolOutputSpiller::new(root.join(".fabushi")));
        let http_client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .user_agent("gpui_telegram_hermes/1.0")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            workspace_root: root.clone(),
            session_id: "default".into(),
            chat_id: None,
            bot_id: None,
            bound_agent_id: None,
            user_id: None,
            turn_index: 1,
            caller_depth: 0,
            max_depth: 3,
            max_concurrent_subagents: 4,
            security: Arc::new(RwLock::new(SecurityEngine::new(root))),
            toolsets: Arc::new(RwLock::new(ToolsetRegistry::from_preset(ToolsetPreset::Full))),
            checkpoints: Arc::new(Mutex::new(FileCheckpointManager::new())),
            processes: Arc::new(ProcessRegistry::new()),
            mcp_registry: Arc::new(RwLock::new(McpRegistry::new())),
            computer_broker: Arc::new(Mutex::new(ComputerLeaseBroker::new())),
            computer_provider: None,
            talk_coordinator: Arc::new(Mutex::new(TalkCoordinator::new())),
            todos: Arc::new(Mutex::new(TodoStore::new())),
            agentic_store: Arc::new(Mutex::new(LocalAgenticStore::new())),
            cancellation: Arc::new(AtomicBool::new(false)),
            parent_cancellations: Vec::new(),
            approval_callback: None,
            ui_action_emitter: None,
            state_bridge: None,
            teammate_handler: None,
            platform_im_bridge: None,
            group_workspace_bridge: None,
            permission_dock: None,
            http_client,
            browser_cdp_url: fabushi_harness::brand::BrandEnvResolver::resolve("BROWSER_CDP_URL")
                .map(|v| v.value),
            bot_browser: None,
            browser_sessions: None,
            browser_ai_guards: None,
            terminal_backend: TerminalBackendConfig::default(),
            watch_runtime: None,
            browser_subagent_manager: None,
            browser_sandbox: None,
            browser_host_facts: None,
            browser_subagent_session_id: None,
            browser_subagent_tab_session_id: None,
            browser_session_allowed_origins: None,
            browser_parent_event_tx: None,
            active_model: None,
            current_tool_call_id: None,
            hydrated_tools: Arc::new(RwLock::new(HashSet::new())),
            agent_mode: AgentMode::Build,
            plan_dir,
            tool_output_spiller: Some(default_spiller),
            reverse_mcp_bridge: None,
        }
    }

    pub fn with_agent_mode(mut self, mode: AgentMode) -> Self {
        self.agent_mode = mode;
        self
    }

    pub fn with_plan_dir(mut self, plan_dir: impl Into<PathBuf>) -> Self {
        self.plan_dir = plan_dir.into();
        self
    }

    pub fn with_tool_output_spiller(mut self, spiller: Arc<ToolOutputSpiller>) -> Self {
        self.tool_output_spiller = Some(spiller);
        self
    }

    pub fn with_reverse_mcp_bridge(mut self, bridge: Arc<ReverseMcpBridge>) -> Self {
        self.reverse_mcp_bridge = Some(bridge);
        self
    }

    pub fn with_session(mut self, session_id: impl Into<String>, turn_index: u64) -> Self {
        self.session_id = session_id.into();
        self.turn_index = turn_index;
        self
    }

    pub fn with_chat_and_bot(mut self, chat_id: Option<i64>, bot_id: Option<i64>) -> Self {
        self.chat_id = chat_id;
        self.bot_id = bot_id;
        self
    }

    pub fn with_user_id(mut self, user_id: Option<u64>) -> Self {
        self.user_id = user_id;
        self
    }

    pub fn with_computer_provider(mut self, provider: Arc<dyn ComputerCloudProvider>) -> Self {
        self.computer_provider = Some(provider);
        self
    }

    pub fn with_preset(mut self, preset: ToolsetPreset) -> Self {
        self.toolsets = Arc::new(RwLock::new(ToolsetRegistry::from_preset(preset)));
        self
    }

    pub fn with_approval_mode(self, mode: ApprovalMode) -> Self {
        if let Ok(mut sec) = self.security.write() {
            sec.approvals.default_mode = mode;
            sec.approvals.set_session_mode(self.session_id.clone(), mode);
        }
        self
    }

    pub fn with_state_bridge(mut self, bridge: Arc<dyn HermesStateBridge>) -> Self {
        self.state_bridge = Some(bridge);
        self
    }

    pub fn with_teammate_handler(mut self, handler: Arc<dyn FabushiTeammateHandler>) -> Self {
        self.teammate_handler = Some(handler);
        self
    }

    pub fn with_platform_im_bridge(mut self, bridge: Arc<dyn PlatformImBridge>) -> Self {
        self.platform_im_bridge = Some(bridge);
        self
    }

    pub fn with_group_workspace_bridge(mut self, bridge: Arc<dyn GroupWorkspaceBridge>) -> Self {
        self.group_workspace_bridge = Some(bridge);
        self
    }

    pub fn with_permission_dock(mut self, dock: Arc<ToolPermissionDock>) -> Self {
        self.permission_dock = Some(dock);
        self
    }

    pub fn with_bound_agent_id(mut self, agent_id: impl Into<String>) -> Self {
        self.bound_agent_id = Some(agent_id.into());
        self
    }

    pub fn with_mcp_registry(mut self, registry: Arc<RwLock<McpRegistry>>) -> Self {
        self.mcp_registry = registry;
        self
    }

    pub fn with_ui_emitter(mut self, emitter: UiActionCallback) -> Self {
        self.ui_action_emitter = Some(emitter);
        self
    }

    pub fn with_approval_callback(mut self, cb: ApprovalCallback) -> Self {
        self.approval_callback = Some(cb);
        self
    }

    pub fn with_browser_cdp_url(mut self, url: impl Into<String>) -> Self {
        self.browser_cdp_url = Some(url.into());
        self
    }

    pub fn with_bot_browser(
        mut self,
        orchestrator: Arc<bot_browser::orchestrator::BotBrowserOrchestrator>,
    ) -> Self {
        self.bot_browser = Some(orchestrator);
        self
    }

    pub fn with_browser_sessions(
        mut self,
        registry: Arc<super::browser_session::BrowserSessionRegistry>,
    ) -> Self {
        self.browser_sessions = Some(registry);
        self
    }

    pub fn with_browser_turn_scope(mut self) -> Self {
        self.browser_ai_guards = Some(Arc::new(tokio::sync::Mutex::new(HashMap::new())));
        self
    }

    pub fn with_watch_runtime(mut self, runtime: Arc<WatchRuntime>) -> Self {
        self.watch_runtime = Some(runtime);
        self
    }

    pub fn cancel(&self) {
        self.cancellation.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancellation.load(Ordering::SeqCst)
            || self
                .parent_cancellations
                .iter()
                .any(|flag| flag.load(Ordering::SeqCst))
    }

    /// Creates an isolated child context for subagent delegation with monotonically narrowed
    /// toolset policy, one-way linked parent cancellation, and an isolated non-Yolo `SecurityEngine`.
    pub fn child_for_subagent(
        &self,
        child_session_id: impl Into<String>,
        allowed_toolsets: Option<&[ToolsetId]>,
    ) -> Self {
        let mut child = self.clone();
        child.session_id = child_session_id.into();
        child.caller_depth = self.caller_depth.saturating_add(1);
        child.max_depth = self.max_depth;
        child.cancellation = Arc::new(AtomicBool::new(self.is_cancelled()));
        child.parent_cancellations = self.parent_cancellations.clone();
        child.parent_cancellations.push(Arc::clone(&self.cancellation));
        child.browser_ai_guards = None;
        child.browser_subagent_manager = None;
        child.browser_sandbox = None;
        child.browser_host_facts = None;
        child.browser_subagent_session_id = None;
        child.browser_subagent_tab_session_id = None;
        child.browser_session_allowed_origins = None;
        child.current_tool_call_id = None;
        child.hydrated_tools = Arc::new(RwLock::new(HashSet::new()));
        // Isolate security engine so parent Yolo/session grants never leak to delegated subagents.
        let child_security = self
            .security
            .read()
            .map(|sec| sec.for_delegated_subagent())
            .unwrap_or_else(|_| {
                SecurityEngine::new(&self.workspace_root).with_mode(super::security::ApprovalMode::Strict)
            });
        child.security = Arc::new(RwLock::new(child_security));
        // Monotonically narrow toolsets against parent's effective allowed set.
        if let Ok(reg) = self.toolsets.read() {
            let policy = reg.derive_child_locked_policy(allowed_toolsets, Some(self.max_depth));
            child.toolsets = Arc::new(RwLock::new(ToolsetRegistry::new_locked(policy)));
        } else {
            let policy = LockedToolPolicy::for_generic_subagent(std::iter::empty());
            child.toolsets = Arc::new(RwLock::new(ToolsetRegistry::new_locked(policy)));
        }
        child
    }

    pub fn emit_ui(&self, action: &HermesUiAction) {
        if let Some(cb) = &self.ui_action_emitter {
            cb(action);
        }
        if let Ok(mut store) = self.agentic_store.lock() {
            store.ui_action_log.push(action.clone());
        }
    }
}

/// Complete catalog of all 58 Hermes tools across all 28 toolsets.
pub fn all_builtin_tool_specs() -> Vec<HermesToolSpec> {
    let mut specs = vec![
        // 1. Core (3)
        HermesToolSpec::new(
            "toolset_list",
            ToolsetId::Core,
            "List all Fabushi toolsets, their enabled status, and included tools.",
            json!({
                "type": "object",
                "properties": {
                    "only_enabled": { "type": "boolean", "description": "If true, list only enabled toolsets" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "toolset_enable",
            ToolsetId::Core,
            "Enable a Fabushi toolset, preset bundle, or custom toolset by name.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Toolset, preset, or custom toolset name" }
                },
                "required": ["name"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "toolset_disable",
            ToolsetId::Core,
            "Disable a Fabushi toolset by name.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Toolset name to disable" }
                },
                "required": ["name"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            fabushi_harness::tools::catalog::META_TOOL_SEARCH,
            ToolsetId::Core,
            "Search available built-in and external MCP tools by keyword or intent using Okapi BM25 ranking without loading all schemas into context.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Keywords or natural-language task intent" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 25, "description": "Maximum matching tools to return (default 8)" }
                },
                "required": ["query"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            fabushi_harness::tools::catalog::META_TOOL_DESCRIBE,
            ToolsetId::Core,
            "Fetch full JSON parameter schema(s) for one or more deferred built-in or MCP tools and hydrate them into the active turn's tool list for subsequent iterations.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Exact tool name to describe and hydrate" },
                    "names": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of exact tool names to describe and hydrate in one call"
                    }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            fabushi_harness::tools::catalog::META_TOOL_CALL,
            ToolsetId::Core,
            "Invoke any permitted built-in or external MCP tool by exact name and JSON arguments object (enforcing the same toolset, policy, TIR, and approval gates).",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Exact target tool name" },
                    "arguments": { "type": "object", "description": "JSON arguments object for the target tool" }
                },
                "required": ["name"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "sleep_and_watch",
            ToolsetId::Core,
            "Enter zero-token Active Sleep ONLY for genuinely long-running tasks (>= 20s) such as background terminal builds/tests, long AI/media generation, downloads, or delayed timers. NEVER use sleep_and_watch for fast browser UI interactions (button clicks, form saves, dropdown selections, SPA tab switches, toast checks, or waits under 20s) — browser actions already settle and return transient toast/alert messages plus a refreshed snapshot inline, and short waits belong in `browser_wait_for`.",
            json!({
                "type": "object",
                "properties": {
                    "label": { "type": "string", "description": "Concise human-readable title shown in the Background Tasks UI (e.g. 'Run unit tests', '等待 Gemini 生成文章')" },
                    "resume_goal": { "type": "string", "description": "Clear instruction describing what you will do immediately upon wakeup" },
                    "timeout_secs": { "type": "integer", "minimum": 5, "maximum": 3600, "description": "Maximum seconds to watch before waking with TimedOut (default 600; use >= 20s for background watch)" },
                    "targets": {
                        "type": "array",
                        "description": "One or more watch targets; whichever fires first wakes the bot",
                        "items": {
                            "type": "object",
                            "properties": {
                                "type": { "type": "string", "enum": ["terminal_process", "browser_tab", "file_path", "http_endpoint", "timer"] },
                                "process_id": { "type": "string" },
                                "wake_on_exit": { "type": "boolean" },
                                "stdout_pattern": { "type": "string" },
                                "stderr_pattern": { "type": "string" },
                                "stall_timeout_secs": { "type": "integer", "minimum": 5 },
                                "session_id": { "type": "string" },
                                "selector_present": { "type": "string" },
                                "selector_gone": { "type": "string" },
                                "text_contains": { "type": "string" },
                                "text_absent": { "type": "string" },
                                "text_stable_secs": { "type": "integer", "minimum": 1 },
                                "url_contains": { "type": "string" },
                                "url_changed_from": { "type": "string" },
                                "js_condition": { "type": "string" },
                                "wake_on_anomaly": { "type": "boolean" },
                                "poll_interval_ms": { "type": "integer", "minimum": 400 },
                                "path": { "type": "string" },
                                "condition": { "type": "string", "enum": ["exists", "modified", "size_stable", "contains"] },
                                "needle": { "type": "string" },
                                "stable_secs": { "type": "integer", "minimum": 1 },
                                "url": { "type": "string" },
                                "expect_status": { "type": "integer" },
                                "body_contains": { "type": "string" },
                                "wake_on_error": { "type": "boolean" },
                                "delay_secs": { "type": "integer", "minimum": 1 }
                            }
                        }
                    },
                    "process_id": { "type": "string", "description": "Shorthand: watch a background terminal process_id until exit or pattern match" },
                    "stdout_pattern": { "type": "string" },
                    "stderr_pattern": { "type": "string" },
                    "browser_session_id": { "type": "string", "description": "Shorthand: watch a browser tab session_id (defaults to active browser tab)" },
                    "selector_present": { "type": "string" },
                    "selector_gone": { "type": "string" },
                    "text_contains": { "type": "string" },
                    "text_absent": { "type": "string" },
                    "text_stable_secs": { "type": "integer", "minimum": 1 },
                    "url_contains": { "type": "string" },
                    "url_changed_from": { "type": "string" },
                    "js_condition": { "type": "string" },
                    "wake_on_anomaly": { "type": "boolean" },
                    "stall_timeout_secs": { "type": "integer", "minimum": 5 },
                    "file_path": { "type": "string" },
                    "http_url": { "type": "string" },
                    "delay_secs": { "type": "integer", "minimum": 1 }
                },
                "required": ["resume_goal"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "watch_list",
            ToolsetId::Core,
            "List active and recent background watched tasks for this session.",
            json!({
                "type": "object",
                "properties": {
                    "active_only": { "type": "boolean", "description": "If true, only list currently running/watching tasks" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "watch_cancel",
            ToolsetId::Core,
            "Cancel an active background watch task by watch_id (optionally killing its linked background process).",
            json!({
                "type": "object",
                "properties": {
                    "watch_id": { "type": "string" },
                    "kill_process": { "type": "boolean", "description": "If true and this watch targets a terminal process, also kill the process" }
                },
                "required": ["watch_id"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        // 2. File (5) & Workspace (1)
        HermesToolSpec::new(
            "read_file",
            ToolsetId::File,
            "Read a workspace file with line numbers, optional line range/offset/limit, and binary protection.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 },
                    "offset": { "type": "integer", "minimum": 1 },
                    "limit": { "type": "integer", "minimum": 1 },
                    "with_line_numbers": { "type": "boolean" }
                },
                "required": ["path"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "write_file",
            ToolsetId::File,
            "Create or overwrite a workspace file with automatic pre-write checkpoint snapshot for rollback.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "append": { "type": "boolean" }
                },
                "required": ["path", "content"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "patch",
            ToolsetId::File,
            "Apply exact/fuzzy whitespace search-and-replace or V4A/unified patch hunks with automatic rollback checkpoint.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" },
                    "patch": { "type": "string", "description": "Optional V4A or unified diff patch text" },
                    "replace_all": { "type": "boolean" }
                },
                "required": ["path"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "search_files",
            ToolsetId::File,
            "Pure-Rust regex content search and glob file finder respecting workspace ignore rules.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "path": { "type": "string" },
                    "glob": { "type": "string" },
                    "mode": { "type": "string", "enum": ["content", "files"] },
                    "case_insensitive": { "type": "boolean" },
                    "is_regex": { "type": "boolean" },
                    "max_results": { "type": "integer", "minimum": 1 }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "list_dir",
            ToolsetId::File,
            "List directory contents sorted by directories then files.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "recursive": { "type": "boolean" },
                    "max_depth": { "type": "integer", "minimum": 1 },
                    "include_hidden": { "type": "boolean" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "workspace_rollback",
            ToolsetId::Workspace,
            "Inspect file checkpoints or atomically roll back modified/created files for a turn.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["rollback", "list"] },
                    "turn_index": { "type": "integer" }
                }
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        // 3. Todo & Planning (3)
        HermesToolSpec::new(
            "todo_write",
            ToolsetId::Todo,
            "Update or replace the structured session task checklist. ONLY use for genuinely complex multi-phase tasks (3+ distinct milestones across multiple tool calls); NEVER call for simple replies, single-target checks, brief follow-up turns, or trivial actions.",
            json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "content": { "type": "string" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "cancelled"] },
                                "priority": { "type": "string" }
                            },
                            "required": ["content", "status"]
                        }
                    }
                },
                "required": ["todos"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "todo_read",
            ToolsetId::Todo,
            "Read the current structured session task checklist.",
            json!({ "type": "object", "properties": {} }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "plan_create",
            ToolsetId::Planning,
            "Create a structured implementation plan with ordered steps and optional todo sync. ONLY use when a task truly requires multi-phase coordination (3+ milestones); skip for simple questions or single-step follow-ups.",
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "goal": { "type": "string" },
                    "steps": { "type": "array", "items": { "type": "string" } },
                    "sync_todos": { "type": "boolean" }
                },
                "required": ["title", "steps"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        // 4. Terminal & Code Execution (6)
        HermesToolSpec::new(
            "terminal",
            ToolsetId::Terminal,
            "Execute a shell command across Local/Docker/SSH/Singularity/Modal/Daytona backends with TIR & danger gates. For long-running builds/tests/scripts, set `background: true` (and optionally `auto_watch: true` + `label` + `resume_goal`) so the task appears in Background Tasks and wakes you automatically upon completion.",
            json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "workdir": { "type": "string" },
                    "timeout_ms": { "type": "integer", "minimum": 100 },
                    "background": { "type": "boolean" },
                    "label": { "type": "string", "description": "Human-readable task label shown in Background Tasks UI when background=true" },
                    "auto_watch": { "type": "boolean", "description": "When background=true, immediately enter zero-token Active Sleep and wake automatically when the process finishes" },
                    "resume_goal": { "type": "string", "description": "Instruction for what to do next when woken after the background command completes" },
                    "watch_timeout_secs": { "type": "integer", "minimum": 5, "maximum": 3600 },
                    "stall_timeout_secs": { "type": "integer", "minimum": 5 },
                    "backend": { "type": "string", "enum": ["local", "docker", "ssh", "singularity", "modal", "daytona"] },
                    "max_output_bytes": { "type": "integer" }
                },
                "required": ["command"]
            }),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "process_list",
            ToolsetId::Terminal,
            "List active and recently exited background processes from the ProcessRegistry.",
            json!({ "type": "object", "properties": {} }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "process_poll",
            ToolsetId::Terminal,
            "Poll stdout/stderr output and exit status for a background process.",
            json!({
                "type": "object",
                "properties": {
                    "process_id": { "type": "string" },
                    "wait_ms": { "type": "integer" }
                },
                "required": ["process_id"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "process_write",
            ToolsetId::Terminal,
            "Write stdin input to a running background process.",
            json!({
                "type": "object",
                "properties": {
                    "process_id": { "type": "string" },
                    "input": { "type": "string" },
                    "eof": { "type": "boolean" }
                },
                "required": ["process_id", "input"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "process_kill",
            ToolsetId::Terminal,
            "Terminate a running background process.",
            json!({
                "type": "object",
                "properties": {
                    "process_id": { "type": "string" }
                },
                "required": ["process_id"]
            }),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "execute_code",
            ToolsetId::CodeExecution,
            "Execute safe pure-Rust expressions or bounded subprocess code (python3/node/sh) with zero env secret leakage.",
            json!({
                "type": "object",
                "properties": {
                    "language": { "type": "string", "enum": ["expr", "math", "rust_expr", "json", "python", "python3", "node", "javascript", "sh"] },
                    "code": { "type": "string" },
                    "timeout_ms": { "type": "integer" },
                    "allowed_tools": { "type": "array", "items": { "type": "string" } },
                    "input": {}
                },
                "required": ["language", "code"]
            }),
            ToolRiskLevel::High,
            false,
        ),
        // 5. Web & Built-in CEF Browser + Zero-Knowledge Vault / Assist (12)
        HermesToolSpec::new(
            "web_search",
            ToolsetId::Web,
            "Search the web via DuckDuckGo, SearXNG, Tavily, Perplexity, or Brave Search.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "provider": { "type": "string", "enum": ["duckduckgo", "searxng", "tavily", "perplexity", "brave"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20 },
                    "endpoint_url": { "type": "string" }
                },
                "required": ["query"]
            }),
            ToolRiskLevel::Low,
            true,
        ),
        HermesToolSpec::new(
            "web_extract",
            ToolsetId::Web,
            "Fetch a web page and extract clean Markdown content with prompt-injection scanning.",
            json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "max_chars": { "type": "integer" },
                    "include_links": { "type": "boolean" }
                },
                "required": ["url"]
            }),
            ToolRiskLevel::Low,
            true,
        ),
        HermesToolSpec::new(
            "browser_navigate",
            ToolsetId::Browser,
            "Navigate the synchronized built-in browser session to an http/https URL (or `action`: 'back' | 'forward' | 'reload'), update the live preview, and return transient alerts plus a compact refreshed DOM snapshot inline.",
            json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Target http/https URL (required when action is 'goto' or omitted)" },
                    "action": { "type": "string", "enum": ["goto", "back", "forward", "reload"], "description": "Navigation action (default 'goto')" },
                    "include_snapshot": { "type": "boolean", "description": "Attach compact post-navigation DOM snapshot (default true)" },
                    "session_id": { "type": "string" },
                    "cdp_url": { "type": "string" }
                }
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_snapshot",
            ToolsetId::Browser,
            "Capture a full live DOM interactive control & accessibility snapshot (with Shadow DOM/iframe piercing, enterprise dropdown/overlay items prioritized at the top, stable `ref_id`s like `el_1`/`el_2`, `[readonly]` flags, `<select>` options, active dialogs, inline validation errors, and recently captured transient toast/alert messages). Password/OTP values are forced to [REDACTED]. Note: click/navigate/select/batch already return a compact snapshot inline, so only call this when you need all controls or a fresh inspection.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "cdp_url": { "type": "string" },
                    "selector": { "type": "string" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "browser_click",
            ToolsetId::Browser,
            "Click a DOM element in the active browser session, adaptively settle in-flight requests/DOM updates, and immediately return any transient toast/alert messages, inline validation errors, and a refreshed compact snapshot inline. ALWAYS prefer `ref_id` (e.g. `el_1`) or semantic locators (`text_anchor`/`text`, `role`, `aria_label`, `test_id`, `name_attr`, `selector`). Only pass CSS viewport (`x`, `y`) as a last resort.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "ref_id": { "type": "string", "description": "Preferred element reference from latest snapshot (e.g. 'el_1', 'el_2')" },
                    "selector": { "type": "string" },
                    "test_id": { "type": "string" },
                    "aria_label": { "type": "string" },
                    "role": { "type": "string" },
                    "text_anchor": { "type": "string" },
                    "text": { "type": "string", "description": "Alias for text_anchor" },
                    "name_attr": { "type": "string" },
                    "x": { "type": "number", "description": "Last-resort CSS viewport X coordinate (not Retina image pixels)" },
                    "y": { "type": "number", "description": "Last-resort CSS viewport Y coordinate (not Retina image pixels)" },
                    "include_snapshot": { "type": "boolean", "description": "Attach compact refreshed snapshot after click (default true)" },
                    "cdp_url": { "type": "string" }
                }
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_hover",
            ToolsetId::Browser,
            "Move the pointer over a DOM element (by `ref_id`, semantic locator, CSS selector, or CSS viewport `x`/`y`) to reveal hover menus, tooltips, or submenus without clicking. Automatically returns a compact snapshot if hovering opens an overlay or triggers alerts.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "ref_id": { "type": "string", "description": "Preferred element reference from latest snapshot (e.g. 'el_1')" },
                    "selector": { "type": "string" },
                    "test_id": { "type": "string" },
                    "aria_label": { "type": "string" },
                    "role": { "type": "string" },
                    "text_anchor": { "type": "string" },
                    "text": { "type": "string", "description": "Alias for text_anchor" },
                    "name_attr": { "type": "string" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "include_snapshot": { "type": "boolean" },
                    "cdp_url": { "type": "string" }
                }
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "browser_type",
            ToolsetId::Browser,
            "Clear existing editable text and type non-secret text into a focused or selected element (prefer `ref_id` or semantic locator). Refuses password/OTP fields (use vault_request_card / vault_fill). Warns immediately if the input is `[readonly]` or did not accept the text, and surfaces any transient alerts or newly opened autocomplete overlays inline.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "text": { "type": "string" },
                    "ref_id": { "type": "string", "description": "Preferred element reference from latest snapshot (e.g. 'el_1')" },
                    "selector": { "type": "string" },
                    "test_id": { "type": "string" },
                    "aria_label": { "type": "string" },
                    "role": { "type": "string" },
                    "text_anchor": { "type": "string" },
                    "name_attr": { "type": "string" },
                    "parameter_name_hint": { "type": "string" },
                    "submit": { "type": "boolean" },
                    "include_snapshot": { "type": "boolean" },
                    "cdp_url": { "type": "string" }
                },
                "required": ["text"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_select_option",
            ToolsetId::Browser,
            "Select an option from a native `<select>` OR a custom enterprise UI dropdown (Element UI, Ant Design, Naive UI, Arco, Radix, MUI, etc.) in ONE call. Opens the dropdown if needed, picks the matching option by `option`/`label`/`value`/`index`, settles, and returns transient alerts plus a refreshed compact snapshot inline. ALWAYS prefer this over typing into `[readonly]` dropdown inputs.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "ref_id": { "type": "string", "description": "Preferred element reference of the select/combobox trigger (e.g. 'el_5')" },
                    "selector": { "type": "string" },
                    "test_id": { "type": "string" },
                    "aria_label": { "type": "string" },
                    "role": { "type": "string" },
                    "text_anchor": { "type": "string" },
                    "name_attr": { "type": "string" },
                    "option": { "type": "string", "description": "Visible option text or value to select (matched cleanly against dropdown items)" },
                    "label": { "type": "string", "description": "Explicit visible option label to match" },
                    "value": { "type": "string", "description": "Explicit option value attribute to match" },
                    "index": { "type": "integer", "minimum": 0, "description": "0-based option index fallback" },
                    "include_snapshot": { "type": "boolean", "description": "Attach compact refreshed snapshot (default true)" },
                    "cdp_url": { "type": "string" }
                }
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_batch",
            ToolsetId::Browser,
            "Execute up to 15 ordered browser UI actions (`click`, `type`, `select`, `press_key`, `hover`, `scroll`, `wait`) in ONE fast round-trip (ideal for filling multi-field forms and clicking Save). Automatically micro-settles between steps, stops early on step failure, transient error/warning toast (`stop_on_toast_error`, default true), or URL navigation (`stop_on_navigation`, default true), and returns per-step results, all captured transient toast/alert messages, and a refreshed compact snapshot.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "actions": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 15,
                        "items": {
                            "type": "object",
                            "properties": {
                                "action": { "type": "string", "enum": ["click", "type", "select", "press_key", "hover", "scroll", "wait"] },
                                "ref_id": { "type": "string" },
                                "selector": { "type": "string" },
                                "test_id": { "type": "string" },
                                "aria_label": { "type": "string" },
                                "role": { "type": "string" },
                                "text_anchor": { "type": "string" },
                                "name_attr": { "type": "string" },
                                "text": { "type": "string" },
                                "option": { "type": "string" },
                                "label": { "type": "string" },
                                "value": { "type": "string" },
                                "index": { "type": "integer" },
                                "key": { "type": "string" },
                                "submit": { "type": "boolean" },
                                "delta_x": { "type": "number" },
                                "delta_y": { "type": "number" },
                                "x": { "type": "number" },
                                "y": { "type": "number" },
                                "ms": { "type": "integer", "minimum": 10, "maximum": 3000 }
                            },
                            "required": ["action"]
                        }
                    },
                    "stop_on_toast_error": { "type": "boolean", "description": "Abort remaining steps immediately if a transient error/warning toast appears (default true)" },
                    "stop_on_navigation": { "type": "boolean", "description": "Abort remaining steps if page URL changes mid-batch (default true)" },
                    "include_snapshot": { "type": "boolean", "description": "Attach compact refreshed snapshot at end (default true)" },
                    "cdp_url": { "type": "string" }
                },
                "required": ["actions"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_evaluate",
            ToolsetId::Browser,
            "Evaluate a short, safe JavaScript expression in the active browser tab (pass optional `ref_id` to receive that DOM element as `el`) for reading structured table data, checking form/framework state, or inspecting tricky UI controls. Blocks cookies, web storage, cloud metadata endpoints, and password fields; automatically redacts secrets from output.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "expression": { "type": "string", "description": "JavaScript expression or function body to evaluate (receives optional `el` when ref_id is provided)" },
                    "ref_id": { "type": "string", "description": "Optional element reference from latest snapshot passed into script as `el`" },
                    "cdp_url": { "type": "string" }
                },
                "required": ["expression"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_screenshot",
            ToolsetId::Browser,
            "Capture a visual PNG screenshot of the active browser session (also returns `viewport_width`, `viewport_height`, `device_pixel_ratio`, and `image_width`/`image_height`). Prefer `browser_snapshot` + `ref_id` for clicking/typing; reserve screenshots for visual inspection or canvas/custom controls (do not open saved PNG files via shell/Preview).",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "full_page": { "type": "boolean" },
                    "output_path": { "type": "string" },
                    "cdp_url": { "type": "string" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "browser_press_key",
            ToolsetId::Browser,
            "Press a keyboard key (e.g. Enter, Tab, Escape, ArrowDown) in the active browser session, returning transient alerts and a refreshed compact snapshot inline.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "key": { "type": "string" },
                    "include_snapshot": { "type": "boolean" },
                    "cdp_url": { "type": "string" }
                },
                "required": ["key"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_scroll",
            ToolsetId::Browser,
            "Scroll the active browser viewport by delta_x and delta_y pixels, returning a refreshed compact snapshot inline.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "delta_x": { "type": "number" },
                    "delta_y": { "type": "number" },
                    "include_snapshot": { "type": "boolean" },
                    "cdp_url": { "type": "string" }
                }
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "browser_wait_for",
            ToolsetId::Browser,
            "Wait briefly (up to 30s, default 5s) for a UI condition in the active browser tab: an element matching `ref_id`/locator/`selector` to appear, `selector_gone` to disappear, `text_contains` (matches live DOM text OR captured transient toast/alert notifications), `text_absent`, `url_contains`, or `url_changed_from`. With `abort_on_toast_error` (default true), returns IMMEDIATELY if an error/warning toast fires instead of waiting until timeout. Use this (not sleep_and_watch) for short UI waits under 20s.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "ref_id": { "type": "string" },
                    "selector": { "type": "string" },
                    "selector_gone": { "type": "string", "description": "Wait until this CSS selector disappears (e.g. loading spinner)" },
                    "text_contains": { "type": "string", "description": "Wait until page text or a transient toast contains this text" },
                    "text_absent": { "type": "string", "description": "Wait until this text disappears from page" },
                    "url_contains": { "type": "string" },
                    "url_changed_from": { "type": "string" },
                    "test_id": { "type": "string" },
                    "aria_label": { "type": "string" },
                    "role": { "type": "string" },
                    "text_anchor": { "type": "string" },
                    "text": { "type": "string" },
                    "name_attr": { "type": "string" },
                    "timeout_ms": { "type": "integer", "minimum": 50, "maximum": 30000 },
                    "abort_on_toast_error": { "type": "boolean", "description": "Stop waiting immediately if an error/warning toast appears (default true)" },
                    "include_snapshot": { "type": "boolean", "description": "Attach compact refreshed snapshot on return (default true)" },
                    "cdp_url": { "type": "string" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "browser_extract_text",
            ToolsetId::Browser,
            "Extract visible text from a non-sensitive element matching a `ref_id`, semantic locator, or CSS selector in the active browser session.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "ref_id": { "type": "string" },
                    "selector": { "type": "string" },
                    "test_id": { "type": "string" },
                    "aria_label": { "type": "string" },
                    "role": { "type": "string" },
                    "text_anchor": { "type": "string" },
                    "text": { "type": "string" },
                    "name_attr": { "type": "string" },
                    "output_key": { "type": "string" },
                    "cdp_url": { "type": "string" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "browser_request_takeover",
            ToolsetId::Browser,
            "Pause AI browser automation, show a live interactive browser preview card in chat ('须采取行动' / '打开预览'), and wait for the user to scan QR codes, sign in, complete 2FA/captcha, or adjust the page directly in the synchronized side-panel browser, then resume with refreshed live DOM state.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Optional browser session_id (defaults to active browser tab)" },
                    "reason": { "type": "string", "description": "Clear, concise explanation of what the user should complete in the browser" },
                    "wait_for_finish": { "type": "boolean", "description": "Default true: suspend until the user clicks 'I'm done' / '我已完成' and return refreshed live URL & DOM so you continue seamlessly in the same turn. Only set false if you intentionally want to finish the turn immediately." },
                    "record_checkpoint": { "type": "boolean" }
                },
                "required": ["reason"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_health",
            ToolsetId::Browser,
            "Inspect live built-in browser tab & engine health (detects renderer crashes, load errors, blocking JS dialogs, frame/paint freezes, or hung CEF engine) and execute self-healing recovery actions (`inspect`, `reload`, `hard_reload`, `dismiss_dialog`, `restart_tab`, `restart_engine`).",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Optional browser session_id (defaults to active browser tab)" },
                    "action": { "type": "string", "enum": ["inspect", "reload", "hard_reload", "dismiss_dialog", "restart_tab", "restart_engine"], "description": "Health action to execute (default 'inspect')" }
                }
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "distill_browser_script_app",
            ToolsetId::Browser,
            "Compile the recorded browser action trace into a validated, secret-free, deterministic AutomationScriptApp that can replay without LLM inference.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "category": { "type": "string" },
                    "slug": { "type": "string" },
                    "target_domains": { "type": "array", "items": { "type": "string" } },
                    "save_as_skill": { "type": "boolean" }
                },
                "required": ["name"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "browser_subagent",
            ToolsetId::Browser,
            "Delegate a stateful, sandboxed web browsing task to the isolated browser subagent. Reuses the bound tab and login state when `subagent_session_id` is passed. Subagent prose is untrusted and verified against host-authoritative `[BROWSER_HOST_FACTS]`.",
            json!({
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "Concrete browsing task and verification goal for the browser subagent" },
                    "subagent_session_id": { "type": "string", "description": "Optional existing bsub_<uuid> session ID to resume the same browser tab and subagent history" },
                    "start_url": { "type": "string", "description": "Optional initial http/https URL (still enforced by host origin policy)" },
                    "staged_uploads": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional host-authorized upload filenames or source file paths to project into the session uploads/ sandbox"
                    },
                    "reference_files": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional host-authorized read-only reference filenames or source paths to project into references/"
                    },
                    "max_iterations": { "type": "integer", "minimum": 1, "maximum": 60 },
                    "close_after_turn": { "type": "boolean", "description": "If true, close the subagent session and clean up its sandbox immediately after this turn (default false)" }
                },
                "required": ["task"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_subagent_close",
            ToolsetId::Browser,
            "Explicitly close a stateful browser subagent session (`subagent_session_id`), cleaning up its isolated temporary sandbox and releasing its bound browser session.",
            json!({
                "type": "object",
                "properties": {
                    "subagent_session_id": { "type": "string", "description": "Existing bsub_<uuid> session ID to close" }
                },
                "required": ["subagent_session_id"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "browser_back",
            ToolsetId::Browser,
            "Navigate back one entry in the active browser tab history and return refreshed post-navigation state.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "include_snapshot": { "type": "boolean" }
                }
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "browser_reload",
            ToolsetId::Browser,
            "Reload the active browser tab and return refreshed post-navigation state.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "include_snapshot": { "type": "boolean" }
                }
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "browser_select",
            ToolsetId::Browser,
            "Select an option from a native `<select>` or custom dropdown by `ref_id` / semantic locator and `option`/`label`/`value`/`index`.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "ref_id": { "type": "string" },
                    "selector": { "type": "string" },
                    "test_id": { "type": "string" },
                    "aria_label": { "type": "string" },
                    "role": { "type": "string" },
                    "text_anchor": { "type": "string" },
                    "name_attr": { "type": "string" },
                    "option": { "type": "string" },
                    "label": { "type": "string" },
                    "value": { "type": "string" },
                    "index": { "type": "integer", "minimum": 0 },
                    "include_snapshot": { "type": "boolean" }
                }
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_wait",
            ToolsetId::Browser,
            "Wait briefly (up to 30s) for a DOM locator or UI condition (`selector_gone`, `text_contains`, `text_absent`, `url_contains`, `url_changed_from`).",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "ref_id": { "type": "string" },
                    "selector": { "type": "string" },
                    "selector_gone": { "type": "string" },
                    "text_contains": { "type": "string" },
                    "text_absent": { "type": "string" },
                    "url_contains": { "type": "string" },
                    "url_changed_from": { "type": "string" },
                    "timeout_ms": { "type": "integer", "minimum": 50, "maximum": 30000 },
                    "abort_on_toast_error": { "type": "boolean" },
                    "include_snapshot": { "type": "boolean" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "browser_upload_file",
            ToolsetId::Browser,
            "Upload one or more host-staged files from the session `uploads/` sandbox to a `<input type=\"file\">` element. ONLY accepts single-segment filenames (no path separators or `..`).",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "ref_id": { "type": "string" },
                    "selector": { "type": "string" },
                    "test_id": { "type": "string" },
                    "aria_label": { "type": "string" },
                    "name_attr": { "type": "string" },
                    "filename": { "type": "string", "description": "Single-segment filename inside session uploads/" },
                    "files": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "List of single-segment filenames inside session uploads/"
                    }
                }
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "read_reference_file",
            ToolsetId::Browser,
            "Read a read-only reference file from the browser subagent session `references/` sandbox by single-segment filename. Strictly prohibited from reading `uploads/` or any external host path.",
            json!({
                "type": "object",
                "properties": {
                    "filename": { "type": "string", "description": "Single-segment filename inside references/" },
                    "path": { "type": "string", "description": "Alias for filename (must remain strictly inside references/)" },
                    "max_bytes": { "type": "integer", "minimum": 1, "maximum": 262144 }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "vault_list",
            ToolsetId::Browser,
            "List non-secret credential metadata (credential_id, origin, account_hint, has_totp, reuse_policy) stored in the Vault for the active page's true origin. Never returns plaintext secrets.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "vault_request_card",
            ToolsetId::Browser,
            "Emit a local-only GPUI secure login card so the user can enter username, password, and optional TOTP secret directly into the encrypted Vault without revealing secrets to the AI.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "task_id": { "type": "string" },
                    "site_title": { "type": "string" },
                    "username_selector": { "type": "string" },
                    "password_selector": { "type": "string" },
                    "totp_selector": { "type": "string" },
                    "submit_selector": { "type": "string" },
                    "selectors": {
                        "type": "object",
                        "properties": {
                            "username_selector": { "type": "string" },
                            "password_selector": { "type": "string" },
                            "totp_selector": { "type": "string" },
                            "submit_selector": { "type": "string" }
                        }
                    }
                },
                "required": ["username_selector", "password_selector"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "vault_fill",
            ToolsetId::Browser,
            "Atomically decrypt and inject Vault credentials (plus optional auto-computed TOTP) directly via CDP Input.insertText after strict origin verification and reuse confirmation. Never exposes secrets to the AI.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "task_id": { "type": "string" },
                    "credential_id": { "type": "string" },
                    "username_selector": { "type": "string" },
                    "password_selector": { "type": "string" },
                    "totp_selector": { "type": "string" },
                    "submit_selector": { "type": "string" },
                    "selectors": {
                        "type": "object",
                        "properties": {
                            "username_selector": { "type": "string" },
                            "password_selector": { "type": "string" },
                            "totp_selector": { "type": "string" },
                            "submit_selector": { "type": "string" }
                        }
                    }
                },
                "required": ["credential_id", "username_selector", "password_selector"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "human_assist_qr",
            ToolsetId::Browser,
            "Crop a login QR code element, display it directly on an inline GPUI card AND in the synchronized built-in browser preview, silently refresh every 3s, and resolve automatically when the page redirects or auth cookies appear.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "task_id": { "type": "string" },
                    "qr_selector": { "type": "string" },
                    "success_url_contains": { "type": "string" },
                    "auth_cookie_names": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["qr_selector"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "human_assist_click",
            ToolsetId::Browser,
            "Crop a captcha or verification element, display it on a local GPUI click card, wait for user clicks, and dispatch scaled page coordinates.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "task_id": { "type": "string" },
                    "target_selector": { "type": "string" },
                    "instruction": { "type": "string" },
                    "max_clicks": { "type": "integer", "minimum": 1, "maximum": 16 }
                },
                "required": ["target_selector", "instruction"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        // 6. Audio, Voice, Vision, ImageGen, VideoGen (6)
        HermesToolSpec::new(
            "text_to_speech",
            ToolsetId::AudioTts,
            "Synthesize spoken audio via a configured remote TTS provider (OpenAI / ElevenLabs / custom TTS endpoint). Fails honestly if no real provider is configured.",
            json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "provider": { "type": "string", "enum": ["auto", "openai", "elevenlabs", "edge"] },
                    "voice": { "type": "string" },
                    "sample_rate": { "type": "integer" },
                    "output_path": { "type": "string" }
                },
                "required": ["text"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "speech_to_text",
            ToolsetId::AudioStt,
            "Transcribe audio files via a configured remote Whisper/OpenAI STT provider. Fails honestly if no real provider is configured.",
            json!({
                "type": "object",
                "properties": {
                    "audio_path": { "type": "string" },
                    "audio_base64": { "type": "string" },
                    "provider": { "type": "string", "enum": ["auto", "openai", "whisper"] },
                    "language": { "type": "string" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "voice_session",
            ToolsetId::Voice,
            "Inspect or transition full-duplex Voice / Talk Mode session state and VAD audio buffer.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "start", "barge_in", "resume", "close"] }
                },
                "required": ["action"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "vision_analyze",
            ToolsetId::Vision,
            "Analyze local or remote images by dispatching the image payload to a configured multimodal vision model. Fails honestly if no real vision model is configured.",
            json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string" },
                    "image_path": { "type": "string" },
                    "image_base64": { "type": "string" },
                    "image_url": { "type": "string" },
                    "detail": { "type": "string", "enum": ["low", "high", "auto"] },
                    "model": { "type": "string" }
                },
                "required": ["prompt"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "image_generate",
            ToolsetId::ImageGen,
            "Generate an image asset via a configured remote image generation provider API. Fails honestly if no real provider is configured.",
            json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string" },
                    "size": { "type": "string" },
                    "provider": { "type": "string", "enum": ["auto", "openai"] },
                    "format": { "type": "string", "enum": ["png", "webp", "jpeg"] },
                    "output_path": { "type": "string" }
                },
                "required": ["prompt"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "video_generate",
            ToolsetId::VideoGen,
            "Generate a video asset via a configured remote video generation provider API. Fails honestly if no real provider is configured.",
            json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string" },
                    "duration_secs": { "type": "integer" },
                    "resolution": { "type": "string" },
                    "provider": { "type": "string" },
                    "output_path": { "type": "string" }
                },
                "required": ["prompt"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        // 7. Subagents & Cron (2)
        HermesToolSpec::new(
            "delegate_task",
            ToolsetId::Subagents,
            "Spawn depth-bounded concurrent subagents with isolated toolsets, lineage tracking, and synthesized results.",
            json!({
                "type": "object",
                "properties": {
                    "task": { "type": "string" },
                    "role": { "type": "string" },
                    "toolsets": { "type": "array", "items": { "type": "string" } },
                    "model": { "type": "string" },
                    "tasks": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "role": { "type": "string" },
                                "prompt": { "type": "string" },
                                "toolsets": { "type": "array", "items": { "type": "string" } }
                            },
                            "required": ["prompt"]
                        }
                    },
                    "max_concurrent": { "type": "integer", "minimum": 1, "maximum": 16 },
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": 8 }
                }
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            SAND_SEND_TO_AGENT_TOOL_NAME,
            ToolsetId::Subagents,
            "Asynchronously send a message or handoff request to another teammate Fabushi bot or group chat by agent_id or @username.",
            json!({
                "type": "object",
                "properties": {
                    "targetId": { "type": "string", "description": "Target agent_id, @username, or group id" },
                    "message": { "type": "string", "description": "Actionable instructions or summary for the target agent" },
                    "priority": { "type": "boolean", "description": "Interrupt non-user background work on the target agent" }
                },
                "required": ["targetId", "message"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            SAND_CREATE_AGENT_TOOL_NAME,
            ToolsetId::Subagents,
            "Create a new dedicated Fabushi teammate bot with isolated profile, memory, and skills.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "avatarShape": { "type": "string" },
                    "avatarColor": { "type": "string" }
                },
                "required": ["name", "description"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            SAND_UPDATE_AGENT_TOOL_NAME,
            ToolsetId::Subagents,
            "Update a Fabushi bot's profile identity (name, description, avatarShape, avatarColor).",
            json!({
                "type": "object",
                "properties": {
                    "targetId": { "type": "string", "description": "Optional target agent_id (defaults to self)" },
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "avatarShape": { "type": "string" },
                    "avatarColor": { "type": "string" }
                }
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "group_workspace_list",
            ToolsetId::Subagents,
            "List all shared keys and artifacts stored in the current group room's SharedGroupWorkspace.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "integer", "description": "Optional group chat_id (defaults to active chat context)" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "group_workspace_read",
            ToolsetId::Subagents,
            "Read a structured artifact, plan, or note by key from the group room's SharedGroupWorkspace.",
            json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": "Workspace key to read" },
                    "chat_id": { "type": "integer", "description": "Optional group chat_id (defaults to active chat context)" }
                },
                "required": ["key"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "group_workspace_write",
            ToolsetId::Subagents,
            "Write or update a structured artifact, plan, or note in the group room's SharedGroupWorkspace with optional optimistic revision checking.",
            json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": "Workspace key to create or update" },
                    "value": { "description": "Structured JSON value (object, array, string, number, boolean) to store" },
                    "expected_revision": { "type": "integer", "minimum": 0, "description": "Optional optimistic lock revision" },
                    "chat_id": { "type": "integer", "description": "Optional group chat_id (defaults to active chat context)" }
                },
                "required": ["key", "value"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "cronjob_manage",
            ToolsetId::Cronjob,
            "Create, list, pause, resume, delete, preview, inspect history, or run cronjobs now.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create", "list", "get", "pause", "resume", "delete", "run_now", "history", "preview"] },
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "schedule": { "type": "string" },
                    "timezone": { "type": "string" },
                    "prompt": { "type": "string" },
                    "target_chat_id": { "type": "integer" },
                    "model": { "type": "string" }
                },
                "required": ["action"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        // 8. All 14 Kanban Tools (14)
        HermesToolSpec::new(
            "kanban_list_boards",
            ToolsetId::Kanban,
            "List all Kanban boards.",
            json!({ "type": "object", "properties": {} }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "kanban_create_board",
            ToolsetId::Kanban,
            "Create a new Kanban board with customizable columns.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "columns": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["name"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_get_board",
            ToolsetId::Kanban,
            "Get a Kanban board with its columns and cards.",
            json!({
                "type": "object",
                "properties": { "board_id": { "type": "string" } },
                "required": ["board_id"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "kanban_create_card",
            ToolsetId::Kanban,
            "Create a new card on a Kanban board.",
            json!({
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "column": { "type": "string" },
                    "priority": { "type": "string" },
                    "labels": { "type": "array", "items": { "type": "string" } },
                    "assignee": { "type": "string" }
                },
                "required": ["board_id", "title"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_get_card",
            ToolsetId::Kanban,
            "Get full details of a Kanban card including comments and checklists.",
            json!({
                "type": "object",
                "properties": { "card_id": { "type": "string" } },
                "required": ["card_id"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "kanban_update_card",
            ToolsetId::Kanban,
            "Update title, description, priority, or labels on a Kanban card.",
            json!({
                "type": "object",
                "properties": {
                    "card_id": { "type": "string" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "priority": { "type": "string" },
                    "labels": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["card_id"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_move_card",
            ToolsetId::Kanban,
            "Move a Kanban card to another column or position.",
            json!({
                "type": "object",
                "properties": {
                    "card_id": { "type": "string" },
                    "column": { "type": "string" },
                    "position": { "type": "integer" }
                },
                "required": ["card_id", "column"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_delete_card",
            ToolsetId::Kanban,
            "Delete a Kanban card by ID.",
            json!({
                "type": "object",
                "properties": { "card_id": { "type": "string" } },
                "required": ["card_id"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "kanban_assign_card",
            ToolsetId::Kanban,
            "Assign a Kanban card to a user or agent.",
            json!({
                "type": "object",
                "properties": {
                    "card_id": { "type": "string" },
                    "assignee": { "type": "string" }
                },
                "required": ["card_id", "assignee"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_add_comment",
            ToolsetId::Kanban,
            "Add a comment to a Kanban card.",
            json!({
                "type": "object",
                "properties": {
                    "card_id": { "type": "string" },
                    "body": { "type": "string" },
                    "author": { "type": "string" }
                },
                "required": ["card_id", "body"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_list_comments",
            ToolsetId::Kanban,
            "List comments on a Kanban card.",
            json!({
                "type": "object",
                "properties": { "card_id": { "type": "string" } },
                "required": ["card_id"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "kanban_add_checklist",
            ToolsetId::Kanban,
            "Add a checklist (with optional initial items) to a Kanban card.",
            json!({
                "type": "object",
                "properties": {
                    "card_id": { "type": "string" },
                    "title": { "type": "string" },
                    "items": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["card_id", "title"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_toggle_checklist",
            ToolsetId::Kanban,
            "Toggle or set completion status of a checklist item on a Kanban card.",
            json!({
                "type": "object",
                "properties": {
                    "card_id": { "type": "string" },
                    "checklist_id": { "type": "string" },
                    "item_index": { "type": "integer", "minimum": 0 },
                    "checked": { "type": "boolean" }
                },
                "required": ["card_id"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_search_cards",
            ToolsetId::Kanban,
            "Search Kanban cards by keyword, board, column, assignee, or priority.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "board_id": { "type": "string" },
                    "column": { "type": "string" },
                    "assignee": { "type": "string" },
                    "priority": { "type": "string" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        // 9. Clarify, DesktopUI, CUA, Connections, Reasoning, MCP, Search, Memory, Skills, Honcho (13)
        HermesToolSpec::new(
            "clarify",
            ToolsetId::Clarify,
            "Ask the user a structured multi-choice or free-text clarification question with inline Telegram buttons.",
            json!({
                "type": "object",
                "properties": {
                    "question": { "type": "string" },
                    "options": { "type": "array", "items": { "type": "string" } },
                    "allow_free_text": { "type": "boolean" },
                    "multi_select": { "type": "boolean" }
                },
                "required": ["question"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "desktop_ui_inspect",
            ToolsetId::DesktopUi,
            "Inspect gpui-telegram desktop workbench panels, active destination, and recent UI events.",
            json!({ "type": "object", "properties": {} }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "desktop_ui_act",
            ToolsetId::DesktopUi,
            "Emit a structured desktop/workbench UI action (e.g. open_panel, launch_talk_mode, open_kanban).",
            json!({
                "type": "object",
                "properties": {
                    "action_type": { "type": "string" },
                    "payload": { "type": "object" }
                },
                "required": ["action_type"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "computer_use",
            ToolsetId::ComputerUse,
            "Acquire/release ComputerControlLease and execute generation-fenced Remote Computer CUA actions. In authorized/Yolo sessions or bound online computers, omitting lease_id auto-acquires a lease transparently.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["acquire_lease", "release_lease", "emergency_takeover", "lease_status", "click", "move_cursor", "key_press", "type_string", "screenshot", "wait"] },
                    "device_id": { "type": "string" },
                    "computer_id": { "type": "string", "description": "Optional alias for device_id / node_id." },
                    "lease_id": { "type": "string" },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "button": { "type": "string" },
                    "key": { "type": "string" },
                    "text": { "type": "string" },
                    "wait_ms": { "type": "integer" }
                },
                "required": ["action"]
            }),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "computer_list",
            ToolsetId::ComputerUse,
            "List all logged-in local computers and configured cloud servers accessible to the user.",
            json!({
                "type": "object",
                "properties": {}
            }),
            ToolRiskLevel::ReadOnly,
            false,
        ),
        HermesToolSpec::new(
            "computer_status",
            ToolsetId::ComputerUse,
            "Inspect accessible computers, online status, active bindings, approval mode, and current ComputerControlLease status.",
            json!({
                "type": "object",
                "properties": {
                    "node_id": { "type": "string" },
                    "computer_id": { "type": "string" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            false,
        ),
        HermesToolSpec::new(
            "computer_lease_acquire",
            ToolsetId::ComputerUse,
            "Explicitly acquire a ComputerControlLease for a device/node (auto-resolves bound or single online computer when omitted).",
            json!({
                "type": "object",
                "properties": {
                    "device_id": { "type": "string" },
                    "node_id": { "type": "string" },
                    "computer_id": { "type": "string" }
                }
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "computer_bind",
            ToolsetId::ComputerUse,
            "Bind or unbind the active bot to a local computer or cloud server by node_id.",
            json!({
                "type": "object",
                "properties": {
                    "node_id": { "type": "string", "nullable": true, "description": "Computer node_id to bind (or null/omitted to unbind)." },
                    "computer_id": { "type": "string", "nullable": true, "description": "Optional alias for node_id." }
                }
            }),
            ToolRiskLevel::Low,
            true,
        ),
        HermesToolSpec::new(
            "computer_configure_cloud",
            ToolsetId::ComputerUse,
            "Configure, connect, and sync a cloud server or sandbox (SSH password, SSH private key, or HTTP agent endpoint + token).",
            json!({
                "type": "object",
                "properties": {
                    "display_name": { "type": "string" },
                    "host": { "type": "string" },
                    "port": { "type": "integer" },
                    "username": { "type": "string" },
                    "auth_method": { "type": "string", "enum": ["ssh_password", "ssh_private_key", "agent_http_token"] },
                    "secret": { "type": "string" },
                    "agent_endpoint_url": { "type": "string" },
                    "workdir": { "type": "string" },
                    "bind_to_bot": { "type": "boolean" }
                },
                "required": ["host", "secret"]
            }),
            ToolRiskLevel::Medium,
            true,
        ),
        HermesToolSpec::new(
            "computer_exec",
            ToolsetId::ComputerUse,
            "Execute a shell command on a bound local computer or configured cloud server. Auto-resolves bound/single online computer and auto-acquires a lease when authorized.",
            json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "node_id": { "type": "string" },
                    "computer_id": { "type": "string", "description": "Optional node_id or display name alias (e.g. GCP-Free-e2-micro)." },
                    "lease_id": { "type": "string", "description": "Optional lease_id (auto-acquired if omitted in authorized/Yolo sessions)." },
                    "cwd": { "type": "string" }
                },
                "required": ["command"]
            }),
            ToolRiskLevel::Medium,
            true,
        ),
        HermesToolSpec::new(
            "computer_file",
            ToolsetId::ComputerUse,
            "Read, write, or list files/directories on a bound local computer or configured cloud server. Auto-resolves bound/single online computer and auto-acquires a lease when authorized.",
            json!({
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["read", "write", "list"] },
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "node_id": { "type": "string" },
                    "computer_id": { "type": "string" },
                    "lease_id": { "type": "string" }
                },
                "required": ["op", "path"]
            }),
            ToolRiskLevel::Medium,
            true,
        ),
        HermesToolSpec::new(
            "computer_screen",
            ToolsetId::ComputerUse,
            "Capture screen or send GUI input (click/move/type/key) on a bound local computer or configured cloud desktop. Auto-resolves bound/single online computer and auto-acquires a lease when authorized.",
            json!({
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["capture", "click", "move", "type", "key"] },
                    "node_id": { "type": "string" },
                    "computer_id": { "type": "string" },
                    "lease_id": { "type": "string" },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "text": { "type": "string" },
                    "key": { "type": "string" }
                },
                "required": ["op"]
            }),
            ToolRiskLevel::Medium,
            true,
        ),
        HermesToolSpec::new(
            "manage_connections",
            ToolsetId::Connections,
            "Inspect, diagnose, test, or request user reconnection for Marketplace connectors and external integrations with credential redaction.",
            json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "diagnose", "request_reconnect", "connect", "disconnect", "test", "get"]
                    },
                    "name": { "type": "string", "description": "Connector/integration name, provider (e.g. 'github'), or app_id (e.g. 'connector:github')" },
                    "provider": { "type": "string" },
                    "endpoint": { "type": "string" },
                    "api_key": { "type": "string" },
                    "reason": { "type": "string", "description": "Human-readable problem description shown on the inline reconnect card" },
                    "issue_kind": {
                        "type": "string",
                        "enum": ["auth_expired", "not_connected", "missing_scope", "connection_error"],
                        "description": "Structured connector problem classification for request_reconnect cards"
                    }
                },
                "required": ["action"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "think",
            ToolsetId::Reasoning,
            "Record structured scratchpad thoughts and hypotheses without side effects.",
            json!({
                "type": "object",
                "properties": {
                    "thought": { "type": "string" },
                    "hypothesis": { "type": "string" },
                    "steps": { "type": "array", "items": { "type": "string" } },
                    "conclusion": { "type": "string" }
                },
                "required": ["thought"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "reason",
            ToolsetId::Reasoning,
            "Perform explicit multi-step analytical reasoning and confidence scoring.",
            json!({
                "type": "object",
                "properties": {
                    "problem": { "type": "string" },
                    "steps": { "type": "array", "items": { "type": "string" } },
                    "conclusion": { "type": "string" },
                    "confidence": { "type": "number" }
                },
                "required": ["problem"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "mcp_list_tools",
            ToolsetId::Mcp,
            "List all registered Model Context Protocol (MCP) tools and their risk levels.",
            json!({ "type": "object", "properties": {} }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "mcp_call",
            ToolsetId::Mcp,
            "Invoke an external MCP tool registered in McpRegistry with 4-tier AutoReview & value-bound approval enforcement.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "arguments": { "type": "object" },
                    "approval_id": { "type": "string", "description": "Optional single-use value-bound approval token ID" },
                    "approval_target": { "type": "string", "description": "Optional logical target bound to approval_id" },
                    "working_directory": { "type": "string", "description": "Optional cwd bound to approval_id" },
                    "content_sha256": { "type": "string", "description": "Optional SHA-256 content hash bound to approval_id" }
                },
                "required": ["name"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "session_search",
            ToolsetId::SessionSearch,
            "Search past conversation sessions and messages via FTS5 or CJK substring fallback.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                },
                "required": ["query"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "memory",
            ToolsetId::Memory,
            "Read, add, replace, or remove entries in bounded MEMORY.md (2200 chars) or USER.md (1375 chars).",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["read", "add", "replace", "remove"] },
                    "target": { "type": "string", "enum": ["memory", "user"] },
                    "content": { "type": "string" },
                    "old_text": { "type": "string" }
                },
                "required": ["action"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "skill_manage",
            ToolsetId::Skills,
            "List, view, create, patch, delete, or security-scan agentskills.io SKILL.md skills.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "view", "create", "patch", "delete", "scan"] },
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "content": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["action"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "skill_list",
            ToolsetId::Skills,
            "List available bundled, user, and learned skills with optional name/tag filter.",
            json!({
                "type": "object",
                "properties": {
                    "filter": { "type": "string" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            false,
        ),
        HermesToolSpec::new(
            "skill_view",
            ToolsetId::Skills,
            "Load the full SKILL.md instructions for a named skill from the Progressive Skills Index.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" }
                },
                "required": ["name"]
            }),
            ToolRiskLevel::ReadOnly,
            false,
        ),
        HermesToolSpec::new(
            "honcho_profile",
            ToolsetId::Honcho,
            "Inspect, query, or record observations in Honcho dialectic user modeling.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["profile", "query", "record_observation"] },
                    "user_id": { "type": "string" },
                    "query": { "type": "string" },
                    "observation": { "type": "string" },
                    "category": { "type": "string" }
                },
                "required": ["action"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        // 29. PlatformIm (14 native IM tools)
        HermesToolSpec::new(
            "send_message",
            ToolsetId::PlatformIm,
            "Send a native platform IM message (plain text or rich GenerativeCard) to a chat.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "integer" },
                    "text": { "type": "string" },
                    "generative_card": { "type": "object" },
                    "reply_to_id": { "type": "integer" },
                    "topic_id": { "type": "integer" },
                    "silent": { "type": "boolean" },
                    "client_nonce": { "type": "string" }
                }
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "edit_message",
            ToolsetId::PlatformIm,
            "Edit an existing message in a platform chat.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "integer" },
                    "message_id": { "type": "integer" },
                    "text": { "type": "string" }
                },
                "required": ["message_id", "text"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "delete_message",
            ToolsetId::PlatformIm,
            "Delete one or more messages in a platform chat.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "integer" },
                    "message_id": { "type": "integer" },
                    "message_ids": { "type": "array", "items": { "type": "integer" } },
                    "revoke": { "type": "boolean" }
                }
            }),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "pin_message",
            ToolsetId::PlatformIm,
            "Pin or unpin a message in a platform chat.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "integer" },
                    "message_id": { "type": "integer" },
                    "unpin": { "type": "boolean" }
                },
                "required": ["message_id"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "add_reaction",
            ToolsetId::PlatformIm,
            "Add or toggle an emoji reaction on a message.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "integer" },
                    "message_id": { "type": "integer" },
                    "emoji": { "type": "string" },
                    "reaction": { "type": "string" },
                    "action": { "type": "string", "enum": ["add", "remove", "toggle"] }
                },
                "required": ["message_id"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "search_messages",
            ToolsetId::PlatformIm,
            "Search platform messages across accessible chats using Tantivy / Hybrid Memory.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "chat_id": { "type": "integer" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                },
                "required": ["query"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "create_channel",
            ToolsetId::PlatformIm,
            "Create a new channel or group chat with optional forum topics and initial members.",
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "chat_type": { "type": "string", "enum": ["channel", "group", "supergroup"] },
                    "about": { "type": "string" },
                    "username": { "type": "string" },
                    "is_forum": { "type": "boolean" },
                    "member_ids": { "type": "array", "items": { "type": "integer" } }
                },
                "required": ["title"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "manage_topic",
            ToolsetId::PlatformIm,
            "Create, update, list, or delete forum topics in a supergroup chat.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "integer" },
                    "action": { "type": "string", "enum": ["create", "update", "delete", "list"] },
                    "topic_id": { "type": "integer" },
                    "title": { "type": "string" },
                    "is_pinned": { "type": "boolean" },
                    "is_closed": { "type": "boolean" },
                    "is_hidden": { "type": "boolean" }
                },
                "required": ["action"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "list_members",
            ToolsetId::PlatformIm,
            "List members and roles in a platform chat or channel.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "integer" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "kick_member",
            ToolsetId::PlatformIm,
            "Remove a member from a platform group or channel.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "integer" },
                    "user_id": { "type": "integer" }
                },
                "required": ["user_id"]
            }),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "create_poll",
            ToolsetId::PlatformIm,
            "Create a native interactive poll message in a chat.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "integer" },
                    "question": { "type": "string" },
                    "options": { "type": "array", "items": { "type": "string" } },
                    "is_anonymous": { "type": "boolean" },
                    "multiple_choice": { "type": "boolean" },
                    "is_quiz": { "type": "boolean" },
                    "correct_option_id": { "type": "integer" },
                    "topic_id": { "type": "integer" }
                },
                "required": ["question", "options"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "vote_poll",
            ToolsetId::PlatformIm,
            "Cast vote(s) on an active native poll.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "integer" },
                    "poll_id": { "type": ["string", "integer"], "description": "Poll identifier (string or numeric poll ID)." },
                    "option_ids": { "type": "array", "items": { "type": "integer" } },
                    "option_index": { "type": "integer" }
                },
                "required": ["poll_id"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "launch_miniapp",
            ToolsetId::PlatformIm,
            "Launch a registered MiniApp session and retrieve its state & AgentManifest.",
            json!({
                "type": "object",
                "properties": {
                    "bot_username": { "type": "string" },
                    "short_name": { "type": "string" },
                    "chat_id": { "type": "integer" },
                    "start_param": { "type": "string" }
                },
                "required": ["bot_username", "short_name"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "invoke_miniapp_action",
            ToolsetId::PlatformIm,
            "Invoke a declared action on a MiniApp via its dual-surface contract.",
            json!({
                "type": "object",
                "properties": {
                    "bot_username": { "type": "string" },
                    "short_name": { "type": "string" },
                    "action_type": { "type": "string" },
                    "widget_id": { "type": "string" },
                    "value": {},
                    "data": { "type": "string" },
                    "chat_id": { "type": "integer" },
                    "query_id": { "type": "string" }
                },
                "required": ["bot_username", "short_name", "action_type"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "webmcp_list_miniapps",
            ToolsetId::PlatformIm,
            "List available or published Mini Apps across the platform (not limited to the current bot) with bot_username, short_name, title, and web_url.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Optional search keyword to filter Mini Apps." }
                }
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "webmcp_discover",
            ToolsetId::PlatformIm,
            "Open or attach any Mini App in the user's real-time floating window, discover all live WebMCP tools (navigator.modelContext + universal page controls), and read its current live state.",
            json!({
                "type": "object",
                "properties": {
                    "bot_username": { "type": "string", "description": "Optional bot username; defaults to the active companion bot's Mini App." },
                    "short_name": { "type": "string", "description": "Optional Mini App short_name; defaults to the bot's primary Mini App." },
                    "chat_id": { "type": "integer" },
                    "start_param": { "type": "string" }
                }
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "webmcp_call_tool",
            ToolsetId::PlatformIm,
            "Execute a WebMCP tool in real time on a Mini App (live floating WebView or server fallback), returning verified execution output and live state.",
            json!({
                "type": "object",
                "properties": {
                    "bot_username": { "type": "string", "description": "Optional bot username; defaults to the active companion bot's Mini App." },
                    "short_name": { "type": "string", "description": "Optional Mini App short_name; defaults to the bot's primary Mini App." },
                    "tool_name": { "type": "string" },
                    "arguments": { "type": "object" },
                    "status_message": { "type": "string", "description": "Short Chinese/user-language progress status displayed in the Mini App floating window." },
                    "chat_id": { "type": "integer" }
                },
                "required": ["tool_name"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_request_takeover",
            ToolsetId::PlatformIm,
            "Pause AI control of a Mini App and prompt the user via the floating window to take over manually (e.g. login, payment, manual selection), optionally waiting until the user clicks finish.",
            json!({
                "type": "object",
                "properties": {
                    "bot_username": { "type": "string", "description": "Optional bot username; defaults to the active companion bot's Mini App." },
                    "short_name": { "type": "string", "description": "Optional Mini App short_name; defaults to the bot's primary Mini App." },
                    "reason": { "type": "string" },
                    "wait_for_finish": { "type": "boolean" },
                    "chat_id": { "type": "integer" }
                },
                "required": ["reason"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "create_book",
            ToolsetId::PlatformIm,
            "Create a rich multi-chapter book draft saved to the caller's private cloud creations (Apple Books format, ready for review submission).",
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Book title (1..=120 chars)." },
                    "subtitle": { "type": "string" },
                    "summary": { "type": "string", "description": "Book synopsis (10..=2000 chars for review readiness)." },
                    "author": { "type": "string", "description": "Optional author display name; defaults to caller's user profile name." },
                    "language": { "type": "string", "description": "BCP-47 language tag (e.g. zh-CN, en-US)." },
                    "genres": { "type": "array", "items": { "type": "string" } },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "series_name": { "type": "string" },
                    "series_index": { "type": "integer", "minimum": 1, "maximum": u32::MAX },
                    "blurb": { "type": "string" },
                    "cover": { "type": "object" },
                    "chapters": {
                        "type": "array",
                        "description": "Optional chapters (BookChapter objects or simplified { title, content/paragraphs } objects). Auto-synthesized into readable multi-chapter content if omitted.",
                        "items": { "type": "object" }
                    }
                },
                "required": ["title"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "create_music",
            ToolsetId::PlatformIm,
            "Compose a playable music creation draft saved to the caller's private cloud creations (Apple Music format with melody, chords, synced lyrics, optional synthesized WAV audio & 5-bit waveform).",
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Track or album title (1..=120 chars)." },
                    "subtitle": { "type": "string" },
                    "summary": { "type": "string" },
                    "artist": { "type": "string" },
                    "album_title": { "type": "string" },
                    "primary_genre": { "type": "string" },
                    "mood_tags": { "type": "array", "items": { "type": "string" } },
                    "bpm": { "type": "integer", "minimum": 30, "maximum": 300 },
                    "musical_key": { "type": "string" },
                    "time_signature": { "type": "string" },
                    "language": { "type": "string" },
                    "genres": { "type": "array", "items": { "type": "string" } },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "cover": { "type": "object" },
                    "tracks": {
                        "type": "array",
                        "description": "Optional structured MusicTrack array; if omitted, synthesizes a complete playable track with melody, chords, synced lyrics, WAV audio in CAS, and 5-bit waveform.",
                        "items": { "type": "object" }
                    },
                    "synthesize_audio": { "type": "boolean", "description": "Synthesize real PCM/WAV + 5-bit waveform into CAS (default true)." }
                },
                "required": ["title"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "create_game",
            ToolsetId::PlatformIm,
            "Build a playable mini-game draft saved to the caller's private cloud creations (Apple Games format supporting grid_puzzle, trivia_quiz, interactive_fiction, arcade_dodge, snake_grid, card_match, mini_app_html).",
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Game title (1..=120 chars)." },
                    "subtitle": { "type": "string" },
                    "summary": { "type": "string" },
                    "developer": { "type": "string" },
                    "category": { "type": "string", "enum": ["puzzle", "arcade", "trivia", "text_adventure", "strategy", "rhythm", "card_match"] },
                    "engine_kind": { "type": "string", "enum": ["grid_puzzle", "trivia_quiz", "interactive_fiction", "arcade_dodge", "snake_grid", "card_match", "mini_app_html"] },
                    "controls_hint": { "type": "string" },
                    "rules_markdown": { "type": "string" },
                    "supports_leaderboard": { "type": "boolean" },
                    "estimated_session_mins": { "type": "integer", "minimum": 1, "maximum": u32::MAX },
                    "language": { "type": "string" },
                    "genres": { "type": "array", "items": { "type": "string" } },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "cover": { "type": "object" },
                    "spec": { "type": "object", "description": "Optional tagged GameSpec matching engine_kind; auto-synthesized as a playable spec if omitted." },
                    "achievements": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["title"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "update_my_creation",
            ToolsetId::PlatformIm,
            "Update metadata or payload of one of the caller's own cloud creations (supports optimistic locking via expected_revision).",
            json!({
                "type": "object",
                "properties": {
                    "creation_id": { "type": "string" },
                    "expected_revision": { "type": "integer", "minimum": 0, "maximum": i64::MAX },
                    "title": { "type": "string" },
                    "subtitle": { "type": "string" },
                    "summary": { "type": "string" },
                    "author_display_name": { "type": "string" },
                    "language": { "type": "string" },
                    "genres": { "type": "array", "items": { "type": "string" } },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "cover": { "type": "object" },
                    "age_rating": { "type": "string" },
                    "visibility": { "type": "string", "enum": ["private", "unlisted", "public"] },
                    "payload": { "type": "object" }
                },
                "required": ["creation_id"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "list_my_creations",
            ToolsetId::PlatformIm,
            "List ONLY the caller's own cloud creations, optionally filtered by kind, review status, or search query.",
            json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["all", "book", "music", "game", "app"] },
                    "status": { "type": "string", "enum": ["all", "draft", "pending_review", "published", "rejected", "unpublished"] },
                    "q": { "type": "string" },
                    "query": { "type": "string" }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "submit_creation_for_review",
            ToolsetId::PlatformIm,
            "Validate and submit one of the caller's own cloud creations for publishing review (transitions Draft/Rejected/Published-update to PendingReview; returns structured validation_errors if incomplete).",
            json!({
                "type": "object",
                "properties": {
                    "creation_id": { "type": "string" },
                    "visibility": { "type": "string", "enum": ["public", "unlisted"] },
                    "notes": { "type": "string" }
                },
                "required": ["creation_id"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "search_public_catalog",
            ToolsetId::PlatformIm,
            "Search the physically isolated public published catalog across Books, Music, Games, and App Store (published + public creations only).",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "q": { "type": "string" },
                    "kind": { "type": "string", "enum": ["all", "book", "music", "game", "app"] },
                    "genre": { "type": "string" },
                    "sort": { "type": "string", "enum": ["featured", "popular", "top_rated", "newest"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "offset": { "type": "integer", "minimum": 0, "maximum": i64::MAX }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "recommend_public_creations",
            ToolsetId::PlatformIm,
            "Get ranked public published content recommendations with canonical tg://apple/<section>/<creation_id> deep links (published + public creations only).",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "q": { "type": "string" },
                    "kind": { "type": "string", "enum": ["all", "book", "music", "game", "app"] },
                    "genre": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
    ];
    specs.extend(crate::community_tools::community_tool_specs());
    specs
}

pub fn find_tool_spec(name: &str) -> Option<HermesToolSpec> {
    all_builtin_tool_specs().into_iter().find(|s| s.name == name)
}

/// Central tool dispatch engine enforcing enablement, cancellation, agent-mode Plan/Explore guards,
/// schema-guided input repair, TIR checks, reverse desktop MCP routing, and bounded output spilling.
pub struct HermesToolExecutor;

fn extract_tool_resource(ctx: &HermesToolContext, args: &Value) -> String {
    let raw = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .or_else(|| args.get("target"))
        .or_else(|| args.get("destination"))
        .or_else(|| args.get("directory"))
        .or_else(|| args.get("cwd"))
        .or_else(|| args.get("command"))
        .or_else(|| args.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(raw) = raw else {
        return "*".to_string();
    };
    let clean = raw.trim_start_matches("./").replace('\\', "/");
    if !clean.starts_with('/') && !clean.contains("://") {
        let joined = ctx.workspace_root.join(&clean);
        if joined.starts_with(&ctx.plan_dir) {
            return joined.to_string_lossy().replace('\\', "/");
        }
    }
    clean
}

fn map_tool_to_opencode_action(tool_name: &str, is_read_only: bool) -> &'static str {
    match tool_name {
        "read_file" | "view_file" | "open_file" | "open_diff" => "read",
        "search_files" | "grep" => "grep",
        "glob" | "find_files" => "glob",
        "list_dir" | "list_files" => "list",
        "write_file" | "create_directory" | "mkdir" => "write",
        "patch" => "patch",
        "edit_file" | "delete_file" | "move_file" | "rename_file" | "workspace_rollback" => "edit",
        "terminal" | "execute_code" | "shell" | "bash" | "open_terminal" => "bash",
        _ if is_read_only => "read",
        _ => "write",
    }
}

fn enforce_agent_mode_guard(
    ctx: &HermesToolContext,
    tool_name: &str,
    is_read_only: bool,
    args: &Value,
) -> std::result::Result<(), String> {
    match ctx.agent_mode {
        AgentMode::Build => Ok(()),
        AgentMode::Plan => {
            if is_read_only
                || matches!(
                    tool_name,
                    "plan_create" | "todo_read" | "todo_write" | "toolset_list" | "clarify"
                )
            {
                return Ok(());
            }
            let action = map_tool_to_opencode_action(tool_name, is_read_only);
            let resource = extract_tool_resource(ctx, args);
            if matches!(action, "edit" | "write" | "patch")
                && matches!(
                    tool_name,
                    "write_file" | "patch" | "edit_file" | "delete_file" | "workspace_rollback"
                )
            {
                check_plan_mode_action(&ctx.plan_dir, action, &resource)
                    .map(|_| ())
                    .map_err(|blocked| blocked.to_string())
            } else {
                Err(BlockedError::plan_mode_write_blocked(
                    tool_name,
                    resource,
                    &ctx.plan_dir,
                )
                .to_string())
            }
        }
        AgentMode::Explore => {
            let action = map_tool_to_opencode_action(tool_name, is_read_only);
            let resource = extract_tool_resource(ctx, args);
            let rules = explore_mode_rules();
            let eval = evaluate_permission_policy(
                action,
                &resource,
                &rules,
                &[],
                EvaluateOptions::default(),
            );
            match eval.decision {
                PermissionEffect::Allow if is_read_only => Ok(()),
                PermissionEffect::Ask => Err(format!(
                    "Explore mode requires explicit approval for '{tool_name}' on '{resource}': {}",
                    eval.explanation
                )),
                _ => Err(format!(
                    "Explore mode blocked '{tool_name}' on '{resource}': Explore agent is strictly read-only"
                )),
            }
        }
    }
}

fn finalize_tool_result(
    mut res: HermesToolResult,
    feedback_note: Option<String>,
    ctx: &HermesToolContext,
    start: Instant,
) -> HermesToolResult {
    if let Some(note) = feedback_note.filter(|n| !n.trim().is_empty()) {
        if res.output.is_empty() {
            res.output = note;
        } else {
            res.output.push_str("\n\n");
            res.output.push_str(&note);
        }
    }

    if let Some(ref spiller) = ctx.tool_output_spiller {
        if res.output.len() > spiller.max_bytes || res.output.lines().count() > spiller.max_lines {
            let spill_id = format!(
                "{}_{}_{}",
                res.tool_name,
                ctx.turn_index,
                uuid::Uuid::new_v4().simple()
            );
            let spilled = spiller.process(&spill_id, &res.output);
            if spilled.truncated {
                res.output = spilled.text_for_model;
            }
        }
    }

    res.with_duration(start.elapsed().as_millis() as u64)
}

impl HermesToolExecutor {
    pub fn list_specs(ctx: &HermesToolContext) -> Vec<HermesToolSpec> {
        let (mut specs, mcp_enabled) = ctx
            .toolsets
            .read()
            .map(|r| (r.active_specs(), r.is_toolset_enabled(ToolsetId::Mcp)))
            .unwrap_or_else(|_| (all_builtin_tool_specs(), true));

        if mcp_enabled {
            let mut existing: std::collections::HashSet<String> =
                specs.iter().map(|s| s.name.clone()).collect();
            if let Ok(reg) = ctx.mcp_registry.read() {
                for tool in reg.list_tools() {
                    if !existing.insert(tool.name.clone()) {
                        continue;
                    }
                    let schema = serde_json::from_str::<Value>(&tool.input_schema_json)
                        .ok()
                        .filter(|v| v.is_object())
                        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                    let desc = if tool.description.trim().is_empty() {
                        format!("External MCP/connector tool '{}'", tool.name)
                    } else {
                        tool.description.clone()
                    };
                    let is_read_only = tool.risk_level == ToolRiskLevel::ReadOnly;
                    specs.push(HermesToolSpec::new(
                        tool.name,
                        ToolsetId::Mcp,
                        desc,
                        schema,
                        tool.risk_level,
                        is_read_only,
                    ));
                }
            }
            if let Some(ref bridge) = ctx.reverse_mcp_bridge {
                for bspec in bridge.tool_specs() {
                    if !existing.insert(bspec.name.clone()) {
                        continue;
                    }
                    let risk = if bspec.requires_browser_grant {
                        ToolRiskLevel::High
                    } else {
                        ToolRiskLevel::ReadOnly
                    };
                    let is_read_only = !bspec.requires_browser_grant && bspec.name != "open_terminal";
                    specs.push(HermesToolSpec::new(
                        bspec.name,
                        ToolsetId::Mcp,
                        bspec.description,
                        bspec.input_schema,
                        risk,
                        is_read_only,
                    ));
                }
            }
        }
        specs
    }

    pub async fn execute_call(call: &HermesToolCall, ctx: &HermesToolContext) -> HermesToolResult {
        let mut scoped_ctx = ctx.clone();
        scoped_ctx.current_tool_call_id = Some(call.id.clone());
        Self::execute(&call.name, call.arguments.clone(), &scoped_ctx)
            .await
            .with_call_id(call.id.clone())
    }

    pub async fn execute(
        spec_name: &str,
        args: Value,
        ctx: &HermesToolContext,
    ) -> HermesToolResult {
        let start = Instant::now();

        if ctx.is_cancelled() {
            return HermesToolResult::err(spec_name, "Execution cancelled")
                .with_duration(start.elapsed().as_millis() as u64);
        }

        // First-line immutable subagent policy guard (blocks mutation/escalation calls even for
        // alias or uncatalogued tool names such as `toolset_preset` or MCP tools).
        let (normalized_alias, alias_action) = ToolInputRepair::normalize_tool_name(spec_name);
        let resolved_spec = find_tool_spec(spec_name).or_else(|| {
            if normalized_alias == "shell" {
                find_tool_spec("shell").or_else(|| find_tool_spec("terminal"))
            } else if normalized_alias != spec_name {
                find_tool_spec(&normalized_alias)
            } else {
                None
            }
        });

        if let Ok(reg) = ctx.toolsets.read() {
            if let Some(policy) = reg.locked_policy() {
                let candidate_names: [&str; 2] = [
                    spec_name,
                    resolved_spec
                        .as_ref()
                        .map(|s| s.name.as_str())
                        .unwrap_or(normalized_alias.as_str()),
                ];
                if policy.forbid_toolset_mutation
                    && candidate_names
                        .iter()
                        .any(|n| LockedToolPolicy::is_mutation_tool_name(n))
                {
                    return HermesToolResult::err(
                        spec_name,
                        "Toolset mutation is locked by immutable subagent policy",
                    )
                    .with_duration(start.elapsed().as_millis() as u64);
                }
                let known_toolset = resolved_spec.as_ref().map(|s| s.toolset);
                let raw_permitted = policy.is_tool_permitted(spec_name, known_toolset);
                let resolved_permitted = resolved_spec
                    .as_ref()
                    .map(|s| policy.is_tool_permitted(s.name.as_str(), Some(s.toolset)))
                    .unwrap_or(true);
                if !raw_permitted || !resolved_permitted {
                    return HermesToolResult::err(
                        spec_name,
                        format!("Tool '{spec_name}' is blocked by immutable subagent policy"),
                    )
                    .with_duration(start.elapsed().as_millis() as u64);
                }
            }
        }

        let Some(spec) = resolved_spec else {
            // Fall back to MCP registry if registered directly by tool name AND MCP toolset is enabled.
            let mcp_enabled = ctx
                .toolsets
                .read()
                .map(|r| r.is_toolset_enabled(ToolsetId::Mcp))
                .unwrap_or(false);
            let mcp_exists = mcp_enabled
                && ctx
                    .mcp_registry
                    .read()
                    .ok()
                    .is_some_and(|reg| reg.get(spec_name).is_some());
            if mcp_exists {
                if let Err(reason) = enforce_agent_mode_guard(ctx, spec_name, false, &args) {
                    return HermesToolResult::err(spec_name, reason)
                        .with_duration(start.elapsed().as_millis() as u64);
                }
                let mut res = execute_agentic_tool(
                    "mcp_call",
                    json!({ "name": spec_name, "arguments": args }),
                    ctx,
                )
                .await;
                res.tool_name = spec_name.to_string();
                return finalize_tool_result(res, None, ctx, start);
            }
            // Fall back to ReverseMcpBridge (desktop IDE & confined browser bridge)
            if let Some(ref bridge) = ctx.reverse_mcp_bridge {
                if let Some(bspec) = bridge.tool_specs().into_iter().find(|s| s.name == spec_name) {
                    if !mcp_enabled {
                        return HermesToolResult::err(
                            spec_name,
                            format!("Tool '{spec_name}' belongs to disabled toolset 'mcp'"),
                        )
                        .with_duration(start.elapsed().as_millis() as u64);
                    }
                    let repairer = ToolInputRepair::new();
                    let (repaired_args, repair_note) =
                        match repairer.repair_tool_input(spec_name, args.clone(), &bspec.input_schema)
                        {
                            Ok(rep) => (rep.repaired_input, rep.feedback_note),
                            Err(err) => {
                                return HermesToolResult::err(spec_name, err.to_string())
                                    .with_duration(start.elapsed().as_millis() as u64);
                            }
                        };
                    let is_ro = !bspec.requires_browser_grant && bspec.name != "open_terminal";
                    if let Err(reason) =
                        enforce_agent_mode_guard(ctx, spec_name, is_ro, &repaired_args)
                    {
                        return HermesToolResult::err(spec_name, reason)
                            .with_duration(start.elapsed().as_millis() as u64);
                    }
                    let call = McpCall {
                        call_id: format!("rmcp_{}", uuid::Uuid::new_v4().simple()),
                        tool: spec_name.to_string(),
                        arguments: repaired_args,
                    };
                    let res = match bridge.invoke(call) {
                        Ok(out) => {
                            let val = serde_json::to_value(&out).unwrap_or_else(|_| json!({}));
                            let text = serde_json::to_string_pretty(&val).unwrap_or_default();
                            HermesToolResult::ok(spec_name, text, Some(val))
                        }
                        Err(err) => HermesToolResult::err(spec_name, err.to_string()),
                    };
                    return finalize_tool_result(res, repair_note, ctx, start);
                }
            }
            return HermesToolResult::err(spec_name, format!("Unknown Hermes tool '{spec_name}'"))
                .with_duration(start.elapsed().as_millis() as u64);
        };

        let effective_name = spec.name.as_str();
        let enabled = ctx
            .toolsets
            .read()
            .map(|r| r.is_tool_enabled(&spec))
            .unwrap_or(true);
        if !enabled {
            return HermesToolResult::err(
                effective_name,
                format!(
                    "Tool '{effective_name}' belongs to disabled toolset '{}'",
                    spec.toolset.as_str()
                ),
            )
            .with_duration(start.elapsed().as_millis() as u64);
        }

        // Schema-guided input repair (`opencode::tool_io::ToolInputRepair`):
        // coerces stringified JSON objects/arrays, numeric strings, and boolean strings,
        // strips unknown keys on closed schemas, and records `<tool-repair>` feedback.
        let repairer = ToolInputRepair::new();
        let (args, feedback_note) =
            match repairer.repair_tool_input(effective_name, args.clone(), &spec.parameters_schema)
            {
                Ok(mut rep) => {
                    if let Some(act) = alias_action {
                        rep.actions.insert(0, act);
                        rep.feedback_note =
                            format_tool_repair_feedback(effective_name, &rep.actions);
                    }
                    (rep.repaired_input, rep.feedback_note)
                }
                Err(err) => {
                    if !args.is_object() {
                        return HermesToolResult::err(effective_name, err.to_string())
                            .with_duration(start.elapsed().as_millis() as u64);
                    }
                    let note = alias_action.and_then(|act| {
                        format_tool_repair_feedback(effective_name, &[act])
                    });
                    (args, note)
                }
            };

        // Live AgentMode enforcement (`Plan` read-only outside `.opencode/plan/*`, `Explore` read-only).
        if let Err(reason) = enforce_agent_mode_guard(ctx, effective_name, spec.read_only, &args)
        {
            return HermesToolResult::err(effective_name, reason)
                .with_duration(start.elapsed().as_millis() as u64);
        }

        const REMOTE_COMPUTER_TOOLS: &[&str] = &[
            "computer_list",
            "computer_status",
            "computer_lease_acquire",
            "computer_bind",
            "computer_configure_cloud",
            "computer_exec",
            "computer_file",
            "computer_screen",
        ];

        // TIR pre-execution check (note: terminal & execute_code also run full ApprovalQueue inside tools_terminal;
        // remote/cloud computer tools bypass local workspace path containment so remote paths like `/srv/app` work).
        if let Ok(sec) = ctx.security.read() {
            if REMOTE_COMPUTER_TOOLS.contains(&effective_name) {
                let arg_len = serde_json::to_string(&args).map(|s| s.len()).unwrap_or(0);
                if arg_len > sec.tir_policy.max_argument_bytes {
                    return HermesToolResult::err(
                        effective_name,
                        format!(
                            "Tool arguments exceed TIR max_argument_bytes ({} > {})",
                            arg_len, sec.tir_policy.max_argument_bytes
                        ),
                    )
                    .with_duration(start.elapsed().as_millis() as u64);
                }
            } else {
                match sec.pre_execute_check(effective_name, &args) {
                    TirVerdict::Block { reason } => {
                        return HermesToolResult::err(effective_name, reason)
                            .with_duration(start.elapsed().as_millis() as u64);
                    }
                    TirVerdict::Allow => {}
                    TirVerdict::RequireApproval { reason, .. } => {
                        if !matches!(effective_name, "terminal" | "execute_code") {
                            return HermesToolResult::err(
                                effective_name,
                                format!("Tool '{effective_name}' requires approval: {reason}"),
                            )
                            .with_duration(start.elapsed().as_millis() as u64);
                        }
                    }
                }
            }
        }

        let res = match spec.toolset {
            ToolsetId::Core => execute_core_toolset_tool(effective_name, args, ctx).await,
            ToolsetId::File | ToolsetId::Workspace | ToolsetId::Todo | ToolsetId::Planning => {
                execute_file_tool(effective_name, args, ctx).await
            }
            ToolsetId::Terminal | ToolsetId::CodeExecution => {
                execute_terminal_tool(effective_name, args, ctx).await
            }
            ToolsetId::Web
            | ToolsetId::Browser
            | ToolsetId::AudioTts
            | ToolsetId::AudioStt
            | ToolsetId::Vision
            | ToolsetId::ImageGen
            | ToolsetId::VideoGen => execute_web_media_tool(effective_name, args, ctx).await,
            ToolsetId::ComputerUse => execute_computer_use_tool(effective_name, args, ctx).await,
            ToolsetId::Skills => execute_skills_tool(effective_name, args, ctx).await,
            ToolsetId::Subagents
            | ToolsetId::Cronjob
            | ToolsetId::Kanban
            | ToolsetId::Clarify
            | ToolsetId::DesktopUi
            | ToolsetId::Connections
            | ToolsetId::Reasoning
            | ToolsetId::Mcp
            | ToolsetId::SessionSearch
            | ToolsetId::Memory
            | ToolsetId::Honcho
            | ToolsetId::Voice => execute_agentic_tool(effective_name, args, ctx).await,
            ToolsetId::PlatformIm => execute_platform_im_tool(effective_name, args, ctx).await,
        };

        finalize_tool_result(res, feedback_note, ctx, start)
    }
}

async fn execute_core_toolset_tool(
    name: &str,
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    match name {
        "toolset_list" => {
            let only_enabled = args
                .get("only_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let Ok(reg) = ctx.toolsets.read() else {
                return HermesToolResult::err(name, "ToolsetRegistry lock poisoned");
            };
            let mut summary = reg.summary_json();
            if only_enabled {
                if let Some(arr) = summary.get_mut("toolsets").and_then(|v| v.as_array_mut()) {
                    arr.retain(|item| item.get("enabled").and_then(|e| e.as_bool()) == Some(true));
                }
            }
            HermesToolResult::ok(
                name,
                serde_json::to_string_pretty(&summary).unwrap_or_default(),
                Some(summary),
            )
        }
        "toolset_enable" => {
            let Some(target) = args.get("name").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'name' parameter");
            };
            let Ok(mut reg) = ctx.toolsets.write() else {
                return HermesToolResult::err(name, "ToolsetRegistry lock poisoned");
            };
            if reg.is_mutation_locked() {
                return HermesToolResult::err(
                    name,
                    "Toolset mutation is locked by immutable subagent policy",
                );
            }
            match reg.enable_by_name(target) {
                Ok(enabled) => {
                    let enabled_set: HashSet<ToolsetId> = enabled.iter().copied().collect();
                    if let Ok(mut hydrated) = ctx.hydrated_tools.write() {
                        for spec in reg.active_specs() {
                            if enabled_set.contains(&spec.toolset) {
                                hydrated.insert(spec.name);
                            }
                        }
                    }
                    let names: Vec<&str> = enabled.iter().map(|t| t.as_str()).collect();
                    let payload = json!({ "enabled": names, "active_tool_count": reg.active_specs().len() });
                    HermesToolResult::ok(name, format!("Enabled toolset(s): {}", names.join(", ")), Some(payload))
                }
                Err(e) => HermesToolResult::err(name, e),
            }
        }
        "toolset_disable" => {
            let Some(target) = args.get("name").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'name' parameter");
            };
            let Ok(mut reg) = ctx.toolsets.write() else {
                return HermesToolResult::err(name, "ToolsetRegistry lock poisoned");
            };
            if reg.is_mutation_locked() {
                return HermesToolResult::err(
                    name,
                    "Toolset mutation is locked by immutable subagent policy",
                );
            }
            match reg.disable_by_name(target) {
                Ok(id) => {
                    if let Ok(mut hydrated) = ctx.hydrated_tools.write() {
                        let active_names: HashSet<String> =
                            reg.active_specs().into_iter().map(|s| s.name).collect();
                        hydrated.retain(|tool_name| active_names.contains(tool_name));
                    }
                    let payload = json!({ "disabled": id.as_str(), "active_tool_count": reg.active_specs().len() });
                    HermesToolResult::ok(name, format!("Disabled toolset '{}'", id.as_str()), Some(payload))
                }
                Err(e) => HermesToolResult::err(name, e),
            }
        }
        "tool_search" => execute_meta_tool_search(args, ctx),
        "tool_describe" => execute_meta_tool_describe(args, ctx),
        "tool_call" => execute_meta_tool_call(args, ctx).await,
        "sleep_and_watch" => execute_sleep_and_watch_tool(args, ctx).await,
        "watch_list" => {
            let Some(ref rt) = ctx.watch_runtime else {
                return HermesToolResult::ok(
                    name,
                    "WatchRuntime is not attached in this environment.",
                    Some(json!({ "tasks": [] })),
                );
            };
            let active_only = args
                .get("active_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let tasks = rt.list_tasks(None, Some(&ctx.session_id), active_only);
            let summary = json!({ "count": tasks.len(), "tasks": tasks });
            HermesToolResult::ok(
                name,
                serde_json::to_string_pretty(&summary).unwrap_or_default(),
                Some(summary),
            )
        }
        "watch_cancel" => {
            let Some(watch_id) = extract_non_empty_str(&args, &["watch_id", "id"]) else {
                return HermesToolResult::err(name, "Missing required 'watch_id' parameter");
            };
            let kill_process = args
                .get("kill_process")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let Some(ref rt) = ctx.watch_runtime else {
                return HermesToolResult::err(name, "WatchRuntime is not attached");
            };
            match rt.cancel_watch(watch_id, kill_process).await {
                Ok(true) => HermesToolResult::ok(
                    name,
                    format!("Cancelled watch '{watch_id}' (kill_process={kill_process})."),
                    Some(json!({ "watch_id": watch_id, "cancelled": true, "kill_process": kill_process })),
                ),
                Ok(false) => HermesToolResult::err(name, format!("Watch '{watch_id}' not found")),
                Err(e) => HermesToolResult::err(name, e),
            }
        }
        _ => HermesToolResult::err(name, format!("Unsupported core tool '{name}'")),
    }
}

/// Core high-frequency tools exposed with full JSON schema upfront in Tier 1
/// alongside the 3 progressive-discovery meta-tools (`tool_search`, `tool_describe`, `tool_call`).
pub const PROGRESSIVE_DIRECT_CORE_TOOLS: &[&str] = &[
    "read_file",
    "write_file",
    "patch",
    "search_files",
    "list_dir",
    "terminal",
    "todo_write",
    "memory",
    "skill_list",
    "skill_view",
    "clarify",
    "think",
    "web_search",
    "web_extract",
];

const PROGRESSIVE_BROWSER_SCENE_TOOLS: &[&str] = &[
    "browser_subagent",
    "browser_subagent_close",
    "browser_navigate",
    "browser_snapshot",
    "browser_click",
    "browser_type",
];

const PROGRESSIVE_PLATFORM_IM_SCENE_TOOLS: &[&str] = &["send_message", "get_chat_history"];

const PROGRESSIVE_COMPUTER_USE_SCENE_TOOLS: &[&str] = &[
    "computer_list",
    "computer_status",
    "computer_configure_cloud",
    "computer_bind",
    "computer_lease_acquire",
    "computer_exec",
    "computer_file",
    "computer_screen",
];

fn compact_tool_summary(description: &str) -> String {
    let trimmed = description.trim();
    if trimmed.is_empty() {
        return "Tool action".to_string();
    }
    let first_line = trimmed.lines().next().unwrap_or(trimmed).trim();
    let sentence = first_line
        .split_once(". ")
        .map(|(head, _)| head)
        .unwrap_or(first_line);
    const MAX_SUMMARY_CHARS: usize = 120;
    if sentence.chars().count() <= MAX_SUMMARY_CHARS {
        sentence.to_string()
    } else {
        let mut out: String = sentence.chars().take(MAX_SUMMARY_CHARS - 1).collect();
        out.push('…');
        out
    }
}

/// Classifies a built-in Hermes tool into Tier 1 (`DirectCore` / `DirectScene`) or Tier 2 (`Deferred`).
pub fn classify_tool_exposure_tier(spec: &HermesToolSpec) -> ToolExposureTier {
    if PROGRESSIVE_DIRECT_CORE_TOOLS.contains(&spec.name.as_str()) {
        return ToolExposureTier::DirectCore;
    }
    if PROGRESSIVE_BROWSER_SCENE_TOOLS.contains(&spec.name.as_str()) {
        return ToolExposureTier::DirectScene {
            scene: "browser".to_string(),
        };
    }
    if PROGRESSIVE_PLATFORM_IM_SCENE_TOOLS.contains(&spec.name.as_str()) {
        return ToolExposureTier::DirectScene {
            scene: "platform_im".to_string(),
        };
    }
    if PROGRESSIVE_COMPUTER_USE_SCENE_TOOLS.contains(&spec.name.as_str()) {
        return ToolExposureTier::DirectScene {
            scene: "computer_use".to_string(),
        };
    }
    ToolExposureTier::Deferred
}

/// Determines which progressive tool scenes should be promoted to Tier 1 for the current turn.
pub fn active_progressive_scenes(prompt: &str, ctx: &HermesToolContext) -> Vec<&'static str> {
    let mut scenes = Vec::new();
    let lower = prompt.to_ascii_lowercase();
    let has_active_browser = ctx
        .browser_sessions
        .as_ref()
        .is_some_and(|reg| reg.active_session_id().is_some())
        || ctx.bot_browser.is_some();
    let mentions_browser = lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("browser")
        || lower.contains("webpage")
        || lower.contains("website")
        || lower.contains("screenshot")
        || prompt.contains("浏览器")
        || prompt.contains("网页")
        || prompt.contains("打开网站")
        || prompt.contains("截图");
    if has_active_browser || mentions_browser {
        scenes.push("browser");
    }
    if ctx.platform_im_bridge.is_some() && ctx.chat_id.is_some() {
        scenes.push("platform_im");
    }
    if ctx.computer_provider.is_some() {
        let mentions_computer = lower.contains("computer")
            || lower.contains("cloud")
            || lower.contains("server")
            || lower.contains("ssh")
            || lower.contains("node")
            || prompt.contains("电脑")
            || prompt.contains("服务器")
            || prompt.contains("云主机")
            || prompt.contains("远程")
            || prompt.contains("截屏");
        if mentions_computer {
            scenes.push("computer_use");
        }
    }
    scenes
}

/// Marks `tool_name` as hydrated for the current turn so subsequent loop iterations inject its full JSON schema.
pub fn hydrate_tool(ctx: &HermesToolContext, tool_name: &str) {
    let trimmed = tool_name.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Ok(mut guard) = ctx.hydrated_tools.write() {
        guard.insert(trimmed.to_string());
    }
}

/// Returns a snapshot of tools hydrated during the current turn via `tool_describe` or `tool_call`.
pub fn snapshot_hydrated_tools(ctx: &HermesToolContext) -> HashSet<String> {
    ctx.hydrated_tools
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// Builds a two-tier [`FabushiToolCatalog`] scoped strictly to the currently permitted `specs`.
///
/// External MCP tools are registered via [`FabushiToolCatalog::register_mcp_tool`] so they default
/// to [`ToolExposureTier::Deferred`] and never bloat the upfront system prompt.
pub fn build_progressive_tool_catalog(
    specs: &[HermesToolSpec],
    ctx: &HermesToolContext,
) -> FabushiToolCatalog {
    let mut catalog = FabushiToolCatalog::new();
    let mcp_server_ids: HashMap<String, String> = ctx
        .mcp_registry
        .read()
        .ok()
        .map(|reg| {
            reg.list_tools()
                .into_iter()
                .map(|t| {
                    let sid = t
                        .server_id
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "external".to_string());
                    (t.name, sid)
                })
                .collect()
        })
        .unwrap_or_default();

    for spec in specs {
        if matches!(
            spec.name.as_str(),
            META_TOOL_SEARCH | META_TOOL_DESCRIBE | META_TOOL_CALL
        ) {
            continue;
        }
        let short_summary = compact_tool_summary(&spec.description);
        let tags = vec![
            spec.toolset.as_str().to_string(),
            if spec.read_only {
                "read_only".to_string()
            } else {
                "mutating".to_string()
            },
        ];
        if spec.toolset == ToolsetId::Mcp && find_tool_spec(&spec.name).is_none() {
            let server_id = mcp_server_ids
                .get(&spec.name)
                .cloned()
                .unwrap_or_else(|| "external".to_string());
            let _ = catalog.register_mcp_tool(
                server_id,
                spec.name.clone(),
                short_summary,
                spec.description.clone(),
                spec.parameters_schema.clone(),
                tags,
                spec.parallel_safe,
            );
        } else {
            let _ = catalog.register(ToolDefinition {
                name: spec.name.clone(),
                short_summary,
                description: spec.description.clone(),
                parameters_schema: spec.parameters_schema.clone(),
                tags,
                tier: classify_tool_exposure_tier(spec),
                source: ToolSource::Builtin,
                concurrency_safe: spec.parallel_safe,
            });
        }
    }
    catalog
}

fn execute_meta_tool_search(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(query) = extract_non_empty_str(&args, &["query", "q"]) else {
        return HermesToolResult::err(META_TOOL_SEARCH, "Missing required 'query' parameter");
    };
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(8)
        .clamp(1, 25) as usize;
    let permitted_specs = HermesToolExecutor::list_specs(ctx);
    let catalog = build_progressive_tool_catalog(&permitted_specs, ctx);
    let hits = catalog.search(query, limit);
    let summary_lines: Vec<String> = hits
        .iter()
        .map(|h| {
            let src = match &h.source {
                ToolSource::Builtin => "builtin".to_string(),
                ToolSource::Mcp { server_id } => format!("mcp:{server_id}"),
            };
            format!("- {} [{}] (score={:.2}): {}", h.name, src, h.score, h.short_summary)
        })
        .collect();
    let output = if summary_lines.is_empty() {
        format!("No permitted tools matched query '{query}'.")
    } else {
        format!(
            "Found {} matching tool(s) for '{query}':\n{}\nCall `tool_describe` to hydrate full JSON schema(s) or `tool_call` to invoke directly.",
            hits.len(),
            summary_lines.join("\n")
        )
    };
    HermesToolResult::ok(
        META_TOOL_SEARCH,
        output,
        Some(json!({
            "query": query,
            "count": hits.len(),
            "hits": hits,
        })),
    )
}

fn execute_meta_tool_describe(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let mut requested_names: Vec<String> = Vec::new();
    if let Some(single) = extract_non_empty_str(&args, &["name", "tool_name"]) {
        requested_names.push(single.to_string());
    }
    if let Some(arr) = args.get("names").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                if !requested_names.iter().any(|existing| existing == s) {
                    requested_names.push(s.to_string());
                }
            }
        }
    }
    if requested_names.is_empty() {
        return HermesToolResult::err(
            META_TOOL_DESCRIBE,
            "Missing required 'name' or 'names' parameter",
        );
    }

    let permitted_specs = HermesToolExecutor::list_specs(ctx);
    let catalog = build_progressive_tool_catalog(&permitted_specs, ctx);
    let mut details = Vec::new();
    let mut hydrated = Vec::new();
    let mut missing = Vec::new();
    for target in &requested_names {
        if let Some(detail) = catalog.describe(target) {
            hydrate_tool(ctx, &detail.name);
            hydrated.push(detail.name.clone());
            details.push(detail);
        } else {
            missing.push(target.clone());
        }
    }

    if details.is_empty() {
        return HermesToolResult::err(
            META_TOOL_DESCRIBE,
            format!(
                "No permitted tool(s) found for: {}",
                missing.join(", ")
            ),
        );
    }

    let structured = if details.len() == 1 && missing.is_empty() {
        let d = &details[0];
        json!({
            "name": d.name,
            "short_summary": d.short_summary,
            "description": d.description,
            "parameters_schema": d.parameters_schema,
            "tags": d.tags,
            "source": d.source,
            "concurrency_safe": d.concurrency_safe,
            "hydrated": true,
            "hydrated_tools": hydrated,
            "tools": details,
        })
    } else {
        json!({
            "hydrated": true,
            "hydrated_tools": hydrated,
            "missing": missing,
            "tools": details,
        })
    };
    let output = serde_json::to_string_pretty(&structured).unwrap_or_default();
    HermesToolResult::ok(META_TOOL_DESCRIBE, output, Some(structured))
}

async fn execute_meta_tool_call(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(target_name) = extract_non_empty_str(&args, &["name", "tool_name"]) else {
        return HermesToolResult::err(META_TOOL_CALL, "Missing required 'name' parameter");
    };
    if matches!(
        target_name,
        META_TOOL_SEARCH | META_TOOL_DESCRIBE | META_TOOL_CALL
    ) {
        return HermesToolResult::err(
            META_TOOL_CALL,
            format!("Meta-tool '{target_name}' cannot be invoked recursively via '{META_TOOL_CALL}'"),
        );
    }
    let target_args = args
        .get("arguments")
        .or_else(|| args.get("args"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !target_args.is_object() {
        return HermesToolResult::err(
            META_TOOL_CALL,
            format!("'arguments' for '{target_name}' must be a JSON object"),
        );
    }

    // Hydrate permitted target tools so subsequent iterations have direct schema visibility.
    let is_permitted_in_catalog = HermesToolExecutor::list_specs(ctx)
        .iter()
        .any(|s| s.name == target_name);
    if is_permitted_in_catalog {
        hydrate_tool(ctx, target_name);
    }

    let mut delegated = Box::pin(HermesToolExecutor::execute(target_name, target_args, ctx)).await;
    delegated.tool_name = META_TOOL_CALL.to_string();
    delegated
}

fn parse_watch_target_obj(obj: &Value, ctx: &HermesToolContext) -> Result<WatchTarget, String> {
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let inferred_kind = if !kind.is_empty() {
        kind
    } else if obj.get("process_id").and_then(Value::as_str).is_some() {
        "terminal_process".to_owned()
    } else if obj.get("session_id").is_some()
        || obj.get("browser_session_id").is_some()
        || obj.get("selector_present").is_some()
        || obj.get("selector_gone").is_some()
        || obj.get("text_contains").is_some()
        || obj.get("text_absent").is_some()
        || obj.get("text_stable_secs").is_some()
        || obj.get("url_contains").is_some()
        || obj.get("url_changed_from").is_some()
        || obj.get("js_condition").is_some()
    {
        "browser_tab".to_owned()
    } else if obj.get("path").is_some() || obj.get("file_path").is_some() {
        "file_path".to_owned()
    } else if obj.get("url").is_some() || obj.get("http_url").is_some() {
        "http_endpoint".to_owned()
    } else if obj.get("delay_secs").is_some() {
        "timer".to_owned()
    } else {
        return Err("Unable to infer watch target type; specify 'type' (terminal_process | browser_tab | file_path | http_endpoint | timer)".to_owned());
    };

    match inferred_kind.as_str() {
        "terminal_process" | "terminal" | "process" => {
            let process_id = extract_non_empty_str(obj, &["process_id", "id"])
                .ok_or_else(|| "terminal_process target requires 'process_id'".to_owned())?
                .to_owned();
            let command = ctx
                .processes
                .snapshot_full(&process_id)
                .map(|s| s.command)
                .unwrap_or_default();
            Ok(WatchTarget::TerminalProcess {
                process_id,
                command,
                wake_on_exit: obj
                    .get("wake_on_exit")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                stdout_pattern: extract_non_empty_str(obj, &["stdout_pattern"]).map(str::to_owned),
                stderr_pattern: extract_non_empty_str(obj, &["stderr_pattern"]).map(str::to_owned),
                stall_timeout_secs: obj.get("stall_timeout_secs").and_then(Value::as_u64),
            })
        }
        "browser_tab" | "browser" => {
            let default_sid = ctx
                .browser_sessions
                .as_ref()
                .and_then(|reg| reg.active_session_id())
                .unwrap_or_else(|| "default".to_owned());
            let session_id = extract_non_empty_str(obj, &["session_id", "browser_session_id"])
                .map(str::to_owned)
                .unwrap_or(default_sid);
            Ok(WatchTarget::BrowserTab {
                session_id,
                url_hint: extract_non_empty_str(obj, &["url_hint"]).map(str::to_owned),
                selector_present: extract_non_empty_str(obj, &["selector_present"]).map(str::to_owned),
                selector_gone: extract_non_empty_str(obj, &["selector_gone"]).map(str::to_owned),
                text_contains: extract_non_empty_str(obj, &["text_contains"]).map(str::to_owned),
                text_absent: extract_non_empty_str(obj, &["text_absent"]).map(str::to_owned),
                text_stable_secs: obj.get("text_stable_secs").and_then(Value::as_u64),
                url_contains: extract_non_empty_str(obj, &["url_contains"]).map(str::to_owned),
                url_changed_from: extract_non_empty_str(obj, &["url_changed_from"]).map(str::to_owned),
                js_condition: extract_non_empty_str(obj, &["js_condition"]).map(str::to_owned),
                wake_on_anomaly: obj
                    .get("wake_on_anomaly")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                stall_timeout_secs: obj.get("stall_timeout_secs").and_then(Value::as_u64),
                poll_interval_ms: obj
                    .get("poll_interval_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(1_500),
            })
        }
        "file_path" | "file" => {
            let raw_path = extract_non_empty_str(obj, &["path", "file_path"])
                .ok_or_else(|| "file_path target requires 'path'".to_owned())?;
            let validated = ctx
                .security
                .read()
                .map_err(|_| "SecurityEngine lock poisoned".to_owned())?
                .validate_path(std::path::Path::new(raw_path))?;
            let condition = if let Some(cond_val) = obj.get("condition") {
                if let Ok(parsed) = serde_json::from_value::<FileWatchCondition>(cond_val.clone()) {
                    parsed
                } else {
                    let cond_str = cond_val
                        .as_str()
                        .or_else(|| cond_val.get("mode").and_then(Value::as_str))
                        .unwrap_or("modified")
                        .trim()
                        .to_ascii_lowercase();
                    match cond_str.as_str() {
                        "exists" => FileWatchCondition::Exists,
                        "size_stable" | "stable" => FileWatchCondition::SizeStable {
                            stable_secs: cond_val
                                .get("stable_secs")
                                .or_else(|| obj.get("stable_secs"))
                                .and_then(Value::as_u64)
                                .unwrap_or(3),
                        },
                        "contains" => {
                            let needle = cond_val
                                .get("needle")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .or_else(|| {
                                    extract_non_empty_str(obj, &["needle", "text_contains"])
                                })
                                .ok_or_else(|| {
                                    "file_path condition='contains' requires 'needle'".to_owned()
                                })?;
                            FileWatchCondition::Contains {
                                needle: needle.to_owned(),
                            }
                        }
                        _ => FileWatchCondition::Modified,
                    }
                }
            } else {
                FileWatchCondition::Modified
            };
            Ok(WatchTarget::FilePath {
                path: validated.display().to_string(),
                condition,
            })
        }
        "http_endpoint" | "http" => {
            let url = extract_non_empty_str(obj, &["url", "http_url"])
                .ok_or_else(|| "http_endpoint target requires 'url'".to_owned())?
                .to_owned();
            Ok(WatchTarget::HttpEndpoint {
                url,
                expect_status: obj
                    .get("expect_status")
                    .and_then(Value::as_u64)
                    .and_then(|n| u16::try_from(n).ok()),
                body_contains: extract_non_empty_str(obj, &["body_contains"]).map(str::to_owned),
                wake_on_error: obj
                    .get("wake_on_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                poll_interval_ms: obj
                    .get("poll_interval_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(2_000),
            })
        }
        "timer" | "delay" => {
            let delay_secs = obj
                .get("delay_secs")
                .and_then(Value::as_u64)
                .ok_or_else(|| "timer target requires 'delay_secs'".to_owned())?;
            Ok(WatchTarget::Timer {
                delay_secs: delay_secs.max(1),
            })
        }
        other => Err(format!("Unsupported watch target type '{other}'")),
    }
}

async fn execute_sleep_and_watch_tool(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(ref rt) = ctx.watch_runtime else {
        return HermesToolResult::err(
            "sleep_and_watch",
            "WatchRuntime is not attached in this host environment",
        );
    };
    let resume_goal = extract_non_empty_str(&args, &["resume_goal", "goal"])
        .unwrap_or("Inspect the completed background task result and continue.")
        .to_owned();
    let label = extract_non_empty_str(&args, &["label", "title"])
        .unwrap_or("")
        .to_owned();
    let timeout_secs = args
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .unwrap_or(600)
        .clamp(5, 3600);

    let mut targets = Vec::new();
    if let Some(arr) = args.get("targets").and_then(Value::as_array) {
        for item in arr {
            match parse_watch_target_obj(item, ctx) {
                Ok(t) => targets.push(t),
                Err(e) => return HermesToolResult::err("sleep_and_watch", e),
            }
        }
    } else {
        match parse_watch_target_obj(&args, ctx) {
            Ok(t) => targets.push(t),
            Err(e) => return HermesToolResult::err("sleep_and_watch", e),
        }
    }

    // Smart inline guard for browser_tab watches:
    // 1. If the tab already emitted a recent (<8s) transient error/warning toast, surface it
    //    immediately instead of putting the agent to sleep blindly.
    // 2. If timeout_secs < 20 for a single browser_tab target, execute a fast inline wait loop
    //    (250ms polling) WITHOUT suspending the turn or spawning a Background Watch card.
    if targets.len() == 1 {
        if let WatchTarget::BrowserTab {
            ref session_id,
            ref selector_present,
            ref selector_gone,
            ref text_contains,
            ref text_absent,
            text_stable_secs,
            ref url_contains,
            ref url_changed_from,
            ref js_condition,
            wake_on_anomaly,
            ..
        } = targets[0]
        {
            if let Some(sess) = ctx
                .browser_sessions
                .as_ref()
                .and_then(|reg| reg.get_session(session_id))
            {
                if let Ok(first_obs) = sess
                    .passive_observe_page_since(
                        selector_present.as_deref(),
                        selector_gone.as_deref(),
                        text_contains.as_deref(),
                        text_absent.as_deref(),
                        js_condition.as_deref(),
                        0,
                    )
                    .await
                {
                    let recent_alerts: Vec<bot_browser::types::BrowserTransientEvent> = first_obs
                        .transient_events
                        .iter()
                        .filter(|ev| ev.is_error_or_warning() && ev.age_ms <= 8_000)
                        .cloned()
                        .collect();
                    if wake_on_anomaly && !recent_alerts.is_empty() {
                        let alert_lines = recent_alerts
                            .iter()
                            .map(|e| format!("- ❌ [{}/{}] {}", e.kind, e.level, e.text))
                            .collect::<Vec<_>>()
                            .join("\n");
                        let output = format!(
                            "Skipped background sleep: browser tab '{}' already emitted recent transient alert/error message(s) on {}:\n{}\nHandle this message directly instead of sleeping or retrying blindly.",
                            session_id, first_obs.url, alert_lines
                        );
                        return HermesToolResult::ok(
                            "sleep_and_watch",
                            output,
                            Some(json!({
                                "inline_completed": true,
                                "skipped_background_sleep": true,
                                "reason": "recent_transient_alert",
                                "session_id": session_id,
                                "url": first_obs.url,
                                "title": first_obs.title,
                                "transient_events": recent_alerts,
                                "inline_errors": first_obs.inline_errors,
                            })),
                        );
                    }

                    if timeout_secs < 20 {
                        let started = std::time::Instant::now();
                        let max_inline = std::time::Duration::from_secs(timeout_secs.min(15));
                        let mut cur_seq = first_obs.observer_seq;
                        let mut last_hash = first_obs.text_hash.clone();
                        let mut last_len = first_obs.text_len;
                        let mut last_change_at = std::time::Instant::now();
                        let mut latched_text_contains = first_obs.text_contains == Some(true);
                        let mut seen_seqs: std::collections::HashSet<u64> =
                            first_obs.transient_events.iter().map(|e| e.seq).collect();
                        let mut collected_events = first_obs.transient_events.clone();
                        let mut latest_obs = first_obs;

                        loop {
                            let has_explicit = selector_present.is_some()
                                || selector_gone.is_some()
                                || text_contains.is_some()
                                || text_absent.is_some()
                                || url_contains.is_some()
                                || url_changed_from.is_some()
                                || js_condition.is_some();
                            let explicit_ok = selector_present
                                .as_ref()
                                .is_none_or(|_| latest_obs.selector_present == Some(true))
                                && selector_gone
                                    .as_ref()
                                    .is_none_or(|_| latest_obs.selector_gone == Some(true))
                                && text_contains
                                    .as_ref()
                                    .is_none_or(|_| latched_text_contains || latest_obs.text_contains == Some(true))
                                && text_absent
                                    .as_ref()
                                    .is_none_or(|_| latest_obs.text_absent == Some(true))
                                && url_contains
                                    .as_ref()
                                    .is_none_or(|sub| latest_obs.url.contains(sub.as_str()))
                                && url_changed_from
                                    .as_ref()
                                    .is_none_or(|prev| latest_obs.url != *prev)
                                && js_condition
                                    .as_ref()
                                    .is_none_or(|_| latest_obs.js_matched == Some(true));
                            let stable_ok = match text_stable_secs {
                                Some(req) => {
                                    latest_obs.text_len > 0
                                        && last_change_at.elapsed()
                                            >= std::time::Duration::from_secs(req.clamp(1, 5))
                                }
                                None => true,
                            };
                            let matched = if text_stable_secs.is_some() {
                                stable_ok && (!has_explicit || explicit_ok)
                            } else {
                                has_explicit && explicit_ok
                            };

                            if matched || started.elapsed() >= max_inline {
                                let elapsed_ms = started.elapsed().as_millis() as u64;
                                let status_str = if matched { "matched" } else { "timed_out" };
                                let mut out = format!(
                                    "Completed short browser wait inline ({status_str}, {elapsed_ms}ms) on {} without spawning a background watch.\nNote: for fast UI waits (<20s), prefer `browser_wait_for` or rely on the inline feedback returned by click/type/select actions.\n",
                                    latest_obs.url
                                );
                                if !collected_events.is_empty() {
                                    out.push_str("⚡ Transient / Alert Messages:\n");
                                    for ev in &collected_events {
                                        out.push_str(&format!("- [{}/{}] {}\n", ev.kind, ev.level, ev.text));
                                    }
                                }
                                if !latest_obs.inline_errors.is_empty() {
                                    out.push_str("⚠️ Inline Validation Errors:\n");
                                    for err in &latest_obs.inline_errors {
                                        out.push_str(&format!("- {err}\n"));
                                    }
                                }
                                if !latest_obs.text_tail.is_empty() {
                                    out.push_str(&format!("\nPage text tail:\n{}", latest_obs.text_tail));
                                }
                                return HermesToolResult::ok(
                                    "sleep_and_watch",
                                    out.trim_end().to_string(),
                                    Some(json!({
                                        "inline_completed": true,
                                        "matched": matched,
                                        "duration_ms": elapsed_ms,
                                        "session_id": session_id,
                                        "url": latest_obs.url,
                                        "title": latest_obs.title,
                                        "transient_events": collected_events,
                                        "inline_errors": latest_obs.inline_errors,
                                    })),
                                );
                            }

                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                            match sess
                                .passive_observe_page_since(
                                    selector_present.as_deref(),
                                    selector_gone.as_deref(),
                                    text_contains.as_deref(),
                                    text_absent.as_deref(),
                                    js_condition.as_deref(),
                                    cur_seq,
                                )
                                .await
                            {
                                Ok(obs) => {
                                    cur_seq = cur_seq.max(obs.observer_seq);
                                    if obs.text_hash != last_hash || obs.text_len != last_len {
                                        last_hash = obs.text_hash.clone();
                                        last_len = obs.text_len;
                                        last_change_at = std::time::Instant::now();
                                    }
                                    if obs.text_contains == Some(true) {
                                        latched_text_contains = true;
                                    }
                                    let mut new_alert = Vec::new();
                                    for ev in &obs.transient_events {
                                        if seen_seqs.insert(ev.seq) {
                                            collected_events.push(ev.clone());
                                            if let Some(needle) = text_contains {
                                                if ev.text.contains(needle.as_str()) {
                                                    latched_text_contains = true;
                                                }
                                            }
                                            if ev.is_error_or_warning() {
                                                new_alert.push(ev.clone());
                                            }
                                        }
                                    }
                                    latest_obs = obs;
                                    if wake_on_anomaly && !new_alert.is_empty() {
                                        let elapsed_ms = started.elapsed().as_millis() as u64;
                                        let alert_lines = new_alert
                                            .iter()
                                            .map(|e| format!("- ❌ [{}/{}] {}", e.kind, e.level, e.text))
                                            .collect::<Vec<_>>()
                                            .join("\n");
                                        let output = format!(
                                            "Short browser wait stopped early ({elapsed_ms}ms) on {} — transient alert/error detected:\n{}\nHandle this alert directly instead of sleeping.",
                                            latest_obs.url, alert_lines
                                        );
                                        return HermesToolResult::ok(
                                            "sleep_and_watch",
                                            output,
                                            Some(json!({
                                                "inline_completed": true,
                                                "matched": false,
                                                "aborted_on_toast_error": true,
                                                "duration_ms": elapsed_ms,
                                                "session_id": session_id,
                                                "url": latest_obs.url,
                                                "title": latest_obs.title,
                                                "transient_events": collected_events,
                                                "inline_errors": latest_obs.inline_errors,
                                            })),
                                        );
                                    }
                                }
                                Err(e) => {
                                    return HermesToolResult::err("sleep_and_watch", e.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let req = RegisterWatchRequest {
        chat_id: ctx.chat_id,
        bot_id: ctx.bot_id,
        bound_agent_id: ctx.bound_agent_id.clone(),
        session_id: ctx.session_id.clone(),
        title: label,
        resume_goal,
        targets,
        timeout_secs,
    };

    match rt.register_watch(
        req,
        Arc::clone(&ctx.processes),
        ctx.browser_sessions.clone(),
        Some(ctx.http_client.clone()),
    ) {
        Ok((task, suspend_spec)) => {
            let output = format!(
                "Entered zero-token Active Sleep (watch_id='{}', task='{}', targets='{}', timeout={}s). Turn suspended; you will be automatically woken when the target completes, changes, or hits an anomaly.",
                task.watch_id, task.title, task.target_summary, task.timeout_secs
            );
            HermesToolResult::ok(
                "sleep_and_watch",
                output,
                Some(serde_json::to_value(&task).unwrap_or_default()),
            )
            .with_suspend_turn(suspend_spec)
        }
        Err(e) => HermesToolResult::err("sleep_and_watch", e),
    }
}

fn extract_non_empty_str<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| {
        args.get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    })
}

async fn execute_skills_tool(
    spec_name: &str,
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    match spec_name {
        "skill_list" => {
            let mut res =
                execute_agentic_tool("skill_manage", json!({ "action": "list" }), ctx).await;
            res.tool_name = "skill_list".to_string();
            res
        }
        "skill_view" => {
            let name_val = args
                .get("name")
                .or_else(|| args.get("skill_name"))
                .cloned()
                .unwrap_or(Value::Null);
            if name_val
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            {
                return HermesToolResult::err("skill_view", "Missing required 'name' parameter");
            }
            let mut res = execute_agentic_tool(
                "skill_manage",
                json!({ "action": "view", "name": name_val }),
                ctx,
            )
            .await;
            res.tool_name = "skill_view".to_string();
            res
        }
        _ => execute_agentic_tool(spec_name, args, ctx).await,
    }
}

async fn execute_computer_use_tool(
    spec_name: &str,
    mut args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    let approval_mode = ctx
        .security
        .read()
        .map(|s| s.approvals.get_session_mode(&ctx.session_id))
        .unwrap_or(ApprovalMode::Prompt);

    match spec_name {
        "computer_list" | "computer_configure_cloud" => {
            return execute_agentic_tool(spec_name, args, ctx).await;
        }
        "computer_status" => {
            let list_res = execute_agentic_tool("computer_list", json!({}), ctx).await;
            let lease_res =
                execute_agentic_tool("computer_use", json!({ "action": "lease_status" }), ctx)
                    .await;
            let summary = json!({
                "session_id": ctx.session_id,
                "approval_mode": approval_mode.as_str(),
                "computers_ok": list_res.success,
                "computers": list_res.structured.unwrap_or_else(|| Value::Array(Vec::new())),
                "computers_message": list_res.output,
                "lease": lease_res.structured.unwrap_or(Value::Null),
                "lease_message": lease_res.output,
            });
            return HermesToolResult::ok(
                "computer_status",
                serde_json::to_string_pretty(&summary).unwrap_or_default(),
                Some(summary),
            );
        }
        _ => {}
    }

    let cua_action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let is_fenced_cua = matches!(
        cua_action.as_str(),
        "click" | "move_cursor" | "key_press" | "type_string" | "screenshot" | "wait"
    );
    let is_lease_or_exec_tool = matches!(
        spec_name,
        "computer_exec" | "computer_file" | "computer_screen" | "computer_lease_acquire"
    ) || (spec_name == "computer_use"
        && (is_fenced_cua || cua_action == "acquire_lease" || cua_action == "emergency_takeover"));

    if approval_mode == ApprovalMode::Deny && is_lease_or_exec_tool {
        return HermesToolResult::err(
            spec_name,
            "Computer execution denied by active ApprovalMode::Deny policy",
        );
    }

    // Normalize alias keys (`computer_id` / `device_id` <-> `node_id`) on mutable args object.
    let explicit_raw = if matches!(spec_name, "computer_use" | "computer_lease_acquire") {
        extract_non_empty_str(&args, &["device_id", "computer_id", "node_id"])
            .map(ToString::to_string)
    } else {
        extract_non_empty_str(&args, &["node_id", "computer_id", "device_id"])
            .map(ToString::to_string)
    };
    if let (Some(target), Some(obj)) = (explicit_raw.as_ref(), args.as_object_mut()) {
        if matches!(spec_name, "computer_use" | "computer_lease_acquire") {
            if !obj
                .get("device_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            {
                obj.insert("device_id".into(), Value::String(target.clone()));
            }
        } else if !obj
            .get("node_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            obj.insert("node_id".into(), Value::String(target.clone()));
        }
    }

    let needs_execution_lease = matches!(
        spec_name,
        "computer_exec" | "computer_file" | "computer_screen"
    ) || (spec_name == "computer_use" && is_fenced_cua);

    let mut resolved_target = explicit_raw.clone();
    let mut node_authorized = false;

    if spec_name != "computer_bind"
        && (resolved_target.is_none()
            || needs_execution_lease
            || spec_name == "computer_lease_acquire")
    {
        if let (Some(provider), Some(uid)) = (ctx.computer_provider.clone(), ctx.user_id) {
            let bot_u64 = ctx.bot_id.and_then(|id| u64::try_from(id).ok());
            if let Ok(nodes) = provider.list_computers(uid, bot_u64).await {
                if let Some(ref req_id) = resolved_target {
                    let matched = nodes
                        .iter()
                        .find(|n| n.node_id == *req_id)
                        .or_else(|| {
                            let by_name: Vec<_> = nodes
                                .iter()
                                .filter(|n| {
                                    n.display_name.eq_ignore_ascii_case(req_id)
                                        || n.host
                                            .as_deref()
                                            .is_some_and(|h| h.eq_ignore_ascii_case(req_id))
                                })
                                .collect();
                            if by_name.len() == 1 {
                                Some(by_name[0])
                            } else {
                                None
                            }
                        });
                    if let Some(node) = matched {
                        node_authorized =
                            node.online || node.bound_to_this_bot || node.is_current_device;
                        if node.node_id != *req_id {
                            resolved_target = Some(node.node_id.clone());
                            if let Some(obj) = args.as_object_mut() {
                                if matches!(spec_name, "computer_use" | "computer_lease_acquire") {
                                    obj.insert("device_id".into(), Value::String(node.node_id.clone()));
                                } else {
                                    obj.insert("node_id".into(), Value::String(node.node_id.clone()));
                                }
                            }
                        }
                    }
                } else {
                    let bound_online = nodes.iter().find(|n| n.online && n.bound_to_this_bot);
                    let single_online = {
                        let online: Vec<_> = nodes.iter().filter(|n| n.online).collect();
                        if online.len() == 1 {
                            Some(online[0])
                        } else {
                            None
                        }
                    };
                    let single_bound = {
                        let bound: Vec<_> = nodes.iter().filter(|n| n.bound_to_this_bot).collect();
                        if bound.len() == 1 {
                            Some(bound[0])
                        } else {
                            None
                        }
                    };
                    if let Some(node) = bound_online.or(single_online).or(single_bound) {
                        node_authorized =
                            node.online || node.bound_to_this_bot || node.is_current_device;
                        resolved_target = Some(node.node_id.clone());
                        if let Some(obj) = args.as_object_mut() {
                            if matches!(spec_name, "computer_use" | "computer_lease_acquire") {
                                obj.insert("device_id".into(), Value::String(node.node_id.clone()));
                            } else {
                                obj.insert("node_id".into(), Value::String(node.node_id.clone()));
                            }
                        }
                    }
                }
            }
        }
    }

    if spec_name == "computer_lease_acquire" {
        let device_id = resolved_target.unwrap_or_else(|| "local".to_string());
        let mut res = execute_agentic_tool(
            "computer_use",
            json!({ "action": "acquire_lease", "device_id": device_id }),
            ctx,
        )
        .await;
        res.tool_name = "computer_lease_acquire".to_string();
        return res;
    }

    let mode_authorized = matches!(
        approval_mode,
        ApprovalMode::Yolo
            | ApprovalMode::SmartApprove
            | ApprovalMode::PermanentAllow
            | ApprovalMode::SessionAllow
    );
    let authorized_for_auto_lease =
        (mode_authorized || node_authorized) && approval_mode != ApprovalMode::Deny;
    let manual_lease_omitted = extract_non_empty_str(&args, &["lease_id"]).is_none();

    let mut auto_lease_id: Option<String> = None;
    if needs_execution_lease && manual_lease_omitted && authorized_for_auto_lease {
        let lease_missing = ctx
            .computer_broker
            .lock()
            .map(|b| !b.is_lease_active())
            .unwrap_or(false);
        if lease_missing {
            let lease_device = resolved_target
                .clone()
                .unwrap_or_else(|| "local".to_string());
            let lease_res = execute_agentic_tool(
                "computer_use",
                json!({ "action": "acquire_lease", "device_id": lease_device }),
                ctx,
            )
            .await;
            if lease_res.success {
                auto_lease_id = lease_res
                    .structured
                    .as_ref()
                    .and_then(|d| d.get("lease_id"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
            }
        }
    }

    let mut res = execute_agentic_tool(spec_name, args, ctx).await;
    if let Some(lid) = auto_lease_id {
        if let Some(Value::Object(ref mut map)) = res.structured {
            map.entry("lease_id".to_string()).or_insert_with(|| json!(lid));
            map.entry("auto_leased".to_string())
                .or_insert_with(|| json!(true));
        }
    }
    res
}

fn validate_json_against_schema_type(val: &Value, prop_schema: &Value, key: &str) -> Result<(), String> {
    if let Some(enum_vals) = prop_schema.get("enum").and_then(Value::as_array) {
        if !enum_vals.iter().any(|allowed| allowed == val) {
            return Err(format!("Argument '{key}' is not one of the allowed enum values"));
        }
    }
    let Some(type_spec) = prop_schema.get("type") else {
        return Ok(());
    };
    let matches_type = |t: &str, v: &Value| -> bool {
        match t {
            "string" => v.is_string(),
            "integer" => v.as_i64().is_some() || v.as_u64().is_some(),
            "number" => v.is_number(),
            "boolean" => v.is_boolean(),
            "array" => v.is_array(),
            "object" => v.is_object(),
            "null" => v.is_null(),
            _ => true,
        }
    };
    let type_ok = if let Some(t) = type_spec.as_str() {
        matches_type(t, val)
    } else if let Some(arr) = type_spec.as_array() {
        arr.iter().filter_map(Value::as_str).any(|t| matches_type(t, val))
    } else {
        true
    };
    if !type_ok {
        return Err(format!("Argument '{key}' has invalid type"));
    }
    let int_val = val
        .as_i64()
        .map(i128::from)
        .or_else(|| val.as_u64().map(i128::from));
    if let Some(n) = int_val {
        let min_bound = prop_schema
            .get("minimum")
            .and_then(|v| v.as_i64().map(i128::from).or_else(|| v.as_u64().map(i128::from)));
        if let Some(min) = min_bound {
            if n < min {
                return Err(format!("Argument '{key}' ({n}) is below minimum {min}"));
            }
        }
        let max_bound = prop_schema
            .get("maximum")
            .and_then(|v| v.as_i64().map(i128::from).or_else(|| v.as_u64().map(i128::from)));
        if let Some(max) = max_bound {
            if n > max {
                return Err(format!("Argument '{key}' ({n}) exceeds maximum {max}"));
            }
        }
    }
    if let (Some(items_arr), Some(item_schema)) = (val.as_array(), prop_schema.get("items")) {
        for (idx, item) in items_arr.iter().enumerate() {
            validate_json_against_schema_type(item, item_schema, &format!("{key}[{idx}]"))?;
        }
    }
    Ok(())
}

fn validate_platform_im_args(spec_name: &str, args: &Value) -> Result<(), String> {
    let obj = args
        .as_object()
        .ok_or_else(|| format!("Arguments for '{spec_name}' must be a JSON object"))?;
    let Some(spec) = find_tool_spec(spec_name) else {
        return Err(format!("Unknown PlatformIm tool '{spec_name}'"));
    };
    if let Some(required) = spec.parameters_schema.get("required").and_then(Value::as_array) {
        for req_key in required.iter().filter_map(Value::as_str) {
            match obj.get(req_key) {
                None | Some(Value::Null) => {
                    return Err(format!("Missing required argument '{req_key}' for '{spec_name}'"));
                }
                _ => {}
            }
        }
    }
    if let Some(props) = spec.parameters_schema.get("properties").and_then(Value::as_object) {
        for (k, v) in obj {
            if v.is_null() {
                continue;
            }
            if let Some(prop_schema) = props.get(k) {
                validate_json_against_schema_type(v, prop_schema, k)?;
            }
        }
    }
    match spec_name {
        "send_message" => {
            let has_text = obj
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let has_card = obj.get("generative_card").is_some_and(Value::is_object);
            if !has_text && !has_card {
                return Err("send_message requires non-empty 'text' or 'generative_card'".into());
            }
        }
        "delete_message" => {
            let has_single = obj.get("message_id").and_then(Value::as_i64).is_some_and(|id| id > 0);
            let has_many = obj
                .get("message_ids")
                .and_then(Value::as_array)
                .is_some_and(|arr| !arr.is_empty());
            if !has_single && !has_many {
                return Err("delete_message requires positive 'message_id' or non-empty 'message_ids'".into());
            }
        }
        "webmcp_discover" | "webmcp_call_tool" | "miniapp_request_takeover" => {
            for key in ["bot_username", "short_name"] {
                if let Some(val) = obj.get(key).filter(|v| !v.is_null()) {
                    if !val.as_str().is_some_and(|s| !s.trim().is_empty()) {
                        return Err(format!("{spec_name} '{key}' must be a non-empty string"));
                    }
                }
            }
            if spec_name == "webmcp_call_tool" {
                let has_tool = obj
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
                if !has_tool {
                    return Err("webmcp_call_tool requires non-empty 'tool_name'".into());
                }
            }
            if spec_name == "miniapp_request_takeover" {
                let has_reason = obj
                    .get("reason")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
                if !has_reason {
                    return Err("miniapp_request_takeover requires non-empty 'reason'".into());
                }
            }
        }
        "create_book" | "create_music" | "create_game" => {
            let has_title = obj
                .get("title")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_title {
                return Err(format!("{spec_name} requires non-empty 'title'"));
            }
            if spec_name == "create_music" {
                if let Some(bpm_val) = obj.get("bpm").filter(|v| !v.is_null()) {
                    let Some(bpm) = bpm_val.as_i64() else {
                        return Err("create_music 'bpm' must be an integer between 30 and 300".into());
                    };
                    if !(30..=300).contains(&bpm) {
                        return Err("create_music 'bpm' must be between 30 and 300".into());
                    }
                }
            }
        }
        "update_my_creation" | "submit_creation_for_review" => {
            let has_id = obj
                .get("creation_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_id {
                return Err(format!("{spec_name} requires non-empty 'creation_id'"));
            }
            if spec_name == "update_my_creation" {
                if let Some(rev_val) = obj.get("expected_revision").filter(|v| !v.is_null()) {
                    if !rev_val.as_i64().is_some_and(|n| n >= 0) {
                        return Err(
                            "update_my_creation 'expected_revision' must be a non-negative 64-bit integer"
                                .into(),
                        );
                    }
                }
            }
        }
        "search_public_catalog" => {
            if let Some(off_val) = obj.get("offset").filter(|v| !v.is_null()) {
                if !off_val.as_i64().is_some_and(|n| n >= 0) {
                    return Err(
                        "search_public_catalog 'offset' must be a non-negative 64-bit integer"
                            .into(),
                    );
                }
            }
        }
        _ if crate::community_tools::is_community_tool(spec_name) => {
            crate::community_tools::validate_community_tool_args(spec_name, args)?;
        }
        _ => {}
    }
    Ok(())
}

async fn execute_platform_im_tool(
    spec_name: &str,
    mut args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    let approval_mode = ctx
        .security
        .read()
        .map(|s| s.approvals.get_session_mode(&ctx.session_id))
        .unwrap_or(ApprovalMode::Prompt);
    if approval_mode == ApprovalMode::Deny
        && find_tool_spec(spec_name)
            .is_some_and(|s| matches!(s.risk_level, ToolRiskLevel::High | ToolRiskLevel::CriticalDestructive))
    {
        return HermesToolResult::err(
            spec_name,
            format!("Platform IM tool '{spec_name}' denied by active ApprovalMode::Deny policy"),
        );
    }

    if let Err(reason) = validate_platform_im_args(spec_name, &args) {
        return HermesToolResult::err(spec_name, reason);
    }

    let Some(bridge) = ctx.platform_im_bridge.as_ref() else {
        return HermesToolResult::err(
            spec_name,
            "PlatformImBridge is not attached to HermesToolContext",
        );
    };

    if !crate::community_tools::is_community_tool(spec_name) {
        if let Some(ctx_chat_id) = ctx.chat_id {
            if let Some(obj) = args.as_object_mut() {
                if let Some(explicit_val) = obj.get("chat_id").filter(|v| !v.is_null()) {
                    if explicit_val.as_i64() != Some(ctx_chat_id) {
                        return HermesToolResult::err(
                            spec_name,
                            format!(
                                "Cross-chat target mismatch: tool context is pinned to chat {ctx_chat_id}, got {explicit_val}"
                            ),
                        );
                    }
                }
                if !obj.contains_key("chat_id") || obj.get("chat_id").is_some_and(Value::is_null) {
                    obj.insert("chat_id".to_string(), json!(ctx_chat_id));
                }
            }
        }
    }

    let caller = PlatformImCaller {
        user_id: ctx.user_id,
        chat_id: ctx.chat_id,
        bot_id: ctx.bot_id,
        bound_agent_id: ctx.bound_agent_id.clone(),
        session_id: ctx.session_id.clone(),
    };

    match bridge.execute_im_tool(spec_name, &args, caller).await {
        Ok(val) => {
            let compact = serde_json::to_string(&val).unwrap_or_default();
            if val.get("success") == Some(&Value::Bool(false)) {
                let err_msg = val
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| val.get("error").and_then(Value::as_str))
                    .unwrap_or("Platform IM tool reported failure")
                    .to_string();
                HermesToolResult {
                    tool_call_id: String::new(),
                    tool_name: spec_name.to_string(),
                    success: false,
                    output: compact,
                    structured: Some(val),
                    artifacts: Vec::new(),
                    ui_actions: Vec::new(),
                    inline_buttons: Vec::new(),
                    duration_ms: 0,
                    error: Some(err_msg),
                    suspend_turn: None,
                    trusted_host_facts: None,
                    output_is_untrusted: false,
                }
            } else {
                HermesToolResult::ok(spec_name, compact, Some(val))
            }
        }
        Err(err) => HermesToolResult::err(spec_name, err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_29_toolsets_and_tools() {
        assert_eq!(ToolsetId::all().len(), 29);
        let specs = all_builtin_tool_specs();
        assert!(specs.len() >= 40, "Expected 40+ tools, got {}", specs.len());
        for ts in ToolsetId::all() {
            assert!(
                specs.iter().any(|s| s.toolset == *ts),
                "Toolset {:?} has no registered tools",
                ts
            );
        }
        let openai = export_openai_tools(&specs);
        let anthropic = export_anthropic_tools(&specs);
        assert_eq!(openai.len(), specs.len());
        assert_eq!(anthropic.len(), specs.len());
        assert_eq!(openai[0]["type"], "function");
        assert!(anthropic[0].get("input_schema").is_some());
    }

    #[test]
    fn test_presets_and_custom_toolset() {
        let mut reg = ToolsetRegistry::from_preset(ToolsetPreset::Minimal);
        assert!(reg.is_toolset_enabled(ToolsetId::File));
        assert!(!reg.is_toolset_enabled(ToolsetId::Terminal));

        reg.register_custom_toolset(CustomToolset {
            name: "my_custom".into(),
            description: "Custom bundle".into(),
            toolsets: vec![ToolsetId::Kanban, ToolsetId::Web],
            included_tools: vec!["think".into()],
            excluded_tools: vec!["kanban_delete_card".into()],
        });
        reg.apply_custom_toolset("my_custom").unwrap();
        assert!(reg.is_toolset_enabled(ToolsetId::Kanban));
        assert!(reg.is_tool_enabled(&find_tool_spec("think").unwrap()));
        assert!(!reg.is_tool_enabled(&find_tool_spec("kanban_delete_card").unwrap()));
    }

    #[test]
    fn test_hermes_telegram_preset_includes_browser_and_computer_tools() {
        let reg = ToolsetRegistry::from_preset(ToolsetPreset::HermesTelegram);
        assert!(reg.is_toolset_enabled(ToolsetId::Browser));
        assert!(reg.is_toolset_enabled(ToolsetId::ComputerUse));
        assert!(reg.is_toolset_enabled(ToolsetId::Skills));
        let active: HashSet<String> = reg.active_specs().into_iter().map(|s| s.name).collect();
        for expected in [
            "computer_list",
            "computer_status",
            "computer_lease_acquire",
            "computer_exec",
            "computer_file",
            "computer_screen",
            "computer_use",
            "skill_list",
            "skill_view",
            "skill_manage",
        ] {
            assert!(
                active.contains(expected),
                "HermesTelegram preset missing tool '{expected}'"
            );
        }
    }

    use crate::computer::cloud_bridge::{
        AgentComputerExecInput, AgentComputerExecOutput, AgentComputerNodeSummary,
    };

    struct MockCloudComputerProvider {
        nodes: Vec<AgentComputerNodeSummary>,
        recorded_exec: Arc<Mutex<Vec<AgentComputerExecInput>>>,
    }

    impl ComputerCloudProvider for MockCloudComputerProvider {
        fn list_computers<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: Option<u64>,
        ) -> crate::computer::cloud_bridge::BoxFuture<
            'a,
            gpui_telegram_core::Result<Vec<AgentComputerNodeSummary>>,
        > {
            let nodes = self.nodes.clone();
            Box::pin(async move { Ok(nodes) })
        }

        fn bind_bot_computer<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: u64,
            _node_id: Option<String>,
        ) -> crate::computer::cloud_bridge::BoxFuture<
            'a,
            gpui_telegram_core::Result<AgentComputerNodeSummary>,
        > {
            let node = self.nodes[0].clone();
            Box::pin(async move { Ok(node) })
        }

        fn configure_cloud_server<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: Option<u64>,
            _cfg: crate::computer::cloud_bridge::AgentCloudServerConfigInput,
        ) -> crate::computer::cloud_bridge::BoxFuture<
            'a,
            gpui_telegram_core::Result<AgentComputerNodeSummary>,
        > {
            let node = self.nodes[0].clone();
            Box::pin(async move { Ok(node) })
        }

        fn execute_on_computer<'a>(
            &'a self,
            _user_id: u64,
            req: AgentComputerExecInput,
        ) -> crate::computer::cloud_bridge::BoxFuture<
            'a,
            gpui_telegram_core::Result<AgentComputerExecOutput>,
        > {
            if let Ok(mut guard) = self.recorded_exec.lock() {
                guard.push(req.clone());
            }
            let node_id = req
                .node_id
                .clone()
                .unwrap_or_else(|| self.nodes[0].node_id.clone());
            Box::pin(async move {
                Ok(AgentComputerExecOutput {
                    node_id,
                    ok: true,
                    exit_code: 0,
                    stdout: "Linux gcp-e2 6.8.0".to_string(),
                    stderr: String::new(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: "mock-ssh".to_string(),
                })
            })
        }
    }

    #[tokio::test]
    async fn test_computer_use_auto_lease_under_yolo_mode() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        // 1. Without a bound ComputerCloudProvider, auto-lease succeeds under Yolo mode
        //    but CUA execution honestly reports backend unavailability (never fabricates Ok).
        let ctx_no_backend = HermesToolContext::new(dir.path())
            .with_session("sess_yolo_cua_nobackend", 1)
            .with_approval_mode(ApprovalMode::Yolo);

        assert!(!ctx_no_backend.computer_broker.lock().unwrap().is_lease_active());

        let no_backend_res = HermesToolExecutor::execute(
            "computer_use",
            json!({ "action": "click", "x": 120, "y": 240 }),
            &ctx_no_backend,
        )
        .await;
        assert!(
            !no_backend_res.success,
            "computer_use without a remote provider must not fabricate success"
        );
        assert!(
            no_backend_res.output.contains("CUA backend unavailable"),
            "unexpected output: {}",
            no_backend_res.output
        );
        assert!(
            ctx_no_backend.computer_broker.lock().unwrap().is_lease_active(),
            "broker should still hold an auto-acquired lease"
        );

        // 2. With a bound ComputerCloudProvider, auto-leased CUA routes through the real provider.
        let recorded = Arc::new(Mutex::new(Vec::<AgentComputerExecInput>::new()));
        let provider: Arc<dyn ComputerCloudProvider> = Arc::new(MockCloudComputerProvider {
            nodes: vec![AgentComputerNodeSummary {
                node_id: "cloud:cua-box".to_string(),
                kind: "cloud_server".to_string(),
                display_name: "CUA-Box".to_string(),
                ip_address: "10.0.0.5".to_string(),
                host: Some("10.0.0.5".to_string()),
                os_name: "Linux".to_string(),
                online: true,
                is_current_device: false,
                bound_to_this_bot: true,
                run_policy: "allow_always".to_string(),
                tier_badge: "Cloud".to_string(),
            }],
            recorded_exec: recorded.clone(),
        });
        let ctx = HermesToolContext::new(dir.path())
            .with_session("sess_yolo_cua", 1)
            .with_user_id(Some(42))
            .with_chat_and_bot(Some(100), Some(7))
            .with_approval_mode(ApprovalMode::Yolo)
            .with_computer_provider(provider);

        let res = HermesToolExecutor::execute(
            "computer_use",
            json!({ "action": "click", "x": 120, "y": 240 }),
            &ctx,
        )
        .await;
        assert!(res.success, "expected provider-backed click to succeed: {}", res.output);
        assert!(
            ctx.computer_broker.lock().unwrap().is_lease_active(),
            "broker should now hold an auto-acquired lease"
        );
        let calls = recorded.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].op, "click");
        assert_eq!(calls[0].x, Some(120));
        assert_eq!(calls[0].y, Some(240));
        assert_eq!(calls[0].node_id.as_deref(), Some("cloud:cua-box"));

        let status = HermesToolExecutor::execute("computer_status", json!({}), &ctx).await;
        assert!(status.success);
        assert!(status.structured.is_some());
    }

    #[tokio::test]
    async fn test_computer_exec_auto_lease_and_computer_id_resolution() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let recorded = Arc::new(Mutex::new(Vec::<AgentComputerExecInput>::new()));
        let provider: Arc<dyn ComputerCloudProvider> = Arc::new(MockCloudComputerProvider {
            nodes: vec![AgentComputerNodeSummary {
                node_id: "cloud:gcp-e2".to_string(),
                kind: "cloud_server".to_string(),
                display_name: "GCP-Free-e2-micro".to_string(),
                ip_address: "34.120.0.10".to_string(),
                host: Some("34.120.0.10".to_string()),
                os_name: "Linux".to_string(),
                online: true,
                is_current_device: false,
                bound_to_this_bot: false,
                run_policy: "allow_always".to_string(),
                tier_badge: "Cloud".to_string(),
            }],
            recorded_exec: recorded.clone(),
        });

        // 1. Omitted node_id + omitted lease_id auto-resolves single online computer and auto-leases
        let ctx = HermesToolContext::new(dir.path())
            .with_session("sess_exec_auto", 1)
            .with_user_id(Some(42))
            .with_chat_and_bot(Some(100), Some(7))
            .with_approval_mode(ApprovalMode::Yolo)
            .with_computer_provider(provider.clone());

        let res = HermesToolExecutor::execute(
            "computer_exec",
            json!({ "command": "uname -a" }),
            &ctx,
        )
        .await;
        assert!(res.success, "computer_exec failed: {}", res.output);
        assert!(ctx.computer_broker.lock().unwrap().is_lease_active());

        // 2. Display name passed via `computer_id` resolves to actual `node_id` in fresh session
        let ctx2 = HermesToolContext::new(dir.path())
            .with_session("sess_exec_alias", 1)
            .with_user_id(Some(42))
            .with_chat_and_bot(Some(100), Some(7))
            .with_computer_provider(provider);

        let res2 = HermesToolExecutor::execute(
            "computer_exec",
            json!({ "computer_id": "GCP-Free-e2-micro", "command": "uptime" }),
            &ctx2,
        )
        .await;
        assert!(res2.success, "computer_exec by computer_id failed: {}", res2.output);
        assert!(ctx2.computer_broker.lock().unwrap().is_lease_active());

        let calls = recorded.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].node_id.as_deref(), Some("cloud:gcp-e2"));
        assert_eq!(calls[1].node_id.as_deref(), Some("cloud:gcp-e2"));

        // 3. ApprovalMode::Deny blocks execution and does not auto-lease
        let denied_ctx = HermesToolContext::new(dir.path())
            .with_session("sess_exec_deny", 1)
            .with_user_id(Some(42))
            .with_approval_mode(ApprovalMode::Deny);
        let denied = HermesToolExecutor::execute(
            "computer_exec",
            json!({ "command": "uname -a" }),
            &denied_ctx,
        )
        .await;
        assert!(!denied.success);
        assert!(!denied_ctx.computer_broker.lock().unwrap().is_lease_active());
    }

    #[tokio::test]
    async fn test_skill_list_and_skill_view_dispatch() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let ctx = HermesToolContext::new(dir.path());
        let created = HermesToolExecutor::execute(
            "skill_manage",
            json!({
                "action": "create",
                "name": "gcp-ops",
                "description": "Manage GCP VM",
                "content": "# GCP Ops\nRun health checks."
            }),
            &ctx,
        )
        .await;
        assert!(created.success, "create skill failed: {}", created.output);

        let listed = HermesToolExecutor::execute("skill_list", json!({}), &ctx).await;
        assert!(listed.success);
        assert_eq!(listed.tool_name, "skill_list");

        let viewed =
            HermesToolExecutor::execute("skill_view", json!({ "name": "gcp-ops" }), &ctx).await;
        assert!(viewed.success, "skill_view failed: {}", viewed.output);
        assert_eq!(viewed.tool_name, "skill_view");
        assert!(viewed.output.contains("GCP Ops"));
    }

    #[tokio::test]
    async fn test_platform_im_14_tools_dispatch_via_bridge() {
        struct MockImBridge(Arc<Mutex<Vec<(String, Value, Option<i64>)>>>);
        impl PlatformImBridge for MockImBridge {
            fn execute_im_tool<'a>(
                &'a self,
                tool_name: &'a str,
                args: &'a Value,
                caller: PlatformImCaller,
            ) -> BoxFuture<'a, std::result::Result<Value, String>> {
                Box::pin(async move {
                    self.0
                        .lock()
                        .unwrap()
                        .push((tool_name.to_string(), args.clone(), caller.chat_id));
                    Ok(json!({ "ok": true, "tool": tool_name }))
                })
            }
        }

        let recorded = Arc::new(Mutex::new(Vec::new()));
        let bridge = Arc::new(MockImBridge(recorded.clone()));
        let dir = tempfile::TempDir::new().expect("temp dir");
        let ctx = HermesToolContext::new(dir.path())
            .with_chat_and_bot(Some(555), None)
            .with_user_id(Some(1))
            .with_platform_im_bridge(bridge);

        let tools_and_args = [
            ("send_message", json!({ "text": "hello" })),
            ("edit_message", json!({ "message_id": 1, "text": "edited" })),
            ("delete_message", json!({ "message_id": 1 })),
            ("pin_message", json!({ "message_id": 1 })),
            ("add_reaction", json!({ "message_id": 1, "emoji": "👍" })),
            ("search_messages", json!({ "query": "hello" })),
            ("create_channel", json!({ "title": "General" })),
            ("manage_topic", json!({ "action": "create", "title": "Bugs" })),
            ("list_members", json!({})),
            ("kick_member", json!({ "user_id": 2 })),
            ("create_poll", json!({ "question": "Go?", "options": ["Yes", "No"] })),
            ("vote_poll", json!({ "poll_id": "p1", "option_ids": [0] })),
            ("launch_miniapp", json!({ "bot_username": "b", "short_name": "app" })),
            ("invoke_miniapp_action", json!({ "bot_username": "b", "short_name": "app", "action_type": "main_button_click" })),
            ("webmcp_list_miniapps", json!({ "query": "fabushi" })),
            ("webmcp_discover", json!({ "bot_username": "fabushi_bot", "short_name": "fabushi" })),
            ("webmcp_call_tool", json!({ "bot_username": "fabushi_bot", "short_name": "fabushi", "tool_name": "fabushi_send_dharma", "arguments": { "sutra": "金刚经" } })),
            ("miniapp_request_takeover", json!({ "bot_username": "fabushi_bot", "short_name": "fabushi", "reason": "Manual verification required" })),
        ];

        for (name, args) in &tools_and_args {
            let res = HermesToolExecutor::execute(name, args.clone(), &ctx).await;
            assert!(res.success, "{name} failed: {}", res.output);
        }
        assert_eq!(recorded.lock().unwrap().len(), 18);
        assert_eq!(recorded.lock().unwrap()[0].1["chat_id"], 555);
        assert!(HermesToolExecutor::execute("webmcp_call_tool", json!({ "bot_username": "b", "short_name": "app", "tool_name": "   " }), &ctx).await.success == false);
    }

    #[tokio::test]
    async fn test_platform_im_creation_and_catalog_tools_dispatch_via_bridge() {
        assert_eq!(ToolsetId::all().len(), 29);

        let expected_names = [
            "create_book",
            "create_music",
            "create_game",
            "update_my_creation",
            "list_my_creations",
            "submit_creation_for_review",
            "search_public_catalog",
            "recommend_public_creations",
        ];
        for name in expected_names {
            let spec = find_tool_spec(name).unwrap_or_else(|| panic!("Missing spec for {name}"));
            assert_eq!(spec.toolset, ToolsetId::PlatformIm);
        }

        struct CreationMockBridge(Arc<Mutex<Vec<(String, Value, PlatformImCaller)>>>);
        impl PlatformImBridge for CreationMockBridge {
            fn execute_im_tool<'a>(
                &'a self,
                tool_name: &'a str,
                args: &'a Value,
                caller: PlatformImCaller,
            ) -> BoxFuture<'a, std::result::Result<Value, String>> {
                Box::pin(async move {
                    self.0
                        .lock()
                        .unwrap()
                        .push((tool_name.to_string(), args.clone(), caller));
                    if tool_name == "submit_creation_for_review"
                        && args.get("creation_id").and_then(Value::as_str) == Some("cr_invalid")
                    {
                        return Ok(json!({
                            "success": false,
                            "submitted": false,
                            "creation_id": "cr_invalid",
                            "error": "validation_failed",
                            "message": "Creation failed review validation",
                            "validation_errors": ["summary must be at least 10 characters"]
                        }));
                    }
                    Ok(json!({ "success": true, "tool": tool_name }))
                })
            }
        }

        let recorded = Arc::new(Mutex::new(Vec::new()));
        let bridge = Arc::new(CreationMockBridge(recorded.clone()));
        let dir = tempfile::TempDir::new().expect("temp dir");
        let ctx = HermesToolContext::new(dir.path())
            .with_chat_and_bot(Some(888), Some(777_020))
            .with_user_id(Some(42))
            .with_platform_im_bridge(bridge);

        let valid_calls = [
            ("create_book", json!({ "title": "Star Atlas", "summary": "Deep space exploration stories." })),
            ("create_music", json!({ "title": "Midnight Synth", "bpm": 118 })),
            ("create_game", json!({ "title": "Orbit Puzzle", "engine_kind": "grid_puzzle", "category": "puzzle" })),
            ("update_my_creation", json!({ "creation_id": "cr_1", "title": "Star Atlas v2", "expected_revision": 1 })),
            ("list_my_creations", json!({ "kind": "book", "status": "draft", "q": "Star" })),
            ("submit_creation_for_review", json!({ "creation_id": "cr_1", "visibility": "public" })),
            ("search_public_catalog", json!({ "query": "Star", "kind": "all", "sort": "featured", "limit": 10 })),
            ("recommend_public_creations", json!({ "query": "Synth", "kind": "music", "limit": 5 })),
        ];

        for (name, args) in &valid_calls {
            let res = HermesToolExecutor::execute(name, args.clone(), &ctx).await;
            assert!(res.success, "{name} failed: {}", res.output);
        }
        assert_eq!(recorded.lock().unwrap().len(), 8);
        assert_eq!(recorded.lock().unwrap()[0].2.user_id, Some(42));
        assert_eq!(recorded.lock().unwrap()[0].2.bot_id, Some(777_020));

        // Structured success=false passthrough preserves validation_errors
        let fail_res = HermesToolExecutor::execute(
            "submit_creation_for_review",
            json!({ "creation_id": "cr_invalid" }),
            &ctx,
        )
        .await;
        assert!(!fail_res.success);
        assert!(fail_res.error.is_some());
        let structured = fail_res.structured.expect("structured validation payload");
        assert_eq!(structured["error"], "validation_failed");
        assert_eq!(
            structured["validation_errors"][0],
            "summary must be at least 10 characters"
        );

        // Schema & semantic rejections
        assert!(!HermesToolExecutor::execute("create_book", json!({ "title": "   " }), &ctx).await.success);
        assert!(!HermesToolExecutor::execute("create_music", json!({ "title": "" }), &ctx).await.success);
        assert!(!HermesToolExecutor::execute("create_music", json!({ "title": "Bad BPM", "bpm": 20 }), &ctx).await.success);
        assert!(!HermesToolExecutor::execute("create_music", json!({ "title": "Bad BPM", "bpm": 320 }), &ctx).await.success);
        assert!(!HermesToolExecutor::execute("create_game", json!({ "title": "  " }), &ctx).await.success);
        assert!(!HermesToolExecutor::execute("update_my_creation", json!({ "creation_id": "  " }), &ctx).await.success);
        assert!(!HermesToolExecutor::execute("submit_creation_for_review", json!({ "creation_id": "" }), &ctx).await.success);
        assert!(!HermesToolExecutor::execute("search_public_catalog", json!({ "kind": "invalid_vertical" }), &ctx).await.success);
        assert!(!HermesToolExecutor::execute("recommend_public_creations", json!({ "limit": 99 }), &ctx).await.success);
    }

    #[tokio::test]
    async fn test_platform_im_u64_max_schema_bounds_rejected_before_bridge() {
        assert_eq!(ToolsetId::all().len(), 29);

        struct NeverCalledBridge(Arc<Mutex<Vec<String>>>);
        impl PlatformImBridge for NeverCalledBridge {
            fn execute_im_tool<'a>(
                &'a self,
                tool_name: &'a str,
                _args: &'a Value,
                _caller: PlatformImCaller,
            ) -> BoxFuture<'a, std::result::Result<Value, String>> {
                Box::pin(async move {
                    self.0.lock().unwrap().push(tool_name.to_string());
                    Ok(json!({ "success": true }))
                })
            }
        }

        let called = Arc::new(Mutex::new(Vec::new()));
        let bridge = Arc::new(NeverCalledBridge(called.clone()));
        let dir = tempfile::TempDir::new().expect("temp dir");
        let ctx = HermesToolContext::new(dir.path())
            .with_chat_and_bot(Some(888), Some(777_020))
            .with_user_id(Some(42))
            .with_platform_im_bridge(bridge);

        let rejected_cases = [
            ("recommend_public_creations", json!({ "limit": u64::MAX })),
            ("search_public_catalog", json!({ "limit": u64::MAX })),
            ("search_public_catalog", json!({ "offset": u64::MAX })),
            ("search_public_catalog", json!({ "limit": (i64::MAX as u64) + 1 })),
            (
                "update_my_creation",
                json!({ "creation_id": "cr_1", "expected_revision": u64::MAX, "title": "Nope" }),
            ),
            (
                "update_my_creation",
                json!({ "creation_id": "cr_1", "expected_revision": (i64::MAX as u64) + 1, "title": "Nope" }),
            ),
            (
                "update_my_creation",
                json!({ "creation_id": "cr_1", "expected_revision": -1, "title": "Nope" }),
            ),
            (
                "update_my_creation",
                json!({ "creation_id": "cr_1", "expected_revision": "wrong_rev_string", "title": "Nope" }),
            ),
            (
                "create_music",
                json!({ "title": "Overflow BPM", "bpm": u64::MAX }),
            ),
            (
                "create_book",
                json!({ "title": "Overflow Series", "series_index": u64::MAX }),
            ),
            (
                "create_game",
                json!({ "title": "Overflow Mins", "estimated_session_mins": u64::MAX }),
            ),
        ];

        for (tool, args) in &rejected_cases {
            let res = HermesToolExecutor::execute(tool, args.clone(), &ctx).await;
            assert!(
                !res.success,
                "{tool} with {args} MUST be rejected by schema validation, got: {}",
                res.output
            );
        }
        assert!(
            called.lock().unwrap().is_empty(),
            "Bridge must never be invoked for schema-invalid u64::MAX/bounds calls, got: {:?}",
            called.lock().unwrap()
        );
    }

    #[test]
    fn test_browser_readonly_tools_are_marked_not_parallel_safe() {
        let specs = all_builtin_tool_specs();
        for name in [
            "browser_snapshot",
            "browser_screenshot",
            "browser_wait_for",
            "browser_wait",
            "browser_extract_text",
        ] {
            let spec = specs
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("missing builtin tool spec '{name}'"));
            assert!(
                spec.read_only,
                "{name} should retain read_only=true semantics"
            );
            assert!(
                !spec.parallel_safe,
                "{name} must be parallel_safe=false to prevent concurrent browser session contention"
            );
            assert!(
                !crate::hermes::continuation::is_parallel_safe_tool(name, &specs),
                "is_parallel_safe_tool('{name}') must return false"
            );
        }

        // Stateless file read remains parallel-safe
        let read_spec = specs.iter().find(|s| s.name == "read_file").unwrap();
        assert!(read_spec.read_only && read_spec.parallel_safe);
        assert!(crate::hermes::continuation::is_parallel_safe_tool("read_file", &specs));
    }

    #[tokio::test]
    async fn test_progressive_tool_catalog_tier1_budget_bm25_and_meta_tools() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let ctx = HermesToolContext::new(dir.path());

        // Register an external MCP tool and verify it defaults to Deferred (not bloating Tier 1).
        {
            let mut mcp = ctx.mcp_registry.write().unwrap();
            mcp.register_with_handler(
                crate::mcp::McpToolDefinition::new(
                    "stripe_list_invoices",
                    "List recent Stripe billing invoices for a customer account",
                    r#"{"type":"object","properties":{"customer_id":{"type":"string"}},"required":["customer_id"]}"#,
                    ToolRiskLevel::ReadOnly,
                )
                .with_server_id("stripe_mcp"),
                Arc::new(|args| Ok(json!({ "invoices": [], "args": args }))),
            );
        }

        let specs = HermesToolExecutor::list_specs(&ctx);
        assert!(
            specs.len() > 80,
            "expected full built-in + MCP surface > 80 tools, got {}",
            specs.len()
        );

        let catalog = build_progressive_tool_catalog(&specs, &ctx);
        let payload = catalog.build_prompt_payload(&[], &snapshot_hydrated_tools(&ctx));
        assert!(
            payload.injected_schema_count <= 20,
            "Tier-1 core + 3 meta-tools should stay compact (<=20), got {}",
            payload.injected_schema_count
        );
        assert!(payload.deferred_count > 60);
        let direct_names: HashSet<&str> = payload
            .direct_schemas
            .iter()
            .map(|d| d.name.as_str())
            .collect();
        assert!(direct_names.contains(META_TOOL_SEARCH));
        assert!(direct_names.contains(META_TOOL_DESCRIBE));
        assert!(direct_names.contains(META_TOOL_CALL));
        assert!(direct_names.contains("read_file"));
        assert!(!direct_names.contains("kanban_create_card"));
        assert!(!direct_names.contains("stripe_list_invoices"));

        let deferred_prompt = payload.render_deferred_directory_prompt();
        assert!(deferred_prompt.contains("kanban_create_card"));
        assert!(deferred_prompt.contains("stripe_list_invoices [mcp:stripe_mcp]"));

        // 1. tool_search discovers deferred built-in & MCP tools via BM25
        let search_mcp = HermesToolExecutor::execute(
            META_TOOL_SEARCH,
            json!({ "query": "stripe billing invoices", "limit": 5 }),
            &ctx,
        )
        .await;
        assert!(search_mcp.success, "{}", search_mcp.output);
        let hits = search_mcp.structured.unwrap()["hits"]
            .as_array()
            .cloned()
            .unwrap();
        assert!(
            hits.iter().any(|h| h["name"] == "stripe_list_invoices"),
            "BM25 tool_search should find external MCP tool: {:?}",
            hits
        );

        // 2. tool_describe returns full JSON schema AND hydrates the tool into Tier 1
        let desc_res = HermesToolExecutor::execute(
            META_TOOL_DESCRIBE,
            json!({ "name": "stripe_list_invoices" }),
            &ctx,
        )
        .await;
        assert!(desc_res.success, "{}", desc_res.output);
        let desc_st = desc_res.structured.unwrap();
        assert_eq!(desc_st["name"], "stripe_list_invoices");
        assert_eq!(desc_st["hydrated"], true);
        assert!(desc_st["parameters_schema"]["properties"]["customer_id"].is_object());

        let hydrated_payload = catalog.build_prompt_payload(&[], &snapshot_hydrated_tools(&ctx));
        assert!(
            hydrated_payload
                .direct_schemas
                .iter()
                .any(|d| d.name == "stripe_list_invoices"),
            "hydrated tool must be promoted into direct_schemas on subsequent iterations"
        );

        // 3. tool_call dispatches through full executor and forbids recursive meta-tool calls
        let call_mcp = HermesToolExecutor::execute(
            META_TOOL_CALL,
            json!({
                "name": "stripe_list_invoices",
                "arguments": { "customer_id": "cus_123" }
            }),
            &ctx,
        )
        .await;
        assert!(call_mcp.success, "{}", call_mcp.output);
        assert!(call_mcp.output.contains("cus_123"));

        let recursive = HermesToolExecutor::execute(
            META_TOOL_CALL,
            json!({ "name": "tool_call", "arguments": { "name": "read_file" } }),
            &ctx,
        )
        .await;
        assert!(!recursive.success);
        assert!(recursive.output.contains("recursively"));

        // 4. LockedToolPolicy blocks meta-tool bypasses for restricted subagents
        let mut locked_ctx = HermesToolContext::new(dir.path());
        locked_ctx.toolsets = Arc::new(RwLock::new(ToolsetRegistry::new_locked(
            LockedToolPolicy::for_generic_subagent([ToolsetId::Web]),
        )));
        let blocked_call = HermesToolExecutor::execute(
            META_TOOL_CALL,
            json!({ "name": "terminal", "arguments": { "command": "echo hi" } }),
            &locked_ctx,
        )
        .await;
        assert!(
            !blocked_call.success,
            "LockedToolPolicy must block tool_call escape to forbidden toolsets"
        );
    }
}
