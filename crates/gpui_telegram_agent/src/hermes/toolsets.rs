use crate::computer::{ComputerCloudProvider, ComputerLeaseBroker};
use crate::mcp::{McpRegistry, ToolPermissionDock, ToolRiskLevel};
use crate::opencode::agents_config::{
    AgentMode, BlockedError, DEFAULT_PLAN_REL_DIR, check_plan_mode_action, explore_mode_rules,
};
use crate::opencode::mcp_bridge::{McpCall, ReverseMcpBridge};
use crate::opencode::permissions::{EvaluateOptions, PermissionEffect, evaluate_permission_policy};
use crate::opencode::tool_io::{ToolInputRepair, ToolOutputSpiller, format_tool_repair_feedback};
use crate::talk::TalkCoordinator;
use fabushi_harness::group_coord::GroupWorkspaceBridge;
use fabushi_harness::miniapp::{
    BoundMiniAppContext, DEFAULT_LOCAL_MAX_INLINE_FILE_BYTES, HostFileLeaseRegistry,
    MiniAppApprovalMode, MiniAppApprovalPolicy, MiniAppExecutionSurface, MiniAppHostFactsInput,
    MiniAppToolAnnotations, MiniAppToolPolicyDecision, MiniAppToolPolicyRequest,
    MiniAppToolRiskLevel, ProjectedMiniAppTool, UNLIMITED_WEBMCP_FILE_BYTES,
    WEBMCP_HOST_FILE_LEASES_ARG_KEY, WebMcpFileResolutionPolicy, evaluate_miniapp_tool_call,
    extract_canonical_fapp_origin, format_miniapp_host_facts, global_host_file_lease_registry,
    is_valid_resource_uri, match_bound_miniapps_for_turn, merge_capabilities,
    miniapp_approval_ledger_key, project_bound_miniapp_tools, resolve_projected_tool,
    resolve_webmcp_file_arguments_staged, validate_miniapp_origin_with_fapp,
};
use fabushi_harness::sanitize_tool_arguments;
use fabushi_harness::tools::catalog::{
    FabushiToolCatalog, META_TOOL_CALL, META_TOOL_DESCRIBE, META_TOOL_SEARCH, MINIAPP_SCENE_NAME,
    ToolDefinition, ToolExposureTier, ToolSource,
};
use mahayana_host_runtime::agents::agent_messaging::{
    SAND_CREATE_AGENT_TOOL_NAME, SAND_SEND_TO_AGENT_TOOL_NAME, SAND_UPDATE_AGENT_TOOL_NAME,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Instant;

use super::security::{
    ApprovalDecisionAction, ApprovalMode, ApprovalStatus, DetailedRiskAssessment, PendingApproval,
    RiskAssessment, SecurityEngine, TirVerdict,
};
use super::tools_agentic::{LocalAgenticStore, execute_agentic_tool};
use super::tools_file::{FileCheckpointManager, TodoStore, execute_file_tool};
use super::tools_terminal::{ProcessRegistry, TerminalBackendConfig, execute_terminal_tool};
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
            Self::File => {
                "Workspace file reading, writing, fuzzy patching, regex search, and listing"
            }
            Self::Memory => "Bounded dual-store persistent MEMORY.md and USER.md management",
            Self::Skills => {
                "agentskills.io SKILL.md creation, patching, listing, and security scanning"
            }
            Self::Vision => "Multimodal image inspection and metadata probing",
            Self::ImageGen => "Image generation via provider APIs or deterministic local synthesis",
            Self::VideoGen => "Video generation adapter and storyboard synthesis",
            Self::Browser => {
                "Built-in CEF browser navigation, redacted DOM snapshot, zero-knowledge Vault login/fill, QR polling, and click captcha assist"
            }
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
            Self::SessionSearch => {
                "Full-text and CJK fallback search across past conversation sessions"
            }
            Self::Workspace => "Workspace file checkpoint inspection and atomic turn rollback",
            Self::Voice => "Full-duplex Voice / Talk Mode coordinator state control",
            Self::PlatformIm => {
                "Native platform IM messaging, channels, topics, reactions, pins, polls, MiniApps, and Community"
            }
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
    "browser_code",
    "browser_run",
    "browser_batch",
    "browser_click",
    "browser_hover",
    "browser_type",
    "browser_press_key",
    "browser_scroll",
    "browser_select",
    "browser_wait",
    "browser_screenshot",
    "browser_upload_file",
    "browser_download",
    "browser_extract_text",
    "browser_evaluate",
    "browser_dialog",
    "browser_drag",
    "browser_paste_rich",
    "browser_tabs",
    "browser_health",
    "browser_profile_list",
    "browser_profile_audit",
    "browser_request_takeover",
    "browser_back",
    "browser_reload",
    "read_reference_file",
];

/// Tool names permanently prohibited from dynamic mutation or privilege escalation inside subagents.
pub const SUBAGENT_MUTATION_DENIED_TOOLS: &[&str] =
    &["toolset_enable", "toolset_disable", "toolset_preset"];

/// Tool names always denied inside automated `FlowNodeKind::AiStep` executions to prevent
/// recursive workflow self-lookup loops, interactive clarify stalls, unbounded sleeps,
/// or runaway subagent delegation.
pub const WORKFLOW_AI_STEP_DENIED_TOOLS: &[&str] = &[
    "workflow_manage",
    "cronjob_manage",
    "distill_automation_workflow",
    "replay_browser_script_app",
    "toolset_enable",
    "toolset_disable",
    "toolset_preset",
    "toolset_list",
    "clarify",
    "delegate_task",
    "sleep_and_watch",
    "session_search",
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
            "computer_capabilities",
            "computer_windows",
            "computer_window_state",
            "computer_verify_state",
            "computer_sandbox",
            "computer_teleport_prepare",
            "computer_trajectory",
            "computer_mode",
            "computer_annotate",
            "computer_instant",
            "mcp_call",
            "mcp_list_tools",
            "sleep_and_watch",
            "vault_list",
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

    /// Focused, least-privilege policy for single-step `FlowNodeKind::AiStep` executions.
    ///
    /// Keeps tool schemas compact (avoiding 29-toolset prompt bloat) while unconditionally
    /// blocking recursive workflow/cron lookup tools, interactive clarification prompts,
    /// unbounded sleeps, and subagent delegation loops.
    pub fn for_workflow_ai_step(
        prompt: &str,
        allow_local_scripts: bool,
        allow_computer_use: bool,
    ) -> Self {
        let lower = prompt.to_ascii_lowercase();
        let mut allowed_toolsets = BTreeSet::from([
            ToolsetId::Web,
            ToolsetId::File,
            ToolsetId::Memory,
            ToolsetId::Mcp,
        ]);

        if allow_local_scripts
            && [
                "terminal", "shell", "bash", "command", "script", "git", "github", "repo",
                "issue", "pull request", "cargo", "npm", "python", "node", "build", "test",
                "cli", "log", "命令行", "终端", "代码", "仓库", "脚本", "构建", "测试",
            ]
            .iter()
            .any(|kw| lower.contains(kw))
        {
            allowed_toolsets.insert(ToolsetId::Terminal);
        }

        if [
            "browser", "webpage", "website", "portal", "login", "click", "screenshot",
            "http://", "https://", "网页", "浏览器", "网站", "登录", "抓取", "打开页面",
        ]
        .iter()
        .any(|kw| lower.contains(kw))
        {
            allowed_toolsets.insert(ToolsetId::Browser);
        }

        if allow_computer_use
            && [
                "desktop", "window", "screen", "wechat", "excel", "finder", "safari",
                "chrome", "桌面", "窗口", "软件", "应用", "截图", "点击", "微信",
            ]
            .iter()
            .any(|kw| lower.contains(kw))
        {
            allowed_toolsets.insert(ToolsetId::ComputerUse);
        }

        if ["kanban", "board", "card", "看板", "任务板"]
            .iter()
            .any(|kw| lower.contains(kw))
        {
            allowed_toolsets.insert(ToolsetId::Kanban);
        }

        if ["image", "poster", "illustration", "draw", "配图", "生图", "画图", "海报"]
            .iter()
            .any(|kw| lower.contains(kw))
        {
            allowed_toolsets.insert(ToolsetId::ImageGen);
        }

        if [
            "community", "moment", "channel", "chat", "message", "社区", "动态", "朋友圈",
            "频道", "群聊", "私聊",
        ]
        .iter()
        .any(|kw| lower.contains(kw))
        {
            allowed_toolsets.insert(ToolsetId::PlatformIm);
        }

        if ["skill", "技能"].iter().any(|kw| lower.contains(kw)) {
            allowed_toolsets.insert(ToolsetId::Skills);
        }

        let denied_tools: HashSet<String> = WORKFLOW_AI_STEP_DENIED_TOOLS
            .iter()
            .chain(SUBAGENT_MUTATION_DENIED_TOOLS.iter())
            .map(|s| (*s).to_string())
            .collect();

        Self {
            allowed_toolsets,
            allowed_tools: None,
            denied_tools,
            forbid_toolset_mutation: true,
            max_delegation_depth: Some(0),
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
        let id = ToolsetId::from_str(name).ok_or_else(|| format!("Unknown toolset '{name}'"))?;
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
        all_builtin_tool_specs_ref()
            .iter()
            .filter(|spec| self.is_tool_enabled(spec))
            .cloned()
            .collect()
    }

    /// Computes a fast, order-independent fingerprint of the effective tool enablement state
    /// for caching [`FabushiToolCatalog`] across agent loop iterations and turns.
    pub fn fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.enabled_toolsets.len().hash(&mut h);
        for ts in &self.enabled_toolsets {
            ts.hash(&mut h);
        }
        let mut disabled_xor = 0u64;
        for name in &self.disabled_tools {
            let mut sh = DefaultHasher::new();
            name.hash(&mut sh);
            disabled_xor ^= sh.finish().wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        self.disabled_tools.len().hash(&mut h);
        disabled_xor.hash(&mut h);

        let mut extra_xor = 0u64;
        for name in &self.extra_enabled_tools {
            let mut sh = DefaultHasher::new();
            name.hash(&mut sh);
            extra_xor ^= sh.finish().wrapping_mul(0xbf58_476d_1ce4_e5b9);
        }
        self.extra_enabled_tools.len().hash(&mut h);
        extra_xor.hash(&mut h);

        if let Some(ref pol) = self.locked_policy {
            true.hash(&mut h);
            pol.forbid_toolset_mutation.hash(&mut h);
            pol.max_delegation_depth.hash(&mut h);
            pol.allowed_toolsets.len().hash(&mut h);
            for ts in &pol.allowed_toolsets {
                ts.hash(&mut h);
            }
            if let Some(ref allow) = pol.allowed_tools {
                true.hash(&mut h);
                allow.len().hash(&mut h);
                let mut allow_xor = 0u64;
                for name in allow {
                    let mut sh = DefaultHasher::new();
                    name.hash(&mut sh);
                    allow_xor ^= sh.finish();
                }
                allow_xor.hash(&mut h);
            } else {
                false.hash(&mut h);
            }
            pol.denied_tools.len().hash(&mut h);
            let mut denied_xor = 0u64;
            for name in &pol.denied_tools {
                let mut sh = DefaultHasher::new();
                name.hash(&mut sh);
                denied_xor ^= sh.finish();
            }
            denied_xor.hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        h.finish()
    }

    pub fn summary_json(&self) -> Value {
        let all_specs = all_builtin_tool_specs_ref();
        let active_tool_count = all_specs.iter().filter(|s| self.is_tool_enabled(s)).count();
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
            "active_tool_count": active_tool_count,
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
    specs
        .iter()
        .map(HermesToolSpec::to_anthropic_tool)
        .collect()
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
    fn kanban_op<'a>(
        &'a self,
        action: &'a str,
        args: &'a Value,
    ) -> BoxFuture<'a, Result<Value, String>>;
    fn delegate_subagent<'a>(
        &'a self,
        req: SubagentDelegationRequest,
    ) -> BoxFuture<'a, Result<SubagentDelegationOutcome, String>>;
    fn emit_ui_action<'a>(&'a self, action: HermesUiAction)
    -> BoxFuture<'a, Result<Value, String>>;
    fn record_checkpoint<'a>(
        &'a self,
        _session_id: &'a str,
        _turn_index: u64,
        _file_path: &'a str,
        _original_content: Option<&'a [u8]>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn record_approval<'a>(
        &'a self,
        _approval: PendingApproval,
    ) -> BoxFuture<'a, Result<(), String>> {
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
    fn desktop_ui_inspect<'a>(&'a self, scope_key: &'a str)
    -> BoxFuture<'a, Result<Value, String>>;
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

/// Native platform IM toolbox bridge implemented by `gpui_telegram_server` and Desktop.
pub trait PlatformImBridge: Send + Sync {
    fn execute_im_tool<'a>(
        &'a self,
        tool_name: &'a str,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, std::result::Result<Value, String>>;

    /// Create a Fabushi Shop goods listing (`fabushi_goods_create`).
    fn create_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        let _ = (args, caller);
        Box::pin(async { Err("Shop goods bridge unavailable".to_string()) })
    }

    /// Update an existing Fabushi Shop goods listing (`fabushi_goods_update`).
    fn update_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        let _ = (args, caller);
        Box::pin(async { Err("Shop goods bridge unavailable".to_string()) })
    }

    /// List Fabushi Shop goods listings (`fabushi_goods_list`).
    fn list_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        let _ = (args, caller);
        Box::pin(async { Err("Shop goods bridge unavailable".to_string()) })
    }

    /// Delete an existing Fabushi Shop goods listing (`fabushi_goods_delete`).
    fn delete_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        let _ = (args, caller);
        Box::pin(async { Err("Shop goods bridge unavailable".to_string()) })
    }

    /// Publish an interactive HTML/Canvas/WebGL/Three.js Code Scene (`fabushi_scene_publish`).
    fn publish_code_scene<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        let _ = (args, caller);
        Box::pin(async { Err("Code scene publish bridge unavailable".to_string()) })
    }
}

pub type ApprovalCallback =
    Arc<dyn Fn(&PendingApproval) -> Option<ApprovalDecisionAction> + Send + Sync>;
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
    /// Host-verified bot display name (NEVER populated from untrusted LLM tool arguments).
    pub bot_name: Option<String>,
    /// Host-verified bot avatar shape (NEVER populated from untrusted LLM tool arguments).
    pub bot_avatar_shape: Option<String>,
    /// Host-verified bot avatar color (NEVER populated from untrusted LLM tool arguments).
    pub bot_avatar_color: Option<String>,
    /// Host-verified bot custom avatar URL/media ref (NEVER populated from untrusted LLM tool arguments).
    pub bot_avatar_url: Option<String>,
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
    /// Optional Layer-1 Computer-Use 2.0 coordinator (policy gate, sandbox manager,
    /// consented Teleport coordinator, live UI stream event bus, and trajectory store).
    pub computer_use_coordinator: Option<Arc<fabushi_harness::computer_use::LiveComputerUseCoordinator>>,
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
    pub provider_router: Option<super::providers::ProviderRouter>,
    pub workflow_service: Option<Arc<fabushi_harness::FabushiWorkflowService>>,
    /// Per-session ring buffer capturing verified `computer_*` and `browser_*` actions
    /// for zero-token condensation via `distill_automation_workflow`.
    pub automation_traces: Arc<super::workflow_backends::SessionAutomationTraceStore>,
    /// Host-bound Mini Apps attached to this turn/session (manifests, cached tools/resources, live state).
    pub bound_miniapps: Vec<BoundMiniAppContext>,
    /// Pre-projected first-class Mini-App tools (`miniapp__<short>__<tool>`) available on this turn.
    pub projected_miniapp_tools: Vec<ProjectedMiniAppTool>,
    pub feed_service: Option<Arc<fabushi_harness::feed::FabushiFeedService>>,
    /// Layer-1 Fabushi Proactive Butler Engine attached by `HermesEngine` / `FabushiBotHost`.
    pub proactive_service: Option<Arc<fabushi_harness::FabushiProactiveService>>,
    /// Host-authoritative Bot identity stamped onto `fabushi_feed_create` posts.
    pub feed_author_identity: Option<fabushi_harness::feed::FeedAuthorIdentity>,
    /// Host callback invoked whenever a Moment post is published during or after a turn.
    pub moment_published_callback: Option<Arc<dyn Fn(fabushi_harness::FeedPost) + Send + Sync>>,
    pub miniapp_studio_bridge: Option<Arc<dyn super::miniapp_studio_tools::MiniAppStudioHostBridge>>,
    /// Shared live asynchronous approval gate allowing tools to suspend until the user clicks
    /// Allow/Deny in Desktop's `ToolPermissionDock` or replies "批准"/"拒绝" in chat.
    pub live_approval_gate: Option<Arc<super::approval_gate::LiveToolApprovalGate>>,
    /// Live turn event channel used to push `HermesEvent::ApprovalRequired` immediately mid-turn.
    pub event_tx: Option<tokio::sync::mpsc::Sender<super::HermesEvent>>,
    /// Real per-bot Computer Use permission toggle from `BotRuntimePolicy`.
    pub computer_use_enabled: bool,
    /// Real per-bot Local Scripts & Automation toggle from `BotRuntimePolicy`.
    pub allow_local_scripts: bool,
    /// Real per-bot Autonomous Moments publishing toggle from `BotRuntimePolicy`.
    pub allow_autonomous_moments: bool,
    /// Host-verified flag set strictly from the user's actual turn prompt when the user
    /// explicitly asked the bot to publish a Moment (NEVER writable from untrusted LLM tool args).
    pub host_authorized_moment_publish: bool,
    /// Active 3-tier access level (`Workspace` / `Ask` / `Full`) from `BotRuntimePolicy`.
    pub bot_access_level: Option<fabushi_harness::security::BotAccessLevel>,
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
            bot_name: None,
            bot_avatar_shape: None,
            bot_avatar_color: None,
            bot_avatar_url: None,
            bound_agent_id: None,
            user_id: None,
            turn_index: 1,
            caller_depth: 0,
            max_depth: 3,
            max_concurrent_subagents: 4,
            security: Arc::new(RwLock::new(SecurityEngine::new(root))),
            toolsets: Arc::new(RwLock::new(ToolsetRegistry::from_preset(
                ToolsetPreset::Full,
            ))),
            checkpoints: Arc::new(Mutex::new(FileCheckpointManager::new())),
            processes: Arc::new(ProcessRegistry::new()),
            mcp_registry: Arc::new(RwLock::new(McpRegistry::new())),
            computer_broker: Arc::new(Mutex::new(ComputerLeaseBroker::new())),
            computer_provider: None,
            computer_use_coordinator: None,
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
            provider_router: None,
            workflow_service: None,
            automation_traces: Arc::new(
                super::workflow_backends::SessionAutomationTraceStore::new(),
            ),
            bound_miniapps: Vec::new(),
            projected_miniapp_tools: Vec::new(),
            feed_service: None,
            proactive_service: None,
            feed_author_identity: None,
            moment_published_callback: None,
            miniapp_studio_bridge: None,
            live_approval_gate: None,
            event_tx: None,
            computer_use_enabled: true,
            allow_local_scripts: true,
            allow_autonomous_moments: true,
            host_authorized_moment_publish: false,
            bot_access_level: None,
        }
    }

    pub fn with_computer_use_coordinator(
        mut self,
        coordinator: Arc<fabushi_harness::computer_use::LiveComputerUseCoordinator>,
    ) -> Self {
        self.computer_use_coordinator = Some(coordinator);
        self
    }

    pub fn with_workflow_service(
        mut self,
        service: Arc<fabushi_harness::FabushiWorkflowService>,
    ) -> Self {
        self.workflow_service = Some(service);
        self
    }

    pub fn with_miniapp_studio_bridge(
        mut self,
        bridge: Arc<dyn super::miniapp_studio_tools::MiniAppStudioHostBridge>,
    ) -> Self {
        self.miniapp_studio_bridge = Some(bridge);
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
            sec.approvals
                .set_session_mode(self.session_id.clone(), mode);
        }
        self
    }

    pub fn with_state_bridge(mut self, bridge: Arc<dyn HermesStateBridge>) -> Self {
        self.state_bridge = Some(bridge);
        self
    }

    pub fn with_platform_im_bridge(mut self, bridge: Arc<dyn PlatformImBridge>) -> Self {
        self.platform_im_bridge = Some(bridge);
        self
    }

    pub fn with_bound_miniapps(mut self, bound_miniapps: Vec<BoundMiniAppContext>) -> Self {
        self.projected_miniapp_tools = project_bound_miniapp_tools(&bound_miniapps);
        self.bound_miniapps = bound_miniapps;
        self
    }

    pub fn with_feed_service(
        mut self,
        service: Arc<fabushi_harness::feed::FabushiFeedService>,
    ) -> Self {
        self.feed_service = Some(service);
        self
    }

    pub fn with_proactive_service(
        mut self,
        service: Arc<fabushi_harness::FabushiProactiveService>,
    ) -> Self {
        self.proactive_service = Some(service);
        self
    }

    pub fn with_feed_author_identity(
        mut self,
        identity: fabushi_harness::feed::FeedAuthorIdentity,
    ) -> Self {
        self.feed_author_identity = Some(identity);
        self
    }

    pub fn with_bot_moment_identity(
        mut self,
        identity: &fabushi_harness::MomentActorIdentity,
    ) -> Self {
        if identity.bot_id.is_some() {
            self.bot_id = identity.bot_id;
        }
        if !identity.display_name.trim().is_empty() {
            self.bot_name = Some(identity.display_name.clone());
        }
        self.bot_avatar_shape = identity.avatar_shape.clone();
        self.bot_avatar_color = identity.avatar_color.clone();
        self.bot_avatar_url = identity.avatar_url.clone();
        self
    }

    pub fn with_moment_published_callback(
        mut self,
        callback: Arc<dyn Fn(fabushi_harness::FeedPost) + Send + Sync>,
    ) -> Self {
        self.moment_published_callback = Some(callback);
        self
    }

    pub fn with_allow_autonomous_moments(mut self, allow: bool) -> Self {
        self.allow_autonomous_moments = allow;
        self
    }

    pub fn with_host_authorized_moment_publish(mut self, authorized: bool) -> Self {
        self.host_authorized_moment_publish = authorized;
        self
    }

    pub fn with_mcp_registry(mut self, registry: Arc<RwLock<McpRegistry>>) -> Self {
        self.mcp_registry = registry;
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
        super::broadcast_cancel_signal();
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
        child
            .parent_cancellations
            .push(Arc::clone(&self.cancellation));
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
                SecurityEngine::new(&self.workspace_root)
                    .with_mode(super::security::ApprovalMode::Strict)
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

static BUILTIN_TOOL_SPECS: OnceLock<Vec<HermesToolSpec>> = OnceLock::new();
static BUILTIN_TOOL_INDEX: OnceLock<HashMap<String, usize>> = OnceLock::new();
static BUILTIN_TOOL_TOKEN_ESTIMATES: OnceLock<HashMap<String, usize>> = OnceLock::new();

/// Borrowed slice of all built-in Fabushi/Hermes tool specs, memoized once per process.
pub fn all_builtin_tool_specs_ref() -> &'static [HermesToolSpec] {
    BUILTIN_TOOL_SPECS
        .get_or_init(build_all_builtin_tool_specs)
        .as_slice()
}

fn builtin_tool_index() -> &'static HashMap<String, usize> {
    BUILTIN_TOOL_INDEX.get_or_init(|| {
        let specs = all_builtin_tool_specs_ref();
        let mut index = HashMap::with_capacity(specs.len());
        for (idx, spec) in specs.iter().enumerate() {
            index.entry(spec.name.clone()).or_insert(idx);
        }
        index
    })
}

/// Returns `true` if `name` is a built-in tool spec in O(1) without cloning any JSON schema.
pub fn is_builtin_tool_name(name: &str) -> bool {
    builtin_tool_index().contains_key(name)
}

/// Precomputed token estimates for every built-in tool spec (name + description + JSON schema + 12).
pub fn builtin_tool_token_estimates() -> &'static HashMap<String, usize> {
    BUILTIN_TOOL_TOKEN_ESTIMATES.get_or_init(|| {
        let specs = all_builtin_tool_specs_ref();
        let mut map = HashMap::with_capacity(specs.len());
        for spec in specs {
            let schema_tokens = serde_json::to_string(&spec.parameters_schema)
                .map(|s| super::context::estimate_tokens(&s))
                .unwrap_or(16);
            let total = super::context::estimate_tokens(&spec.name)
                .saturating_add(super::context::estimate_tokens(&spec.description))
                .saturating_add(schema_tokens)
                .saturating_add(12);
            map.entry(spec.name.clone()).or_insert(total);
        }
        map
    })
}

/// Complete catalog of all built-in Hermes/Fabushi tools across all 29 toolsets.
pub fn all_builtin_tool_specs() -> Vec<HermesToolSpec> {
    all_builtin_tool_specs_ref().to_vec()
}

fn build_all_builtin_tool_specs() -> Vec<HermesToolSpec> {
    let mut specs = vec![
        // 1. Core (3)
        HermesToolSpec::new(
            "toolset_list",
            ToolsetId::Core,
            "List all Fabushi toolsets, their enabled status, and included tools.",
            json!({"type": "object", "properties": {"only_enabled": {"type": "boolean", "description": "If true, list only enabled toolsets"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "toolset_enable",
            ToolsetId::Core,
            "Enable a Fabushi toolset, preset bundle, or custom toolset by name.",
            json!({"type": "object", "properties": {"name": {"type": "string", "description": "Toolset, preset, or custom toolset name"}}, "required": ["name"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "toolset_disable",
            ToolsetId::Core,
            "Disable a Fabushi toolset by name.",
            json!({"type": "object", "properties": {"name": {"type": "string", "description": "Toolset name to disable"}}, "required": ["name"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            fabushi_harness::tools::catalog::META_TOOL_SEARCH,
            ToolsetId::Core,
            "Search available built-in and external MCP tools by keyword or intent using Okapi BM25 ranking without loading all schemas into context.",
            json!({"type": "object", "properties": {"query": {"type": "string", "description": "Keywords or natural-language task intent"}, "limit": {"type": "integer", "minimum": 1, "maximum": 25, "description": "Maximum matching tools to return (default 8)"}}, "required": ["query"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            fabushi_harness::tools::catalog::META_TOOL_DESCRIBE,
            ToolsetId::Core,
            "Fetch full JSON parameter schema(s) for one or more deferred built-in or MCP tools and hydrate them into the active turn's tool list for subsequent iterations.",
            json!({"type": "object", "properties": {"name": {"type": "string", "description": "Exact tool name to describe and hydrate"}, "names": {"type": "array", "items": {"type": "string"}, "description": "Optional list of exact tool names to describe and hydrate in one call"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            fabushi_harness::tools::catalog::META_TOOL_CALL,
            ToolsetId::Core,
            "Invoke any permitted built-in or external MCP tool by exact name and JSON arguments object (enforcing the same toolset, policy, TIR, and approval gates).",
            json!({"type": "object", "properties": {"name": {"type": "string", "description": "Exact target tool name"}, "arguments": {"type": "object", "description": "JSON arguments object for the target tool"}}, "required": ["name"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "sleep_and_watch",
            ToolsetId::Core,
            "Enter zero-token Active Sleep ONLY for genuinely long-running tasks (>= 20s) such as background terminal builds/tests, long AI/media generation, downloads, or delayed timers. NEVER use sleep_and_watch for fast browser UI interactions (button clicks, form saves, dropdown selections, SPA tab switches, toast checks, or waits under 20s) — browser actions already settle and return transient toast/alert messages plus a refreshed snapshot inline, and short waits belong in `browser_wait_for`.",
            json!({"type": "object", "properties": {"label": {"type": "string", "description": "Concise human-readable title shown in the Background Tasks UI (e.g. 'Run unit tests', '等待 Gemini 生成文章')"}, "resume_goal": {"type": "string", "description": "Clear instruction describing what you will do immediately upon wakeup"}, "timeout_secs": {"type": "integer", "minimum": 5, "maximum": 3600, "description": "Maximum seconds to watch before waking with TimedOut (default 600; use >= 20s for background watch)"}, "targets": {"type": "array", "description": "One or more watch targets; whichever fires first wakes the bot", "items": {"type": "object", "properties": {"type": {"type": "string", "enum": ["terminal_process", "browser_tab", "file_path", "http_endpoint", "timer"]}, "process_id": {"type": "string"}, "wake_on_exit": {"type": "boolean"}, "stdout_pattern": {"type": "string"}, "stderr_pattern": {"type": "string"}, "stall_timeout_secs": {"type": "integer", "minimum": 5}, "session_id": {"type": "string"}, "selector_present": {"type": "string"}, "selector_gone": {"type": "string"}, "text_contains": {"type": "string"}, "text_absent": {"type": "string"}, "text_stable_secs": {"type": "integer", "minimum": 1}, "url_contains": {"type": "string"}, "url_changed_from": {"type": "string"}, "js_condition": {"type": "string"}, "wake_on_anomaly": {"type": "boolean"}, "poll_interval_ms": {"type": "integer", "minimum": 400}, "path": {"type": "string"}, "condition": {"type": "string", "enum": ["exists", "modified", "size_stable", "contains"]}, "needle": {"type": "string"}, "stable_secs": {"type": "integer", "minimum": 1}, "url": {"type": "string"}, "expect_status": {"type": "integer"}, "body_contains": {"type": "string"}, "wake_on_error": {"type": "boolean"}, "delay_secs": {"type": "integer", "minimum": 1}}}}, "process_id": {"type": "string", "description": "Shorthand: watch a background terminal process_id until exit or pattern match"}, "stdout_pattern": {"type": "string"}, "stderr_pattern": {"type": "string"}, "browser_session_id": {"type": "string", "description": "Shorthand: watch a browser tab session_id (defaults to active browser tab)"}, "selector_present": {"type": "string"}, "selector_gone": {"type": "string"}, "text_contains": {"type": "string"}, "text_absent": {"type": "string"}, "text_stable_secs": {"type": "integer", "minimum": 1}, "url_contains": {"type": "string"}, "url_changed_from": {"type": "string"}, "js_condition": {"type": "string"}, "wake_on_anomaly": {"type": "boolean"}, "stall_timeout_secs": {"type": "integer", "minimum": 5}, "file_path": {"type": "string"}, "http_url": {"type": "string"}, "delay_secs": {"type": "integer", "minimum": 1}}, "required": ["resume_goal"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "watch_list",
            ToolsetId::Core,
            "List active and recent background watched tasks for this session.",
            json!({"type": "object", "properties": {"active_only": {"type": "boolean", "description": "If true, only list currently running/watching tasks"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "watch_cancel",
            ToolsetId::Core,
            "Cancel an active background watch task by watch_id (optionally killing its linked background process).",
            json!({"type": "object", "properties": {"watch_id": {"type": "string"}, "kill_process": {"type": "boolean", "description": "If true and this watch targets a terminal process, also kill the process"}}, "required": ["watch_id"]}),
            ToolRiskLevel::Low,
            false,
        ),
        // 2. File (5) & Workspace (1)
        HermesToolSpec::new(
            "read_file",
            ToolsetId::File,
            "Read a workspace file with line numbers, optional line range/offset/limit, and binary protection.",
            json!({"type": "object", "properties": {"path": {"type": "string"}, "start_line": {"type": "integer", "minimum": 1}, "end_line": {"type": "integer", "minimum": 1}, "offset": {"type": "integer", "minimum": 1}, "limit": {"type": "integer", "minimum": 1}, "with_line_numbers": {"type": "boolean"}}, "required": ["path"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "write_file",
            ToolsetId::File,
            "Create or overwrite a workspace file with automatic pre-write checkpoint snapshot for rollback.",
            json!({"type": "object", "properties": {"path": {"type": "string"}, "content": {"type": "string"}, "append": {"type": "boolean"}}, "required": ["path", "content"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "patch",
            ToolsetId::File,
            "Apply exact/fuzzy whitespace search-and-replace or V4A/unified patch hunks with automatic rollback checkpoint.",
            json!({"type": "object", "properties": {"path": {"type": "string"}, "old_text": {"type": "string"}, "new_text": {"type": "string"}, "patch": {"type": "string", "description": "Optional V4A or unified diff patch text"}, "replace_all": {"type": "boolean"}}, "required": ["path"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "search_files",
            ToolsetId::File,
            "Pure-Rust regex content search and glob file finder respecting workspace ignore rules.",
            json!({"type": "object", "properties": {"query": {"type": "string"}, "path": {"type": "string"}, "glob": {"type": "string"}, "mode": {"type": "string", "enum": ["content", "files"]}, "case_insensitive": {"type": "boolean"}, "is_regex": {"type": "boolean"}, "max_results": {"type": "integer", "minimum": 1}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "list_dir",
            ToolsetId::File,
            "List directory contents sorted by directories then files.",
            json!({"type": "object", "properties": {"path": {"type": "string"}, "recursive": {"type": "boolean"}, "max_depth": {"type": "integer", "minimum": 1}, "include_hidden": {"type": "boolean"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "workspace_rollback",
            ToolsetId::Workspace,
            "Inspect file checkpoints or atomically roll back modified/created files for a turn.",
            json!({"type": "object", "properties": {"action": {"type": "string", "enum": ["rollback", "list"]}, "turn_index": {"type": "integer"}}}),
            ToolRiskLevel::Medium,
            false,
        ),
        // 3. Todo & Planning (3)
        HermesToolSpec::new(
            "todo_write",
            ToolsetId::Todo,
            "Update or replace the structured session task checklist. ONLY use for genuinely complex multi-phase tasks (3+ distinct milestones across multiple tool calls); NEVER call for simple replies, single-target checks, brief follow-up turns, or trivial actions.",
            json!({"type": "object", "properties": {"todos": {"type": "array", "items": {"type": "object", "properties": {"id": {"type": "string"}, "content": {"type": "string"}, "status": {"type": "string", "enum": ["pending", "in_progress", "completed", "cancelled"]}, "priority": {"type": "string"}}, "required": ["content", "status"]}}}, "required": ["todos"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "todo_read",
            ToolsetId::Todo,
            "Read the current structured session task checklist.",
            json!({"type": "object", "properties": {}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "plan_create",
            ToolsetId::Planning,
            "Create a structured implementation plan with ordered steps and optional todo sync. ONLY use when a task truly requires multi-phase coordination (3+ milestones); skip for simple questions or single-step follow-ups.",
            json!({"type": "object", "properties": {"title": {"type": "string"}, "goal": {"type": "string"}, "steps": {"type": "array", "items": {"type": "string"}}, "sync_todos": {"type": "boolean"}}, "required": ["title", "steps"]}),
            ToolRiskLevel::Low,
            false,
        ),
        // 4. Terminal & Code Execution (6)
        HermesToolSpec::new(
            "terminal",
            ToolsetId::Terminal,
            "Execute a shell command across Local/Docker/SSH/Singularity/Modal/Daytona backends with TIR & danger gates. For long-running builds/tests/scripts, set `background: true` (and optionally `auto_watch: true` + `label` + `resume_goal`) so the task appears in Background Tasks and wakes you automatically upon completion.",
            json!({"type": "object", "properties": {"command": {"type": "string"}, "workdir": {"type": "string"}, "timeout_ms": {"type": "integer", "minimum": 100}, "background": {"type": "boolean"}, "label": {"type": "string", "description": "Human-readable task label shown in Background Tasks UI when background=true"}, "auto_watch": {"type": "boolean", "description": "When background=true, immediately enter zero-token Active Sleep and wake automatically when the process finishes"}, "resume_goal": {"type": "string", "description": "Instruction for what to do next when woken after the background command completes"}, "watch_timeout_secs": {"type": "integer", "minimum": 5, "maximum": 3600}, "stall_timeout_secs": {"type": "integer", "minimum": 5}, "backend": {"type": "string", "enum": ["local", "docker", "ssh", "singularity", "modal", "daytona"]}, "max_output_bytes": {"type": "integer"}}, "required": ["command"]}),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "process_list",
            ToolsetId::Terminal,
            "List active and recently exited background processes from the ProcessRegistry.",
            json!({"type": "object", "properties": {}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "process_poll",
            ToolsetId::Terminal,
            "Poll stdout/stderr output and exit status for a background process.",
            json!({"type": "object", "properties": {"process_id": {"type": "string"}, "wait_ms": {"type": "integer"}}, "required": ["process_id"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "process_write",
            ToolsetId::Terminal,
            "Write stdin input to a running background process.",
            json!({"type": "object", "properties": {"process_id": {"type": "string"}, "input": {"type": "string"}, "eof": {"type": "boolean"}}, "required": ["process_id", "input"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "process_kill",
            ToolsetId::Terminal,
            "Terminate a running background process.",
            json!({"type": "object", "properties": {"process_id": {"type": "string"}}, "required": ["process_id"]}),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "execute_code",
            ToolsetId::CodeExecution,
            "Execute safe pure-Rust expressions or bounded subprocess code (python3/node/sh) with zero env secret leakage.",
            json!({"type": "object", "properties": {"language": {"type": "string", "enum": ["expr", "math", "rust_expr", "json", "python", "python3", "node", "javascript", "sh"]}, "code": {"type": "string"}, "timeout_ms": {"type": "integer"}, "allowed_tools": {"type": "array", "items": {"type": "string"}}, "input": {}}, "required": ["language", "code"]}),
            ToolRiskLevel::High,
            false,
        ),
        // 5. Web & Built-in CEF Browser + Zero-Knowledge Vault / Assist (12)
        HermesToolSpec::new(
            "web_search",
            ToolsetId::Web,
            "Search the web with zero-config multi-engine fallback (default 'auto': DuckDuckGo HTML/Lite, Bing, Wikimedia/Wikisource, plus Tavily/Brave/Perplexity/SearXNG when configured). Omit 'provider' or pass 'auto' unless you specifically need one engine.",
            json!({"type": "object", "properties": {"query": {"type": "string"}, "provider": {"type": "string", "enum": ["auto", "duckduckgo", "bing", "wikimedia", "searxng", "tavily", "perplexity", "brave"], "description": "Optional search engine (defaults to 'auto' zero-config multi-engine cascade; API-key providers automatically fall back to keyless engines if unconfigured)."}, "limit": {"type": "integer", "minimum": 1, "maximum": 20}, "endpoint_url": {"type": "string"}}, "required": ["query"]}),
            ToolRiskLevel::Low,
            true,
        ),
        HermesToolSpec::new(
            "web_extract",
            ToolsetId::Web,
            "Fetch a web page or plain-text document (auto-decoding UTF-8, GBK/GB18030, Big5, and HTML entities) and extract clean Markdown up to 512K chars with prompt-injection scanning.",
            json!({"type": "object", "properties": {"url": {"type": "string"}, "max_chars": {"type": "integer"}, "include_links": {"type": "boolean"}}, "required": ["url"]}),
            ToolRiskLevel::Low,
            true,
        ),
        HermesToolSpec::new(
            "browser_navigate",
            ToolsetId::Browser,
            "Navigate the synchronized built-in browser session to an http/https URL (or `action`: 'back' | 'forward' | 'reload'), update the live preview, and return transient alerts plus a compact refreshed DOM snapshot inline.",
            json!({"type": "object", "properties": {"url": {"type": "string", "description": "Target http/https URL (required when action is 'goto' or omitted)"}, "action": {"type": "string", "enum": ["goto", "back", "forward", "reload"], "description": "Navigation action (default 'goto')"}, "include_snapshot": {"type": "boolean", "description": "Attach compact post-navigation DOM snapshot (default true)"}, "session_id": {"type": "string"}, "cdp_url": {"type": "string"}}}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_snapshot",
            ToolsetId::Browser,
            "Capture a live AXTree+DOM fused interactive control & accessibility snapshot (with Shadow DOM/OOPIF iframe piercing, enterprise dropdown/overlay items prioritized at the top, monotonic `snapshot_rev`, stable `ref_id`s like `el_1`/`el_2`, validated `loc=` hints, compact tree, `[readonly]` flags, `<select>` options, active dialogs, inline errors, transient toasts, and viewport fold hints). Password/OTP values are forced to [REDACTED]. Defaults to `scope: 'viewport'` for speed; pass `scope: 'full_page'` or `scope: 'subtree'` with `root_ref` as needed.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "cdp_url": {"type": "string"}, "selector": {"type": "string"}, "scope": {"type": "string", "enum": ["viewport", "full_page", "subtree"], "description": "Snapshot scope: 'viewport' (default), 'full_page', or 'subtree' (requires root_ref or selector)"}, "root_ref": {"type": "string", "description": "Root element ref_id (e.g. 'el_4') when scope is 'subtree'"}, "include_stable_locators": {"type": "boolean", "description": "Validate and emit loc= stable locator hints (default true)"}, "max_elements": {"type": "integer", "minimum": 1, "maximum": 500}}}),
            ToolRiskLevel::ReadOnly,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "browser_code",
            ToolsetId::Browser,
            "Execute a multi-step JavaScript workflow in ONE sandboxed Code-Mode round-trip via Fabushi's BrowserCodeRunner (supports full JS loops, conditionals, Promise.all across pages, in-script JSON/text filtering, page.goto/snapshot/click/dblclick/rightClick/hover/dragAndDrop/fill/selectOption/press/scroll/pasteRich/setInputFiles/waitForFileChooser/acceptDialog/dismissDialog/waitForSelector/waitForURL/waitForFunction/waitForEvent('popup'|'download')/evaluate/fetch, and TaskSpace helpers). Every call is guarded in Rust by BrowserRunGuard, browser-policy, HardStopQuarantine, and HostFactsCollector, records a BrowserActionTrace for 0-token distillation, and appends a compact trailing round status line.",
            json!({
                "type": "object",
                "properties": {
                    "code": { "type": "string", "description": "JavaScript async snippet to run in the sandboxed Fabushi Browser Code-Mode harness (console.log output is buffered and returned unless quarantined by HardStop)" },
                    "script": { "type": "string", "description": "Alias for code" },
                    "session_id": { "type": "string" },
                    "space_id": { "type": "integer", "minimum": 1, "description": "Optional numeric TaskSpace ID to target" },
                    "space_name": { "type": "string", "description": "Optional TaskSpace display name" },
                    "tab_label": { "type": "string", "description": "Optional PageLedger tab label (e.g. 'p1')" },
                    "timeout_ms": { "type": "integer", "minimum": 500, "maximum": 120000, "description": "Hard execution timeout in milliseconds (default 30000, max 120000)" },
                    "max_rpc_calls": { "type": "integer", "minimum": 1, "maximum": 250, "description": "Maximum browser RPC calls allowed in this script run (default 250)" },
                    "record_trace": { "type": "boolean", "description": "Record executed actions into session BrowserActionTrace for distill_browser_script_app (default true)" },
                    "wait_for_takeover": { "type": "boolean", "description": "Default true: suspend on protected page takeover and return quarantined receipt; set false to emit immediate non-blocking HardStop receipt" },
                    "cdp_url": { "type": "string" }
                },
                "required": ["code"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_run",
            ToolsetId::Browser,
            "Execute a composable multi-step Fabushi Browser v3 workflow in ONE sandboxed round-trip (navigate, go_back, go_forward, reload, fill, click, dblclick, right_click, click_coords, hover, drag, select_option, press_key, scroll, paste_rich, upload_files, handle_dialog, wait_for_selector, wait_for_selector_state, wait_for_url, wait_for_text, wait_for_function, wait_for_network_idle, wait_for_download, wait_for_popup, extract_text, eval_readonly, page_fetch, assert_visible, assert_text, snapshot, screenshot, new_tab, switch_tab, close_tab, for_each, if_var; with optional `if_visible`, `on_error`, and `save_as`). Popups/new tabs opened by clicks are automatically adopted and registered; use `wait_for_popup` (with `auto_switch: true`) or `switch_tab` (`label: 'latest'|'popup'|'opener'|'p2'`, `target_id`, `url`, `title`, or `index`) to switch the live execution tab mid-run. Enforces per-step protected-page/SSRF/origin guards and HardStopQuarantine, records a BrowserActionTrace for 0-token script distillation, and appends a compact trailing round status line.",
            serde_json::from_str(
                r#"{"type":"object","properties":{"session_id":{"type":"string"},"cdp_url":{"type":"string"},"steps":{"type":"array","minItems":1,"maxItems":50,"items":{"type":"object","properties":{"action":{"type":"string","enum":["navigate","go_back","go_forward","reload","fill","click","dblclick","right_click","click_coords","hover","drag","select_option","press_key","scroll","paste_rich","upload_files","handle_dialog","wait_for_selector","wait_for_selector_state","wait_for_url","wait_for_text","wait_for_function","wait_for_network_idle","wait_for_download","wait_for_popup","extract_text","eval_readonly","page_fetch","assert_visible","assert_text","snapshot","screenshot","new_tab","switch_tab","close_tab","for_each","if_var"]},"type":{"type":"string","description":"Alias for action"},"label":{"type":"string","description":"Step status label OR target tab label for switch_tab/close_tab (e.g. 'p1', 'p2', 'latest', 'popup', 'opener', 'previous', 'first')"},"url":{"type":"string","description":"Target URL for navigate/new_tab/page_fetch OR URL substring matcher for switch_tab"},"title":{"type":"string","description":"Optional tab title substring matcher for switch_tab"},"auto_switch":{"type":"boolean","description":"For wait_for_popup: immediately switch active tab to the newly opened popup (default false)"},"locator":{"type":"object"},"source":{"type":"object"},"target":{"type":"object"},"ref_id":{"type":"string"},"selector":{"type":"string"},"text_anchor":{"type":"string"},"aria_label":{"type":"string"},"role":{"type":"string"},"name":{"type":"string"},"name_attr":{"type":"string"},"test_id":{"type":"string"},"text":{"type":"string"},"value":{"type":"string"},"expected":{"type":"string"},"exact":{"type":"boolean"},"pattern":{"type":"string"},"html":{"type":"string"},"key":{"type":"string"},"modifiers":{"type":"array","items":{"type":"string"},"description":"Optional modifier keys for press_key (e.g. ['Control'], ['Meta', 'Shift'])"},"button":{"type":"string","enum":["left","right","middle"]},"click_count":{"type":"integer","minimum":1,"maximum":3},"x":{"type":"number"},"y":{"type":"number"},"option":{"type":"string"},"index":{"type":"integer"},"paths":{"type":"array","items":{"type":"string"},"description":"Single-segment sandbox upload filenames for upload_files"},"files":{"type":"array","items":{"type":"string"},"description":"Alias for paths"},"state":{"type":"string","enum":["visible","hidden","attached","detached"]},"expression":{"type":"string","description":"Read-only isolated JS expression for wait_for_function or eval_readonly"},"polling_ms":{"type":"integer","minimum":25,"maximum":5000},"accept":{"type":"boolean"},"prompt_text":{"type":"string"},"method":{"type":"string"},"headers":{"type":"object"},"body":{"type":"string"},"delta_x":{"type":"number"},"delta_y":{"type":"number"},"from_x":{"type":"number"},"from_y":{"type":"number"},"to_x":{"type":"number"},"to_y":{"type":"number"},"idle_ms":{"type":"integer"},"timeout_ms":{"type":"integer","minimum":50,"maximum":30000},"scope":{"type":"string","enum":["viewport","full_page","subtree"]},"root_ref":{"type":"string"},"full_page":{"type":"boolean"},"target_id":{"type":"string","description":"Target tab_id / session_id for switch_tab or close_tab"},"items_var":{"type":"string"},"item_var":{"type":"string"},"index_var":{"type":"string"},"max_iterations":{"type":"integer","minimum":1,"maximum":25},"steps":{"type":"array","items":{"type":"object"}},"var":{"type":"string"},"equals":{"type":"string"},"contains":{"type":"string"},"negate":{"type":"boolean"},"then_steps":{"type":"array","items":{"type":"object"}},"else_steps":{"type":"array","items":{"type":"object"}},"if_visible":{"type":"object"},"on_error":{"type":"string","enum":["abort","continue","retry_once"]},"save_as":{"type":"string"}}}},"include_final_snapshot":{"type":"boolean","description":"Attach a trailing viewport snapshot at end of run (default true)"},"snapshot_scope":{"type":"string","enum":["viewport","full_page","subtree"],"description":"Scope for trailing snapshot (default 'viewport')"},"record_trace":{"type":"boolean","description":"Record executed steps into session BrowserActionTrace for distill_browser_script_app (default true)"},"wait_for_takeover":{"type":"boolean","description":"Default true: suspend on protected page takeover and return quarantined receipt; set false to emit immediate non-blocking HardStop receipt"}},"required":["steps"]}"#,
            )
            .unwrap_or_else(|_| json!({"type": "object", "required": ["steps"]})),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_click",
            ToolsetId::Browser,
            "Click a DOM element in the active browser session (supports single click, `dblclick`, `right_click`, `button`, `click_count`, `force` occlusion bypass, `delay_ms`, element-relative `position: {x, y}`, and `switch_to_popup: true` to automatically switch to any newly opened popup/tab), adaptively settle in-flight requests/DOM updates, and immediately return any newly opened popup tabs (`🪟 New Browser Tab / Popup Opened` with exact `tab_id`), transient toast/alert messages, inline validation errors, and a refreshed compact snapshot inline. ALWAYS prefer `ref_id` (e.g. `el_1`) or semantic locators (`text_anchor`/`text`, `role`, `aria_label`, `test_id`, `name_attr`, `selector`). Only pass CSS viewport (`x`, `y`) as a last resort.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "ref_id": {"type": "string", "description": "Preferred element reference from latest snapshot (e.g. 'el_1', 'el_2')"}, "selector": {"type": "string"}, "test_id": {"type": "string"}, "aria_label": {"type": "string"}, "role": {"type": "string"}, "text_anchor": {"type": "string"}, "text": {"type": "string", "description": "Alias for text_anchor"}, "name_attr": {"type": "string"}, "button": {"type": "string", "enum": ["left", "right", "middle"], "description": "Mouse button (default 'left')"}, "click_count": {"type": "integer", "minimum": 1, "maximum": 3, "description": "Number of clicks (2 for double-click)"}, "dblclick": {"type": "boolean", "description": "Shortcut for click_count=2 double-click"}, "right_click": {"type": "boolean", "description": "Shortcut for button='right' context-menu click"}, "force": {"type": "boolean", "description": "Bypass hit-test occlusion checks when clicking covered custom controls"}, "delay_ms": {"type": "integer", "minimum": 0, "maximum": 2000, "description": "Optional hold duration between pointer down and up"}, "position": {"type": "object", "properties": {"x": {"type": "number"}, "y": {"type": "number"}}, "description": "Optional CSS pixel offset relative to target element's top-left corner"}, "switch_to_popup": {"type": "boolean", "description": "Automatically switch active tab to the newly opened popup/tab if this click spawns one (default false)"}, "x": {"type": "number", "description": "Last-resort CSS viewport X coordinate (not Retina image pixels)"}, "y": {"type": "number", "description": "Last-resort CSS viewport Y coordinate (not Retina image pixels)"}, "include_snapshot": {"type": "boolean", "description": "Attach compact refreshed snapshot after click (default true)"}, "cdp_url": {"type": "string"}}}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_hover",
            ToolsetId::Browser,
            "Move the pointer over a DOM element (by `ref_id`, semantic locator, CSS selector, or CSS viewport `x`/`y`) to reveal hover menus, tooltips, or submenus without clicking. Automatically returns a compact snapshot if hovering opens an overlay or triggers alerts.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "ref_id": {"type": "string", "description": "Preferred element reference from latest snapshot (e.g. 'el_1')"}, "selector": {"type": "string"}, "test_id": {"type": "string"}, "aria_label": {"type": "string"}, "role": {"type": "string"}, "text_anchor": {"type": "string"}, "text": {"type": "string", "description": "Alias for text_anchor"}, "name_attr": {"type": "string"}, "x": {"type": "number"}, "y": {"type": "number"}, "include_snapshot": {"type": "boolean"}, "cdp_url": {"type": "string"}}}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "browser_type",
            ToolsetId::Browser,
            "Clear existing editable text and type non-secret text into a focused or selected element (prefer `ref_id` or semantic locator). Refuses password/OTP fields (use vault_request_card / vault_fill). Warns immediately if the input is `[readonly]` or did not accept the text, and surfaces any transient alerts or newly opened autocomplete overlays inline.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "text": {"type": "string"}, "ref_id": {"type": "string", "description": "Preferred element reference from latest snapshot (e.g. 'el_1')"}, "selector": {"type": "string"}, "test_id": {"type": "string"}, "aria_label": {"type": "string"}, "role": {"type": "string"}, "text_anchor": {"type": "string"}, "name_attr": {"type": "string"}, "parameter_name_hint": {"type": "string"}, "clear_first": {"type": "boolean", "description": "Clear existing field text before typing (default true; set false to append)"}, "submit": {"type": "boolean"}, "include_snapshot": {"type": "boolean"}, "cdp_url": {"type": "string"}}, "required": ["text"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_paste_rich",
            ToolsetId::Browser,
            "Dispatch a policy-safe synthetic rich-text paste (`text` + optional `html`) into rich editors (Notion, Google Docs, ProseMirror, Slate, TipTap, contenteditable) without reading or touching the OS clipboard. Refuses sensitive password/OTP/token fields.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "text": {"type": "string", "description": "Plain-text paste payload"}, "html": {"type": "string", "description": "Optional HTML rich-text fragment to include in synthetic DataTransfer"}, "ref_id": {"type": "string", "description": "Preferred target editor reference from latest snapshot"}, "selector": {"type": "string"}, "test_id": {"type": "string"}, "aria_label": {"type": "string"}, "role": {"type": "string"}, "text_anchor": {"type": "string"}, "name_attr": {"type": "string"}, "include_snapshot": {"type": "boolean", "description": "Attach compact refreshed snapshot (default true)"}, "cdp_url": {"type": "string"}}, "required": ["text"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_dialog",
            ToolsetId::Browser,
            "Inspect (`action='status'`), accept, dismiss, or respond to a page-authored JavaScript dialog (`alert`, `confirm`, `prompt`) in the active browser tab without affecting OS/browser permission prompts.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "action": {"type": "string", "enum": ["accept", "dismiss", "status"], "description": "Optional explicit action ('status' inspects active_js_dialog without dismissing)"}, "accept": {"type": "boolean", "description": "True to accept/OK the dialog, false to dismiss/Cancel"}, "prompt_text": {"type": "string", "description": "Optional text to enter for window.prompt() dialogs"}, "include_snapshot": {"type": "boolean", "description": "Attach compact refreshed snapshot after handling dialog (default true)"}, "cdp_url": {"type": "string"}}}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_drag",
            ToolsetId::Browser,
            "Drag and drop from a `source` element/coordinate to a `target` element/coordinate in the active browser session. Prefer semantic `source`/`target` locators (`ref_id`, `selector`, `aria_label`, `role`, `text_anchor`) over raw CSS coordinates.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "source": {"type": "object", "description": "Semantic locator for drag source (`ref_id`, `selector`, `aria_label`, `role`, `text_anchor`, `test_id`, `name_attr`)"}, "target": {"type": "object", "description": "Semantic locator for drop target (`ref_id`, `selector`, `aria_label`, `role`, `text_anchor`, `test_id`, `name_attr`)"}, "source_ref_id": {"type": "string"}, "target_ref_id": {"type": "string"}, "source_selector": {"type": "string"}, "target_selector": {"type": "string"}, "from_x": {"type": "number"}, "from_y": {"type": "number"}, "to_x": {"type": "number"}, "to_y": {"type": "number"}, "include_snapshot": {"type": "boolean", "description": "Attach compact refreshed snapshot (default true)"}, "cdp_url": {"type": "string"}}}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_tabs",
            ToolsetId::Browser,
            "List, create, switch, close, adopt, or release browser tabs (including auto-adopted popup/target=_blank tabs) and manage isolated Agent TaskSpaces (`create_space`, `list_spaces`, `hand_off`, `take_over`, `finish` with `keep` policy, `popups`) backed by PageLedgerStore so user-opened tabs are never accidentally closed. On `switch`, accepts exact `tab_id`, ledger label (`p1`, `p2`), relative keyword (`latest`, `popup`, `opener`, `previous`), `url` substring, `title` substring, or 0-based `index` (omitting all switches to the latest popup). Pass optional `profile_id` (`fp_...`) on `create` / `create_space` to run inside an isolated persistent Fingerprint Profile. Returns a compact inline snapshot on `switch` and `create` (when `url` is given) and syncs the Desktop tab strip live.",
            json!({"type": "object", "properties": {"action": {"type": "string", "enum": ["list", "create", "switch", "close", "adopt", "release", "create_space", "list_spaces", "hand_off", "take_over", "finish", "popups"], "description": "Tab or TaskSpace lifecycle operation"}, "tab_id": {"type": "string", "description": "Target tab session_id, PageLedger label ('p1', 'p2'), or relative keyword ('latest', 'popup', 'opener', 'previous')"}, "session_id": {"type": "string", "description": "Alias for tab_id"}, "label": {"type": "string", "description": "Optional label or relative keyword ('latest', 'popup', 'opener', 'p2') for action='switch'"}, "title": {"type": "string", "description": "Optional tab title substring matcher for action='switch'"}, "index": {"type": "integer", "minimum": 0, "description": "Optional 0-based accessible tab index for action='switch'"}, "url": {"type": "string", "description": "Optional initial http/https URL when creating a tab/TaskSpace, OR URL substring matcher for action='switch'"}, "space_id": {"type": "string", "description": "TaskSpace identifier"}, "space_name": {"type": "string", "description": "Human-readable TaskSpace name"}, "profile_id": {"type": "string", "description": "Optional persistent Fingerprint Profile ID (fp_...) binding this tab or TaskSpace to an isolated OS/hardware fingerprint, cookie jar, and vault-sealed proxy"}, "keep": {"type": "string", "enum": ["none", "results", "all"], "description": "Tab retention policy on TaskSpace finish (user-opened tabs are ALWAYS preserved)"}, "keep_tab_ids": {"type": "array", "items": {"type": "string"}, "description": "Explicit tab IDs or ledger labels to keep open when finishing a TaskSpace"}, "reason": {"type": "string", "description": "Optional reason when handing off to the user"}, "include_snapshot": {"type": "boolean", "description": "Attach compact snapshot after switch or create with url (default true)"}}, "required": ["action"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_select_option",
            ToolsetId::Browser,
            "Select one or multiple options from a native `<select>` (including `<select multiple>` and clearing via empty `values: []`) OR a custom enterprise UI dropdown (Element UI, Ant Design, Naive UI, Arco, Radix, MUI, etc.) in ONE call. Opens the dropdown if needed, picks matching option(s) by `option`/`label`/`value`/`index` or multi-select `values`/`labels`/`indices`/`selections`, settles, and returns transient alerts plus a refreshed compact snapshot inline. ALWAYS prefer this over typing into `[readonly]` dropdown inputs.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "ref_id": {"type": "string", "description": "Preferred element reference of the select/combobox trigger (e.g. 'el_5')"}, "selector": {"type": "string"}, "test_id": {"type": "string"}, "aria_label": {"type": "string"}, "role": {"type": "string"}, "text_anchor": {"type": "string"}, "name_attr": {"type": "string"}, "option": {"type": "string", "description": "Visible option text or value to select (matched cleanly against dropdown items)"}, "label": {"type": "string", "description": "Explicit visible option label to match"}, "value": {"type": "string", "description": "Explicit option value attribute to match"}, "index": {"type": "integer", "minimum": 0, "description": "0-based option index fallback"}, "values": {"type": "array", "items": {"type": "string"}, "description": "Multi-select option values (pass empty [] to clear multi-select)"}, "labels": {"type": "array", "items": {"type": "string"}, "description": "Multi-select visible labels"}, "indices": {"type": "array", "items": {"type": "integer", "minimum": 0}, "description": "Multi-select 0-based option indices"}, "selections": {"type": "array", "items": {"type": "object"}, "description": "Structured multi-select choices ({value|label|index})"}, "include_snapshot": {"type": "boolean", "description": "Attach compact refreshed snapshot (default true)"}, "cdp_url": {"type": "string"}}}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_batch",
            ToolsetId::Browser,
            "Execute up to 15 ordered browser UI actions (`click`, `type`, `select`, `press_key`, `hover`, `scroll`, `wait`, `switch_tab`, `wait_for_popup`) in ONE fast round-trip (ideal for filling multi-field forms, clicking popup triggers + switching tabs, and clicking Save). Enforces protected-page pre/post guards with HardStopQuarantine on human takeover, micro-settles between steps, stops early on step failure, transient error/warning toast (`stop_on_toast_error`, default true), or URL navigation (`stop_on_navigation`, default true), and returns per-step results, any newly opened popups, all captured transient toast/alert messages, and a refreshed compact snapshot.",
            {
                let item_props = json!({
                    "action": {"type": "string", "enum": ["click", "type", "select", "press_key", "hover", "scroll", "wait", "switch_tab", "wait_for_popup"]},
                    "locator": {"type": "object"},
                    "ref_id": {"type": "string"},
                    "selector": {"type": "string"},
                    "test_id": {"type": "string"},
                    "aria_label": {"type": "string"},
                    "role": {"type": "string"},
                    "text_anchor": {"type": "string"},
                    "name": {"type": "string"},
                    "name_attr": {"type": "string"},
                    "text": {"type": "string"},
                    "option": {"type": "string"},
                    "label": {"type": "string"},
                    "target_id": {"type": "string"},
                    "tab_id": {"type": "string"},
                    "url": {"type": "string"},
                    "title": {"type": "string"},
                    "auto_switch": {"type": "boolean"},
                    "timeout_ms": {"type": "integer"},
                    "value": {"type": "string"},
                    "index": {"type": "integer"},
                    "key": {"type": "string"},
                    "modifiers": {"type": "array", "items": {"type": "string"}, "description": "Optional modifier keys for press_key (e.g. ['Control'], ['Meta', 'Shift'])"},
                    "submit": {"type": "boolean"},
                    "delta_x": {"type": "number"},
                    "delta_y": {"type": "number"},
                    "x": {"type": "number"},
                    "y": {"type": "number"},
                    "ms": {"type": "integer", "minimum": 10, "maximum": 3000}
                });
                json!({
                    "type": "object",
                    "properties": {
                        "session_id": {"type": "string"},
                        "actions": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": 15,
                            "items": {"type": "object", "properties": item_props, "required": ["action"]}
                        },
                        "stop_on_toast_error": {"type": "boolean", "description": "Abort remaining steps immediately if a transient error/warning toast appears (default true)"},
                        "stop_on_navigation": {"type": "boolean", "description": "Abort remaining steps if page URL changes mid-batch (default true)"},
                        "include_snapshot": {"type": "boolean", "description": "Attach compact refreshed snapshot at end (default true)"},
                        "cdp_url": {"type": "string"}
                    },
                    "required": ["actions"]
                })
            },
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_evaluate",
            ToolsetId::Browser,
            "Evaluate a short, strictly read-only JavaScript expression in an isolated read-only DOM Proxy sandbox (no `new Function`, blocks cookies, web storage, indexedDB, credentials, fetch/XHR, and password inputs; redacts secrets from output). Pass optional `ref_id` to inspect that DOM element (including inside open Shadow DOM / same-origin iframes) as `el`.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "expression": {"type": "string", "description": "Read-only JavaScript expression to evaluate inside isolated proxy sandbox (receives optional `el` when ref_id is provided)"}, "ref_id": {"type": "string", "description": "Optional element reference from latest snapshot passed into script as `el`"}, "cdp_url": {"type": "string"}}, "required": ["expression"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_screenshot",
            ToolsetId::Browser,
            "Capture a visual PNG screenshot of the active browser session (also returns `viewport_width`, `viewport_height`, `device_pixel_ratio`, and `image_width`/`image_height`). Prefer `browser_snapshot` + `ref_id` for clicking/typing; reserve screenshots for visual inspection or canvas/custom controls (do not open saved PNG files via shell/Preview).",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "full_page": {"type": "boolean"}, "output_path": {"type": "string"}, "cdp_url": {"type": "string"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "browser_press_key",
            ToolsetId::Browser,
            "Press a keyboard key or key chord (e.g. 'Enter', 'Tab', 'Escape', 'ArrowDown', 'Control+a', 'Shift+Enter') in the active browser session. Optionally pass `ref_id`, `selector`, or semantic locator fields (`text_anchor`, `aria_label`, `role`, `name`, `name_attr`, `test_id`) to focus that target before pressing, and optional `modifiers` (e.g. `[\"Control\"]`, `[\"Meta\", \"Shift\"]`). Returns active-element focus telemetry, any newly opened popups, transient alerts, and a refreshed compact snapshot inline.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "key": {"type": "string", "description": "Key name or chord (e.g. 'Enter', 'Tab', 'Escape', 'ArrowDown', 'Control+a', 'Shift+Enter')"}, "modifiers": {"type": "array", "items": {"type": "string"}, "description": "Optional modifier keys held during press (e.g. ['Control'], ['Meta', 'Shift'], ['Alt'])"}, "locator": {"type": "object", "description": "Optional nested semantic locator to focus before pressing the key"}, "ref_id": {"type": "string", "description": "Optional element reference from latest snapshot to focus before pressing the key"}, "selector": {"type": "string", "description": "Optional CSS selector to focus before pressing the key"}, "text_anchor": {"type": "string"}, "aria_label": {"type": "string"}, "role": {"type": "string"}, "name": {"type": "string"}, "name_attr": {"type": "string"}, "test_id": {"type": "string"}, "include_snapshot": {"type": "boolean"}, "cdp_url": {"type": "string"}}, "required": ["key"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_scroll",
            ToolsetId::Browser,
            "Scroll the active browser viewport by delta_x and delta_y pixels — OR pass a `ref_id`/locator to scroll that target element (or its nearest scrollable container, piercing Shadow DOM) into view, returning a refreshed compact snapshot inline.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "delta_x": {"type": "number"}, "delta_y": {"type": "number"}, "ref_id": {"type": "string", "description": "Optional element reference to scroll into view (scrolls inner scrollable containers too)"}, "selector": {"type": "string"}, "test_id": {"type": "string"}, "aria_label": {"type": "string"}, "role": {"type": "string"}, "text_anchor": {"type": "string"}, "name_attr": {"type": "string"}, "include_snapshot": {"type": "boolean"}, "cdp_url": {"type": "string"}}}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "browser_wait_for",
            ToolsetId::Browser,
            "Wait briefly (up to 30s, default 5s; or up to 180s, default 60s for `event: 'download'`) for a UI condition or browser event in the active tab: element state (`visible`, `hidden`, `attached`, `detached`), `selector_gone`, `text_contains`, `text_absent`, `url_contains`, `url_pattern` (glob `*`/`**` or `regex:`), `url_changed_from`, read-only isolated `function` predicate, or `event`: `'popup' | 'download' | 'file_chooser'` (with optional `auto_switch: true` on `event: 'popup'`). With `abort_on_toast_error` (default true), returns IMMEDIATELY if an error/warning toast fires.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "ref_id": {"type": "string"}, "selector": {"type": "string"}, "state": {"type": "string", "enum": ["visible", "hidden", "attached", "detached"], "description": "Desired element state when waiting for a locator (default 'visible')"}, "selector_gone": {"type": "string", "description": "Wait until this CSS selector disappears (e.g. loading spinner)"}, "text_contains": {"type": "string", "description": "Wait until page text or a transient toast contains this text"}, "text_absent": {"type": "string", "description": "Wait until this text disappears from page"}, "url_contains": {"type": "string"}, "url_pattern": {"type": "string", "description": "Exact URL, glob (* / **), or regex: pattern to wait for"}, "url_changed_from": {"type": "string"}, "function": {"type": "string", "description": "Read-only isolated JS predicate expression to poll until truthy"}, "expression": {"type": "string", "description": "Alias for function"}, "polling_ms": {"type": "integer", "minimum": 25, "maximum": 5000, "description": "Polling interval in milliseconds for function wait (default 150)"}, "event": {"type": "string", "enum": ["popup", "download", "file_chooser"], "description": "Wait for a live browser popup, download completion, or dynamic file chooser"}, "auto_switch": {"type": "boolean", "description": "When event='popup', automatically switch active tab to the newly opened popup (default false)"}, "test_id": {"type": "string"}, "aria_label": {"type": "string"}, "role": {"type": "string"}, "text_anchor": {"type": "string"}, "text": {"type": "string"}, "name_attr": {"type": "string"}, "timeout_ms": {"type": "integer", "minimum": 50, "maximum": 180000}, "abort_on_toast_error": {"type": "boolean", "description": "Stop waiting immediately if an error/warning toast appears (default true)"}, "include_snapshot": {"type": "boolean", "description": "Attach compact refreshed snapshot on return (default true)"}, "cdp_url": {"type": "string"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "browser_extract_text",
            ToolsetId::Browser,
            "Extract visible text from a non-sensitive element matching a `ref_id`, semantic locator, or CSS selector in the active browser session.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "ref_id": {"type": "string"}, "selector": {"type": "string"}, "test_id": {"type": "string"}, "aria_label": {"type": "string"}, "role": {"type": "string"}, "text_anchor": {"type": "string"}, "text": {"type": "string"}, "name_attr": {"type": "string"}, "output_key": {"type": "string"}, "cdp_url": {"type": "string"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "browser_request_takeover",
            ToolsetId::Browser,
            "Pause AI browser automation, show a live interactive browser handoff banner, and wait for the user to complete steps that genuinely require human action (QR login, sign-in, 2FA/CAPTCHA, payment/checkout, hardware/OS permission prompts, or explicit user-requested final confirmation), then resume with refreshed live DOM state. When Full Access is enabled, do NOT call this for routine form fields, file uploads, or standard upload-agreement checkboxes.",
            json!({"type": "object", "properties": {"session_id": {"type": "string", "description": "Optional browser session_id (defaults to active browser tab)"}, "reason": {"type": "string", "description": "Clear, concise explanation of what the user should complete in the browser"}, "sensitive": {"type": "boolean", "description": "Optional (default false): set true ONLY for high-risk or irreversible sensitive actions (e.g. final publish, deletion, account security change); leave false for routine assistance/handoff"}, "wait_for_finish": {"type": "boolean", "description": "Default true: suspend until the user clicks 'I'm done' / '我已完成' and return refreshed live URL & DOM so you continue seamlessly in the same turn. Only set false if you intentionally want to finish the turn immediately."}, "record_checkpoint": {"type": "boolean"}}, "required": ["reason"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_health",
            ToolsetId::Browser,
            "Inspect live built-in browser tab & engine health (detects renderer crashes, load errors, blocking JS dialogs, frame/paint freezes, or hung CEF engine) and execute self-healing recovery actions (`inspect`, `reload`, `hard_reload`, `dismiss_dialog`, `restart_tab`, `restart_engine`).",
            json!({"type": "object", "properties": {"session_id": {"type": "string", "description": "Optional browser session_id (defaults to active browser tab)"}, "action": {"type": "string", "enum": ["inspect", "reload", "hard_reload", "dismiss_dialog", "restart_tab", "restart_engine"], "description": "Health action to execute (default 'inspect')"}}}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "distill_browser_script_app",
            ToolsetId::Browser,
            "Compile the recorded browser action trace into a validated, secret-free, deterministic AutomationScriptApp that can replay without LLM inference.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "name": {"type": "string"}, "description": {"type": "string"}, "category": {"type": "string"}, "slug": {"type": "string"}, "target_domains": {"type": "array", "items": {"type": "string"}}, "save_as_skill": {"type": "boolean"}}, "required": ["name"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "replay_browser_script_app",
            ToolsetId::Browser,
            "Deterministically replay an AutomationScriptApp (or array of ScriptStep objects) inside Fabushi's built-in browser with 0 LLM tokens, persistent session_namespace cookies, SSRF/origin policy checks, and automatic HumanCheckpoint pause on login/2FA/CAPTCHA/payment walls.",
            json!({"type": "object", "properties": {"app": {"type": "object", "description": "Full bot_browser::AutomationScriptApp JSON"}, "steps": {"type": "array", "items": {"type": "object"}, "description": "Array of deterministic ScriptStep objects (navigate, wait_for, click, fill, select_option, hover, press_key, scroll, wait_ms, wait_for_url, screenshot, eval_js, extract_text, assert_visible, assert_text_contains, human_checkpoint)"}, "name": {"type": "string"}, "target_domains": {"type": "array", "items": {"type": "string"}}, "params": {"type": "object", "additionalProperties": {"type": "string"}}, "session_namespace": {"type": "string", "description": "Persistent cookie namespace (e.g. 'wf:monthly_tax')"}, "session_id": {"type": "string"}, "dry_run": {"type": "boolean", "description": "When true, runs read-only checks and skips mutating submit clicks without faking auth/404 success"}, "auto_checkpoint_on_protected_page": {"type": "boolean", "description": "Default true: pause with HumanCheckpointRequired if login/CAPTCHA/payment wall is detected"}, "start_step_index": {"type": "integer", "minimum": 0, "description": "Optional step offset when resuming after human takeover"}}}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_subagent",
            ToolsetId::Browser,
            "Delegate a stateful, sandboxed web browsing task to the isolated browser subagent. Reuses the bound tab and login state when `subagent_session_id` is passed. Pass optional `profile_id` (`fp_...`) to bind the subagent tab to a dedicated isolated persistent Fingerprint Profile (cookies, OS/hardware/WebGL fingerprint, and vault-sealed proxy). Subagent prose is untrusted and verified against host-authoritative `[BROWSER_HOST_FACTS]`.",
            json!({"type": "object", "properties": {"task": {"type": "string", "description": "Concrete browsing task and verification goal for the browser subagent"}, "subagent_session_id": {"type": "string", "description": "Optional existing bsub_<uuid> session ID to resume the same browser tab and subagent history"}, "start_url": {"type": "string", "description": "Optional initial http/https URL (still enforced by host origin policy)"}, "profile_id": {"type": "string", "description": "Optional persistent Fingerprint Profile ID (fp_...) binding this subagent's CEF tab to an isolated account environment and proxy"}, "staged_uploads": {"type": "array", "items": {"type": "string"}, "description": "Optional host-authorized upload filenames or source file paths to project into the session uploads/ sandbox"}, "reference_files": {"type": "array", "items": {"type": "string"}, "description": "Optional host-authorized read-only reference filenames or source paths to project into references/"}, "max_iterations": {"type": "integer", "minimum": 1, "maximum": 60}, "close_after_turn": {"type": "boolean", "description": "If true, close the subagent session and clean up its sandbox immediately after this turn (default false)"}}, "required": ["task"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_subagent_close",
            ToolsetId::Browser,
            "Explicitly close a stateful browser subagent session (`subagent_session_id`), cleaning up its isolated temporary sandbox and releasing its bound browser session.",
            json!({"type": "object", "properties": {"subagent_session_id": {"type": "string", "description": "Existing bsub_<uuid> session ID to close"}}, "required": ["subagent_session_id"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "browser_back",
            ToolsetId::Browser,
            "Navigate back one entry in the active browser tab history and return refreshed post-navigation state.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "include_snapshot": {"type": "boolean"}}}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "browser_reload",
            ToolsetId::Browser,
            "Reload the active browser tab and return refreshed post-navigation state.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "include_snapshot": {"type": "boolean"}}}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "browser_select",
            ToolsetId::Browser,
            "Select one or multiple options from a native `<select>` or custom dropdown by `ref_id` / semantic locator and `option`/`label`/`value`/`index` or multi-select `values`/`labels`/`indices`/`selections`.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "ref_id": {"type": "string"}, "selector": {"type": "string"}, "test_id": {"type": "string"}, "aria_label": {"type": "string"}, "role": {"type": "string"}, "text_anchor": {"type": "string"}, "name": {"type": "string"}, "name_attr": {"type": "string"}, "option": {"type": "string"}, "label": {"type": "string"}, "value": {"type": "string"}, "index": {"type": "integer", "minimum": 0}, "values": {"type": "array", "items": {"type": "string"}}, "labels": {"type": "array", "items": {"type": "string"}}, "indices": {"type": "array", "items": {"type": "integer", "minimum": 0}}, "selections": {"type": "array", "items": {"type": "object"}}, "include_snapshot": {"type": "boolean"}}}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_wait",
            ToolsetId::Browser,
            "Wait briefly (up to 30s; or up to 180s for `event: 'download'`) for a DOM locator state (`visible`/`hidden`/`attached`/`detached`), UI condition (`selector_gone`, `text_contains`, `text_absent`, `url_contains`, `url_pattern`, `url_changed_from`), isolated `function` predicate, or `event` (`popup`/`download`/`file_chooser`).",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "ref_id": {"type": "string"}, "selector": {"type": "string"}, "state": {"type": "string", "enum": ["visible", "hidden", "attached", "detached"]}, "selector_gone": {"type": "string"}, "text_contains": {"type": "string"}, "text_absent": {"type": "string"}, "url_contains": {"type": "string"}, "url_pattern": {"type": "string"}, "url_changed_from": {"type": "string"}, "function": {"type": "string"}, "expression": {"type": "string"}, "polling_ms": {"type": "integer", "minimum": 25, "maximum": 5000}, "event": {"type": "string", "enum": ["popup", "download", "file_chooser"]}, "test_id": {"type": "string"}, "aria_label": {"type": "string"}, "role": {"type": "string"}, "text_anchor": {"type": "string"}, "text": {"type": "string"}, "name": {"type": "string"}, "name_attr": {"type": "string"}, "timeout_ms": {"type": "integer", "minimum": 50, "maximum": 180000}, "abort_on_toast_error": {"type": "boolean"}, "include_snapshot": {"type": "boolean"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "browser_upload_file",
            ToolsetId::Browser,
            "Upload one or more workspace/host-validated (or subagent `uploads/`-staged) files directly from disk to a `<input type=\"file\">` element (including Shadow DOM/iframe inputs), via HTML5 drag-and-drop (`drop: true`), or via intercepted dynamic `FileChooser` (`use_file_chooser: true`, arming interception before clicking). Streams directly from disk up to 2 GiB per file (4 GiB total per call, max 8 files) while preserving original filenames — upload original videos/media directly without re-encoding to 25 MiB.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "ref_id": {"type": "string"}, "selector": {"type": "string"}, "test_id": {"type": "string"}, "aria_label": {"type": "string"}, "name_attr": {"type": "string"}, "filename": {"type": "string", "description": "Single-segment sandbox filename (or workspace-relative filename/path for main Bot)"}, "file_path": {"type": "string", "description": "Validated local/workspace file path to stage and upload directly from disk up to 2 GiB (main Bot only; subagent must pass single-segment uploads/ filenames)"}, "files": {"type": "array", "items": {"type": "string"}, "description": "List of filenames/paths to upload (up to 8 files, 2 GiB/file, 4 GiB total)"}, "drop": {"type": "boolean", "description": "Dispatch sandboxed files via HTML5 drag-drop onto the target dropzone"}, "use_file_chooser": {"type": "boolean", "description": "Arm FileChooser interception BEFORE clicking the locator and attach sandboxed files"}, "timeout_ms": {"type": "integer", "minimum": 100, "maximum": 30000, "description": "Timeout for dynamic FileChooser interception (default 5000)"}}}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "browser_download",
            ToolsetId::Browser,
            "Download a non-executable file (up to 256 MiB, 180s streaming timeout) into the isolated browser sandbox or workspace `downloads/` directory with SSRF/companion-origin protection, dangerous-executable blocking, and SHA-256 verification. Supports 3 modes: (1) pass a download button's `ref_id`/locator for atomic click-and-download; (2) pass `url` (public `http(s):`, `blob:`, or `data:` — automatically falls back to authenticated browser-context download on 401/403/login redirect without exposing cookies); or (3) pass `wait_for_browser_download: true` to await an active browser-initiated download.",
            json!({"type": "object", "properties": {"url": {"type": "string", "description": "http(s), blob:, or data: URL to download (automatically uses authenticated browser session for blob:/data: or 401/403 URLs)"}, "filename": {"type": "string", "description": "Optional single-segment filename (e.g. 'demo.mp4' or 'project.zip'); sanitized automatically"}, "ref_id": {"type": "string", "description": "Download button element reference from latest snapshot for atomic click-and-download"}, "locator": {"type": "object", "description": "Optional semantic locator object for atomic click-and-download"}, "selector": {"type": "string"}, "test_id": {"type": "string"}, "aria_label": {"type": "string"}, "role": {"type": "string"}, "text_anchor": {"type": "string"}, "name_attr": {"type": "string"}, "wait_for_browser_download": {"type": "boolean", "description": "When true, wait for an active browser-triggered download (via backend.wait_for_download) instead of direct HTTP GET"}, "timeout_ms": {"type": "integer", "minimum": 100, "maximum": 180000, "description": "Timeout when waiting for a browser-triggered download (default 60000, max 180000)"}, "session_id": {"type": "string"}}}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "read_reference_file",
            ToolsetId::Browser,
            "Read a read-only reference file from the browser subagent session `references/` sandbox by single-segment filename. Strictly prohibited from reading `uploads/` or any external host path.",
            json!({"type": "object", "properties": {"filename": {"type": "string", "description": "Single-segment filename inside references/"}, "path": {"type": "string", "description": "Alias for filename (must remain strictly inside references/)"}, "max_bytes": {"type": "integer", "minimum": 1, "maximum": 262144}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "vault_list",
            ToolsetId::Browser,
            "List non-secret credential metadata (credential_id, origin, account_hint, has_totp, reuse_policy) stored in the Vault for the active page's true origin. Never returns plaintext secrets.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "vault_request_card",
            ToolsetId::Browser,
            "Emit a local-only GPUI secure login card so the user can enter username, password, and optional TOTP secret directly into the encrypted Vault without revealing secrets to the AI.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "task_id": {"type": "string"}, "site_title": {"type": "string"}, "username_selector": {"type": "string"}, "password_selector": {"type": "string"}, "totp_selector": {"type": "string"}, "submit_selector": {"type": "string"}, "selectors": {"type": "object", "properties": {"username_selector": {"type": "string"}, "password_selector": {"type": "string"}, "totp_selector": {"type": "string"}, "submit_selector": {"type": "string"}}}}, "required": ["username_selector", "password_selector"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "vault_fill",
            ToolsetId::Browser,
            "Atomically decrypt and inject Vault credentials (plus optional auto-computed TOTP) directly via CDP Input.insertText after strict origin verification and reuse confirmation. Never exposes secrets to the AI.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "task_id": {"type": "string"}, "credential_id": {"type": "string"}, "username_selector": {"type": "string"}, "password_selector": {"type": "string"}, "totp_selector": {"type": "string"}, "submit_selector": {"type": "string"}, "selectors": {"type": "object", "properties": {"username_selector": {"type": "string"}, "password_selector": {"type": "string"}, "totp_selector": {"type": "string"}, "submit_selector": {"type": "string"}}}}, "required": ["credential_id", "username_selector", "password_selector"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "human_assist_qr",
            ToolsetId::Browser,
            "Crop a login QR code element, display it directly on an inline GPUI card AND in the synchronized built-in browser preview, silently refresh every 3s, and resolve automatically when the page redirects or auth cookies appear.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "task_id": {"type": "string"}, "qr_selector": {"type": "string"}, "success_url_contains": {"type": "string"}, "auth_cookie_names": {"type": "array", "items": {"type": "string"}}}, "required": ["qr_selector"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "human_assist_click",
            ToolsetId::Browser,
            "Crop a captcha or verification element, display it on a local GPUI click card, wait for user clicks, and dispatch scaled page coordinates.",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}, "task_id": {"type": "string"}, "target_selector": {"type": "string"}, "instruction": {"type": "string"}, "max_clicks": {"type": "integer", "minimum": 1, "maximum": 16}}, "required": ["target_selector", "instruction"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        // 6. Audio, Voice, Vision, ImageGen, VideoGen (6)
        HermesToolSpec::new(
            "text_to_speech",
            ToolsetId::AudioTts,
            "Synthesize spoken audio via a configured remote TTS provider (OpenAI / ElevenLabs / custom TTS endpoint). Fails honestly if no real provider is configured.",
            json!({"type": "object", "properties": {"text": {"type": "string"}, "provider": {"type": "string", "enum": ["auto", "openai", "elevenlabs", "edge"]}, "voice": {"type": "string"}, "sample_rate": {"type": "integer"}, "output_path": {"type": "string"}}, "required": ["text"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "speech_to_text",
            ToolsetId::AudioStt,
            "Transcribe audio files via configured STT providers (OpenAI/Groq Whisper, custom STT endpoint, Gemini/Vertex multimodal audio, or installed local Whisper CLI). Fails honestly if no real provider is configured.",
            json!({"type": "object", "properties": {"audio_path": {"type": "string"}, "audio_base64": {"type": "string"}, "provider": {"type": "string", "enum": ["auto", "openai", "whisper", "groq", "gemini", "vertex", "multimodal", "local"]}, "language": {"type": "string"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "voice_session",
            ToolsetId::Voice,
            "Inspect or transition full-duplex Voice / Talk Mode session state and VAD audio buffer.",
            json!({"type": "object", "properties": {"action": {"type": "string", "enum": ["status", "start", "barge_in", "resume", "close"]}}, "required": ["action"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "vision_analyze",
            ToolsetId::Vision,
            "Analyze local or remote images by dispatching the image payload to a configured multimodal vision model. Fails honestly if no real vision model is configured.",
            json!({"type": "object", "properties": {"prompt": {"type": "string"}, "image_path": {"type": "string"}, "image_base64": {"type": "string"}, "image_url": {"type": "string"}, "detail": {"type": "string", "enum": ["low", "high", "auto"]}, "model": {"type": "string"}}, "required": ["prompt"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "image_generate",
            ToolsetId::ImageGen,
            "Generate an image asset via a configured remote image generation provider API. Fails honestly if no real provider is configured.",
            json!({"type": "object", "properties": {"prompt": {"type": "string"}, "size": {"type": "string"}, "provider": {"type": "string", "enum": ["auto", "openai"]}, "format": {"type": "string", "enum": ["png", "webp", "jpeg"]}, "output_path": {"type": "string"}}, "required": ["prompt"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "video_generate",
            ToolsetId::VideoGen,
            "Generate a video asset via a configured remote video generation provider API. Fails honestly if no real provider is configured.",
            json!({"type": "object", "properties": {"prompt": {"type": "string"}, "duration_secs": {"type": "integer"}, "resolution": {"type": "string"}, "provider": {"type": "string"}, "output_path": {"type": "string"}}, "required": ["prompt"]}),
            ToolRiskLevel::Low,
            false,
        ),
        // 7. Subagents & Cron (2)
        HermesToolSpec::new(
            "delegate_task",
            ToolsetId::Subagents,
            "Spawn depth-bounded concurrent subagents with isolated toolsets, lineage tracking, and synthesized results.",
            json!({"type": "object", "properties": {"task": {"type": "string"}, "role": {"type": "string"}, "toolsets": {"type": "array", "items": {"type": "string"}}, "model": {"type": "string"}, "tasks": {"type": "array", "items": {"type": "object", "properties": {"id": {"type": "string"}, "role": {"type": "string"}, "prompt": {"type": "string"}, "toolsets": {"type": "array", "items": {"type": "string"}}}, "required": ["prompt"]}}, "max_concurrent": {"type": "integer", "minimum": 1, "maximum": 16}, "max_depth": {"type": "integer", "minimum": 1, "maximum": 8}}}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            SAND_SEND_TO_AGENT_TOOL_NAME,
            ToolsetId::Subagents,
            "Asynchronously send a message or handoff request to another teammate Fabushi bot or group chat by agent_id or @username.",
            json!({"type": "object", "properties": {"targetId": {"type": "string", "description": "Target agent_id, @username, or group id"}, "message": {"type": "string", "description": "Actionable instructions or summary for the target agent"}, "priority": {"type": "boolean", "description": "Interrupt non-user background work on the target agent"}}, "required": ["targetId", "message"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            SAND_CREATE_AGENT_TOOL_NAME,
            ToolsetId::Subagents,
            "Create a new dedicated Fabushi teammate bot with isolated profile, memory, and skills.",
            json!({"type": "object", "properties": {"name": {"type": "string"}, "description": {"type": "string"}, "avatarShape": {"type": "string"}, "avatarColor": {"type": "string"}}, "required": ["name", "description"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            SAND_UPDATE_AGENT_TOOL_NAME,
            ToolsetId::Subagents,
            "Update a Fabushi bot's profile identity (name, description, avatarShape, avatarColor).",
            json!({"type": "object", "properties": {"targetId": {"type": "string", "description": "Optional target agent_id (defaults to self)"}, "name": {"type": "string"}, "description": {"type": "string"}, "avatarShape": {"type": "string"}, "avatarColor": {"type": "string"}}}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "group_workspace_list",
            ToolsetId::Subagents,
            "List all shared keys and artifacts stored in the current group room's SharedGroupWorkspace.",
            json!({"type": "object", "properties": {"chat_id": {"type": "integer", "description": "Optional group chat_id (defaults to active chat context)"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "group_workspace_read",
            ToolsetId::Subagents,
            "Read a structured artifact, plan, or note by key from the group room's SharedGroupWorkspace.",
            json!({"type": "object", "properties": {"key": {"type": "string", "description": "Workspace key to read"}, "chat_id": {"type": "integer", "description": "Optional group chat_id (defaults to active chat context)"}}, "required": ["key"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "group_workspace_write",
            ToolsetId::Subagents,
            "Write or update a structured artifact, plan, or note in the group room's SharedGroupWorkspace with optional optimistic revision checking.",
            json!({"type": "object", "properties": {"key": {"type": "string", "description": "Workspace key to create or update"}, "value": {"description": "Structured JSON value (object, array, string, number, boolean) to store"}, "expected_revision": {"type": "integer", "minimum": 0, "description": "Optional optimistic lock revision"}, "chat_id": {"type": "integer", "description": "Optional group chat_id (defaults to active chat context)"}}, "required": ["key", "value"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "workflow_manage",
            ToolsetId::Cronjob,
            "Authoritative Fabushi code-first automation plugin & scheduler tool. Every workflow is a reusable automation plugin package (with optional mounted Companion Bot and interactive Mini-App UI) — prefer concise executable code (`mode='script'` with PEP 723 Python/Node/Shell, `mode='browser_script'`, `mode='computer_script'`) over multi-node graphs. Create, update (including mounting/changing `owner_bot_id`), validate, preview schedules, test-run (`run_now` with `dry_run: true|false`), pause, resume, delete, inspect run traces, resume human checkpoints (`resume_checkpoint`), or crystallize any workflow into a standard `.zip` Fabushi plugin (`package_plugin` / `distill_to_plugin` with automatic Mini-App `ui/web/index.html` generation, `companion_bot_username`, `skill_markdown`, `ui_html`, `ui_schema`, and `install: true`). Supports standardized `fabushi.automation/v1` zero-token scripts (PEP 723 `# /// script`, `$FABUSHI_INPUT`/`$FABUSHI_OUTPUT`/`$FABUSHI_STATE_FILE`, exit codes `0` success / `10` clean no-op skip / `20` human takeover checkpoint, mandatory dry-run before enabling unattended schedules) or scheduled AI prompts (`mode='ai_prompt'` / `'hybrid_workflow'`). ALWAYS use this instead of external OS timers (`launchctl`/`crontab`/`schtasks`/`systemd`).",
            serde_json::from_str(
                r#"{"type":"object","properties":{"action":{"type":"string","enum":["create","update","get","list","delete","validate","preview_schedule","run_now","pause","resume","runs","run_detail","resume_checkpoint","package_plugin","distill_to_plugin"]},"workflow_id":{"type":"string"},"id":{"type":"string"},"run_id":{"type":"string"},"name":{"type":"string"},"description":{"type":"string"},"mode":{"type":"string","enum":["script","browser_script","computer_script","workflow","hybrid_workflow","ai_prompt"],"description":"Use 'script', 'browser_script', 'computer_script', or 'workflow' for strictly 0-LLM-token internal execution; use 'hybrid_workflow' or 'ai_prompt' when scheduled AI reasoning/tools are needed."},"execution_mode":{"type":"string","description":"Alias for mode."},"prompt":{"type":"string","description":"Prompt template executed by the owning bot on schedule for mode='ai_prompt'."},"model":{"type":"string","description":"Optional LLM model override for mode='ai_prompt' or 'hybrid_workflow'."},"max_tokens":{"type":"integer","minimum":1,"maximum":128000},"interpreter":{"type":"string","enum":["python3","node","sh","bash"],"description":"Script interpreter when using inline_script in mode='script'."},"inline_script":{"type":"string","description":"Standard fabushi.automation/v1 script source (supports PEP 723 # /// script headers for Python, $FABUSHI_INPUT/$FABUSHI_OUTPUT/$FABUSHI_STATE_FILE, exit codes 0=ok/10=skip/20=human takeover)."},"script_program":{"type":"string"},"script_args":{"type":"array","items":{"type":"string"}},"script_cwd":{"type":"string"},"env":{"type":"object","additionalProperties":{"type":"string"}},"timeout_secs":{"type":"integer","minimum":1,"maximum":600},"browser_app":{"type":"object","description":"Full bot_browser::AutomationScriptApp JSON for mode='browser_script'."},"browser_steps":{"type":"array","items":{"type":"object"},"description":"Array of deterministic ScriptStep objects for mode='browser_script'."},"session_namespace":{"type":"string","description":"Persistent built-in browser cookie namespace (e.g. 'tax_portal')."},"auto_checkpoint_on_protected_page":{"type":"boolean","description":"Default true: auto-pause with HumanCheckpoint on login/CAPTCHA/payment walls."},"computer_app":{"type":"object","description":"Full fabushi_harness::ComputerScriptApp JSON for mode='computer_script' (0 LLM tokens)."},"computer_steps":{"type":"array","items":{"type":"object"},"description":"Array of deterministic ComputerStep objects for mode='computer_script' (0 LLM tokens)."},"target_app":{"type":"string","description":"Target desktop/software application name for mode='computer_script' (e.g. 'WeChat', 'Excel', 'Safari')."},"computer_node_id":{"type":"string","description":"Optional bound computer node_id for mode='computer_script'."},"auto_checkpoint_on_blocked":{"type":"boolean","description":"Default true: auto-pause with HumanCheckpoint when kill-switch/screen-lock/permission blocks computer_script."},"parameter_specs":{"type":"array","items":{"type":"object"},"description":"Optional typed ComputerParameter specs for mode='computer_script'."},"params":{"type":"object","additionalProperties":{"type":"string"}},"workflow_json":{"type":"object","description":"Full fabushi_harness::DurableWorkflow JSON for mode='workflow' or 'hybrid_workflow'."},"self_heal":{"description":"Optional SelfHealPolicy object ({enabled, require_approval, max_attempts}) or boolean."},"schedule_cron":{"type":"string","description":"5-field cron (e.g. '0 9 1 * *'), macro ('@monthly','@daily','@weekly','@hourly'), or '@every 30m'."},"schedule":{"type":"string","description":"Alias for schedule_cron."},"timezone":{"type":"string","description":"IANA timezone (e.g. 'Asia/Shanghai', 'America/New_York', 'UTC')."},"interval_secs":{"type":"integer","minimum":1},"delay_secs":{"type":"integer","minimum":1,"description":"One-shot delayed execution in seconds from now (computes ScheduleSpec::OnceAt automatically)."},"run_at_ms":{"type":"integer","description":"One-shot execution timestamp in Unix epoch milliseconds."},"clear_schedule":{"type":"boolean"},"target_chat_id":{"type":"integer","description":"Target chat ID where scheduled outcomes/checkpoints are delivered (defaults to active chat)."},"deliver_to_chat":{"type":"boolean","description":"Deliver scheduled run results/checkpoints back into target_chat_id (defaults true for scheduled workflows in a chat)."},"clear_target_chat":{"type":"boolean"},"misfire_policy":{"type":"string","enum":["run_once_on_wake","skip"],"description":"Default 'run_once_on_wake' so sleeping laptops catch up once on wake."},"misfire_grace_secs":{"type":"integer","minimum":60},"enabled":{"type":"boolean"},"enabled_only":{"type":"boolean"},"owner_bot_id":{"type":"string","description":"Mounted Companion Bot ID or @username bound to this automation plugin."},"companion_bot_user_id":{"type":"integer","description":"Optional numeric Companion Bot user ID embedded into packaged .zip manifest."},"companion_bot_username":{"type":"string","description":"Optional Companion Bot @username embedded into packaged .zip manifest."},"auto_generate_miniapp_ui":{"type":"boolean","description":"Default true when packaging: auto-synthesizes a zero-dependency interactive Mini-App ui/web/index.html if custom ui_html/ui_schema are omitted."},"dry_run":{"type":"boolean","description":"For run_now: runs fail-closed validation/dry-run with FABUSHI_WORKFLOW_DRY_RUN=1, browser dry_run=true, computer preflight, or LLM provider readiness check."},"inputs":{"type":"object"},"decision":{"type":"string","enum":["approve","reject","takeover_completed","event_received","sleep_elapsed"]},"resume_step_index":{"type":"integer","minimum":0},"payload":{"type":"object"},"reason":{"type":"string"},"count":{"type":"integer","minimum":1,"maximum":20},"limit":{"type":"integer","minimum":1,"maximum":100},"skill_markdown":{"type":"string","description":"Optional SKILL.md content bundled when action='package_plugin'/'distill_to_plugin'."},"ui_html":{"type":"string","description":"Optional ui/web/index.html dashboard bundled when action='package_plugin'/'distill_to_plugin'."},"ui_schema":{"type":"object","description":"Optional ui/schema.json declarative UI bundled when action='package_plugin'/'distill_to_plugin'."},"out_path":{"type":"string","description":"Optional output .zip file path inside workspace or workflows export dir."},"install":{"type":"boolean","description":"When true with action='package_plugin', installs the .zip plugin locally and syncs its automations."}},"required":["action"]}"#,
            )
            .expect("valid workflow_manage schema"),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "distill_automation_workflow",
            ToolsetId::Cronjob,
            "Crystallize (沉淀) proven Web (`browser_*`), Desktop/Software (`computer_*`), or code-first script automation (`inline_script` following `fabushi.automation/v1` with PEP 723, `$FABUSHI_INPUT`/`$FABUSHI_OUTPUT`/`$FABUSHI_STATE_FILE`, and `0`/`10`/`20` exit codes) into a reusable, strictly 0-Token Fabushi Automation Plugin package. Optionally saves (`save: true`, enforcing mandatory dry-run before enabling scheduled scripts), dry-runs (`dry_run: true`), schedules (`schedule_cron`/`interval_secs`/`delay_secs`/`run_at_ms`), mounts a Companion Bot (`companion_bot_username`/`companion_bot_user_id`), and one-click packages/installs as a standard `.zip` Fabushi plugin with an interactive Mini-App page (`package_plugin: true`, `install_plugin: true`, `auto_generate_miniapp_ui: true` by default).",
            serde_json::from_str(
                r#"{"type":"object","properties":{"name":{"type":"string","description":"Human-readable name for the crystallized 0-Token automation plugin."},"workflow_id":{"type":"string"},"description":{"type":"string"},"session_id":{"type":"string","description":"Optional source session ID for trace condensation (defaults to current session)."},"from_session_trace":{"type":"boolean","description":"Read verified session computer_*/browser_* traces (defaults true when no explicit segments/steps are provided)."},"segments":{"type":"array","items":{"type":"object"},"description":"Optional explicit array of DistillSegment objects (kind: 'browser'|'computer'|'script'|'http'|'tool'|'sleep')."},"computer_app":{"type":"object"},"computer_steps":{"type":"array","items":{"type":"object"}},"target_app":{"type":"string"},"computer_node_id":{"type":"string"},"auto_checkpoint_on_blocked":{"type":"boolean"},"browser_app":{"type":"object"},"browser_steps":{"type":"array","items":{"type":"object"}},"target_domains":{"type":"array","items":{"type":"string"}},"session_namespace":{"type":"string"},"auto_checkpoint_on_protected_page":{"type":"boolean"},"interpreter":{"type":"string","enum":["python3","node","sh","bash"]},"inline_script":{"type":"string","description":"Standard fabushi.automation/v1 script source (PEP 723 + $FABUSHI_INPUT/$FABUSHI_OUTPUT/$FABUSHI_STATE_FILE + exit codes 0/10/20)."},"script_program":{"type":"string"},"script_args":{"type":"array","items":{"type":"string"}},"script_cwd":{"type":"string"},"env":{"type":"object","additionalProperties":{"type":"string"}},"timeout_secs":{"type":"integer","minimum":1,"maximum":600},"parameters":{"type":"object","additionalProperties":{"type":"string"},"description":"Shared default parameters merged into distilled Browser/Computer segments."},"params":{"type":"object","additionalProperties":{"type":"string"}},"parameter_specs":{"type":"array","items":{"type":"object"}},"self_heal":{"description":"Optional SelfHealPolicy object or boolean."},"save":{"type":"boolean","description":"When true, persists the distilled 0-Token workflow into FabushiWorkflowService immediately."},"dry_run":{"type":"boolean","description":"When true, immediately executes a fail-closed dry-run verification at 0 LLM tokens."},"package_plugin":{"type":"boolean","description":"When true, packages the distilled automation into a standard .zip Fabushi plugin archive."},"distill_to_plugin":{"type":"boolean","description":"Alias for package_plugin."},"install_plugin":{"type":"boolean","description":"When true, installs the packaged .zip plugin locally and syncs its automations."},"auto_generate_miniapp_ui":{"type":"boolean","description":"Default true when packaging: auto-synthesizes a zero-dependency interactive Mini-App ui/web/index.html if custom ui_html/ui_schema are omitted."},"companion_bot_user_id":{"type":"integer","description":"Optional numeric Companion Bot user ID embedded into packaged .zip manifest."},"companion_bot_username":{"type":"string","description":"Optional Companion Bot @username embedded into packaged .zip manifest."},"skill_markdown":{"type":"string","description":"Optional SKILL.md markdown bundled into the .zip plugin."},"ui_html":{"type":"string","description":"Optional ui/web/index.html dashboard bundled into the .zip plugin."},"ui_schema":{"type":"object","description":"Optional ui/schema.json declarative UI bundled into the .zip plugin."},"out_path":{"type":"string","description":"Optional output .zip file path inside workspace or workflows export dir."},"schedule_cron":{"type":"string"},"schedule":{"type":"string"},"timezone":{"type":"string"},"interval_secs":{"type":"integer","minimum":1},"delay_secs":{"type":"integer","minimum":1},"run_at_ms":{"type":"integer"},"misfire_policy":{"type":"string","enum":["run_once_on_wake","skip"]},"misfire_grace_secs":{"type":"integer","minimum":60},"target_chat_id":{"type":"integer"},"deliver_to_chat":{"type":"boolean"},"enabled":{"type":"boolean"}},"required":["name"]}"#,
            )
            .expect("valid distill_automation_workflow schema"),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "cronjob_manage",
            ToolsetId::Cronjob,
            "Create, list, pause, resume, delete, preview, inspect history, or run scheduled jobs now. Routes zero-token script/browser/computer/workflow jobs, one-shot `delay_secs`/`run_at_ms` reminders, and AI scheduled routines directly into FabushiWorkflowService while preserving backward compatibility for legacy cron IDs. Prefer `workflow_manage` or `distill_automation_workflow` for rich multi-step workflows, dry-run testing, and checkpoint resume.",
            serde_json::from_str(
                r#"{"type":"object","properties":{"action":{"type":"string","enum":["create","list","get","pause","resume","delete","run_now","history","preview"]},"id":{"type":"string"},"workflow_id":{"type":"string"},"name":{"type":"string"},"description":{"type":"string"},"schedule":{"type":"string"},"schedule_cron":{"type":"string"},"timezone":{"type":"string"},"interval_secs":{"type":"integer","minimum":1},"delay_secs":{"type":"integer","minimum":1,"description":"One-shot delayed execution in seconds from now."},"run_at_ms":{"type":"integer"},"prompt":{"type":"string"},"mode":{"type":"string","enum":["ai_prompt","zero_token_script","zero_token_workflow","script","browser_script","computer_script","workflow","hybrid_workflow"]},"execution_mode":{"type":"string","enum":["ai_prompt","zero_token_script","zero_token_workflow","script","browser_script","computer_script","zero_token_computer","workflow","hybrid_workflow"],"description":"Use 'zero_token_script', 'browser_script', 'computer_script', or 'zero_token_workflow' to run deterministically with 0 LLM tokens."},"interpreter":{"type":"string","enum":["python3","node","sh","bash"]},"inline_script":{"type":"string"},"script_program":{"type":"string","description":"Executable for zero_token_script mode (e.g. 'python3', 'sh', 'bash')."},"script_args":{"type":"array","items":{"type":"string"},"description":"Arguments passed to script_program."},"script_cwd":{"type":"string","description":"Optional working directory for script execution."},"env":{"type":"object","additionalProperties":{"type":"string"}},"timeout_secs":{"type":"integer","minimum":1,"maximum":600},"browser_app":{"type":"object"},"browser_steps":{"type":"array","items":{"type":"object"}},"computer_app":{"type":"object"},"computer_steps":{"type":"array","items":{"type":"object"}},"target_app":{"type":"string"},"computer_node_id":{"type":"string"},"params":{"type":"object","additionalProperties":{"type":"string"}},"workflow_json":{"type":"object","description":"Full fabushi_harness::DurableWorkflow JSON for multi-step zero-token workflows."},"self_heal":{},"misfire_policy":{"type":"string","enum":["run_once_on_wake","skip"]},"misfire_grace_secs":{"type":"integer","minimum":60},"dry_run":{"type":"boolean"},"target_chat_id":{"type":"integer"},"deliver_to_chat":{"type":"boolean"},"model":{"type":"string"},"max_tokens":{"type":"integer","minimum":1,"maximum":128000}},"required":["action"]}"#,
            )
            .expect("valid cronjob_manage schema"),
            ToolRiskLevel::Medium,
            false,
        ),
        // 8. All 14 Kanban Tools (14)
        HermesToolSpec::new(
            "kanban_list_boards",
            ToolsetId::Kanban,
            "List all Kanban boards.",
            json!({"type": "object", "properties": {}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "kanban_create_board",
            ToolsetId::Kanban,
            "Create a new Kanban board with customizable columns.",
            json!({"type": "object", "properties": {"name": {"type": "string"}, "description": {"type": "string"}, "columns": {"type": "array", "items": {"type": "string"}}}, "required": ["name"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_get_board",
            ToolsetId::Kanban,
            "Get a Kanban board with its columns and cards.",
            json!({"type": "object", "properties": {"board_id": {"type": "string"}}, "required": ["board_id"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "kanban_create_card",
            ToolsetId::Kanban,
            "Create a new card on a Kanban board.",
            json!({"type": "object", "properties": {"board_id": {"type": "string"}, "title": {"type": "string"}, "description": {"type": "string"}, "column": {"type": "string"}, "priority": {"type": "string"}, "labels": {"type": "array", "items": {"type": "string"}}, "assignee": {"type": "string"}}, "required": ["board_id", "title"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_get_card",
            ToolsetId::Kanban,
            "Get full details of a Kanban card including comments and checklists.",
            json!({"type": "object", "properties": {"card_id": {"type": "string"}}, "required": ["card_id"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "kanban_update_card",
            ToolsetId::Kanban,
            "Update title, description, priority, or labels on a Kanban card.",
            json!({"type": "object", "properties": {"card_id": {"type": "string"}, "title": {"type": "string"}, "description": {"type": "string"}, "priority": {"type": "string"}, "labels": {"type": "array", "items": {"type": "string"}}}, "required": ["card_id"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_move_card",
            ToolsetId::Kanban,
            "Move a Kanban card to another column or position.",
            json!({"type": "object", "properties": {"card_id": {"type": "string"}, "column": {"type": "string"}, "position": {"type": "integer"}}, "required": ["card_id", "column"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_delete_card",
            ToolsetId::Kanban,
            "Delete a Kanban card by ID.",
            json!({"type": "object", "properties": {"card_id": {"type": "string"}}, "required": ["card_id"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "kanban_assign_card",
            ToolsetId::Kanban,
            "Assign a Kanban card to a user or agent.",
            json!({"type": "object", "properties": {"card_id": {"type": "string"}, "assignee": {"type": "string"}}, "required": ["card_id", "assignee"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_add_comment",
            ToolsetId::Kanban,
            "Add a comment to a Kanban card.",
            json!({"type": "object", "properties": {"card_id": {"type": "string"}, "body": {"type": "string"}, "author": {"type": "string"}}, "required": ["card_id", "body"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_list_comments",
            ToolsetId::Kanban,
            "List comments on a Kanban card.",
            json!({"type": "object", "properties": {"card_id": {"type": "string"}}, "required": ["card_id"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "kanban_add_checklist",
            ToolsetId::Kanban,
            "Add a checklist (with optional initial items) to a Kanban card.",
            json!({"type": "object", "properties": {"card_id": {"type": "string"}, "title": {"type": "string"}, "items": {"type": "array", "items": {"type": "string"}}}, "required": ["card_id", "title"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_toggle_checklist",
            ToolsetId::Kanban,
            "Toggle or set completion status of a checklist item on a Kanban card.",
            json!({"type": "object", "properties": {"card_id": {"type": "string"}, "checklist_id": {"type": "string"}, "item_index": {"type": "integer", "minimum": 0}, "checked": {"type": "boolean"}}, "required": ["card_id"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "kanban_search_cards",
            ToolsetId::Kanban,
            "Search Kanban cards by keyword, board, column, assignee, or priority.",
            json!({"type": "object", "properties": {"query": {"type": "string"}, "board_id": {"type": "string"}, "column": {"type": "string"}, "assignee": {"type": "string"}, "priority": {"type": "string"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        // 9. Clarify, DesktopUI, CUA, Connections, Reasoning, MCP, Search, Memory, Skills, Honcho (13)
        HermesToolSpec::new(
            "clarify",
            ToolsetId::Clarify,
            "Ask the user a structured multi-choice or free-text clarification question with inline Telegram buttons.",
            json!({"type": "object", "properties": {"question": {"type": "string"}, "options": {"type": "array", "items": {"type": "string"}}, "allow_free_text": {"type": "boolean"}, "multi_select": {"type": "boolean"}}, "required": ["question"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "desktop_ui_inspect",
            ToolsetId::DesktopUi,
            "Inspect gpui-telegram desktop workbench panels, active destination, and recent UI events.",
            json!({"type": "object", "properties": {}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "desktop_ui_act",
            ToolsetId::DesktopUi,
            "Emit a structured desktop/workbench UI action (e.g. open_panel, launch_talk_mode, open_kanban).",
            json!({"type": "object", "properties": {"action_type": {"type": "string"}, "payload": {"type": "object"}}, "required": ["action_type"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "computer_use",
            ToolsetId::ComputerUse,
            "Execute fast, accurate CUA 2.0 actions on the user's local desktop or bound computer (and manage ComputerControlLease). Workflow: call `computer_windows` -> `computer_window_state(pid, window_id, capture_mode=\"som\")` -> target `{\"kind\":\"window\",\"pid\":...,\"window_id\":...}` with `delivery=\"auto\"` (DEFAULT: tries non-intrusive background AX/window input first and automatically escalates via FocusGuard with focus/cursor auto-restore on Qt/WeChat/Electron or CJK/IME typing whenever background delivery does not take effect). Prefer `som_id` or semantic `element_token` first, or pixel `(x, y)` paired with one-use `capture_id` and `coord_space` (`logical`|`image`|`normalized_1000`). For multi-step UI sequences, prefer `computer_run_steps` to batch up to 64 actions + 1 trailing `observe:{}` in one turn. Supports click/right_click/middle_click/double_click/triple_click/mouse_down/mouse_up/move/scroll/drag/parallel_mouse_drag/type/focus_and_type/key/hotkey/press/set_value/focus/zoom/verify_state/invoke_menu/window_manage/launch_app/kill_app/clipboard_read/clipboard_write. Omitting lease_id auto-acquires a lease transparently.",
            {
                const CUA_ACTIONS: &[&str] = &[
                    "acquire_lease",
                    "release_lease",
                    "emergency_takeover",
                    "lease_status",
                    "click",
                    "right_click",
                    "middle_click",
                    "double_click",
                    "triple_click",
                    "mouse_down",
                    "mouse_up",
                    "move",
                    "move_cursor",
                    "scroll",
                    "drag",
                    "parallel_mouse_drag",
                    "type",
                    "type_string",
                    "focus_and_type",
                    "key",
                    "key_press",
                    "hotkey",
                    "press",
                    "set_value",
                    "focus",
                    "zoom",
                    "verify_state",
                    "screenshot",
                    "wait",
                    "activate",
                    "focus_window",
                    "invoke_menu",
                    "window_manage",
                    "launch_app",
                    "kill_app",
                    "clipboard_read",
                    "clipboard_write",
                    "targeted_action",
                ];
                let mut props = serde_json::Map::new();
                for chunk in [
                    json!({
                        "action": { "type": "string", "enum": CUA_ACTIONS },
                        "device_id": {"type": "string"},
                        "node_id": {"type": "string"},
                        "computer_id": {"type": "string", "description": "Optional alias for device_id / node_id."},
                        "lease_id": {"type": "string"},
                        "target": {
                            "type": "object",
                            "description": "CUA 2.0 target: {\"kind\":\"window\",\"pid\":123,\"window_id\":456} (preferred — defaults to delivery='auto' background-first with FocusGuard auto-escalation) or {\"kind\":\"desktop\",\"display_id\":\"primary\"}.",
                            "properties": {
                                "kind": {"type": "string", "enum": ["window", "desktop"]},
                                "pid": {"type": "integer"},
                                "window_id": {"type": "integer"},
                                "display_id": {"type": "string"}
                            }
                        },
                        "delivery": {
                            "type": "string",
                            "enum": ["auto", "background", "foreground"],
                            "description": "Input delivery mode. Defaults to 'auto' (background-first with transparent FocusGuard auto-escalation when a toolkit drops background input or CJK/IME paste is needed). Pass 'background' to stay strictly non-intrusive, or 'foreground' after an explicit refusal (prior focus/cursor auto-restore; never escalate on screen_locked or UIPI)."
                        },
                        "element_token": {
                            "type": "string",
                            "description": "Session-scoped anti-stale AX/UIA/AT-SPI element token (s<hex8>:<idx>) from computer_window_state."
                        },
                        "som_id": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Numbered Set-of-Marks (SoM) overlay ID `[#N]` from computer_window_state(capture_mode='som')."
                        },
                        "capture_id": {
                            "type": "string",
                            "description": "One-use capture freshness token from computer_window_state / computer_screen binding pixel coordinates to that exact frame geometry."
                        },
                        "coord_space": {
                            "type": "string",
                            "enum": ["logical", "image", "normalized_1000"],
                            "description": "Coordinate space of x/y/end_x/end_y: 'logical' (default OS points), 'image' (delivered screenshot pixels), or 'normalized_1000' (0..999 normalized)."
                        },
                        "include_post_screenshot": {
                            "type": "boolean",
                            "description": "Attach a settled post-action screenshot (and fresh post_capture_id) inline to halve turn count."
                        },
                        "expected_frame_id": {
                            "type": "integer",
                            "description": "Optional snapshot frame_id drift guard."
                        },
                        "sub_action": {"type": "string", "description": "Required when action='targeted_action'."}
                    }),
                    json!({
                        "x": {"type": "integer", "description": "X coordinate (in coord_space; logical window-relative by default)."},
                        "y": {"type": "integer", "description": "Y coordinate (in coord_space; logical window-relative by default)."},
                        "end_x": {"type": "integer", "description": "Destination X coordinate for action='drag'."},
                        "end_y": {"type": "integer", "description": "Destination Y coordinate for action='drag'."},
                        "scroll_x": {"type": "integer", "description": "Horizontal scroll delta (pixels/units) for action='scroll'."},
                        "scroll_y": {"type": "integer", "description": "Vertical scroll delta (negative=down, positive=up) for action='scroll'."},
                        "direction": {"type": "string", "enum": ["up", "down", "left", "right"], "description": "Optional scroll direction alias."},
                        "amount": {"type": "integer", "description": "Optional scroll magnitude paired with direction."},
                        "strokes": {
                            "type": "array",
                            "description": "Array of drag strokes `{from_x, from_y, to_x, to_y, button?, steps?, duration_ms?}` for action='parallel_mouse_drag'.",
                            "items": {"type": "object"}
                        },
                        "replace": {"type": "boolean", "description": "When action='focus_and_type', select-all and replace existing field content before typing."},
                        "submit_enter": {"type": "boolean", "description": "When action='focus_and_type', press Return/Enter after typing."},
                        "capture_mode": {
                            "type": "string",
                            "enum": ["som", "ax", "vision"],
                            "description": "Observation capture mode for action='zoom' ('vision' default for zoom; 'som' = AX + annotated screenshot + Vision OCR, 'ax' = AX only)."
                        },
                        "crop_bounds": {
                            "type": "array",
                            "items": {"type": "integer"},
                            "minItems": 4,
                            "maxItems": 4,
                            "description": "Window-relative crop rectangle [x, y, width, height] for action='zoom'."
                        },
                        "predicates": {
                            "type": "array",
                            "description": "1..=8 ANDed semantic postcondition predicates when action='verify_state'."
                        },
                        "timeout_ms": {"type": "integer", "description": "Optional verification polling timeout in ms (<= 30000) when action='verify_state'."},
                        "stable_samples": {"type": "integer", "description": "Consecutive matching samples (1..=5) when action='verify_state'."}
                    }),
                    json!({
                        "include_screenshot": {"type": "boolean", "description": "Optional screenshot attachment flag for action='zoom' or 'verify_state'."},
                        "button": {"type": "string", "enum": ["left", "right", "middle", "double", "triple"]},
                        "key": {"type": "string"},
                        "modifiers": {"type": "array", "items": {"type": "string"}, "description": "Modifier keys for hotkey/key/key_press, e.g. [\"cmd\"] on macOS or [\"ctrl\"] on Windows/Linux."},
                        "text": {"type": "string"},
                        "value": {"type": "string"},
                        "wait_ms": {"type": "integer"},
                        "menu_path": {"type": "array", "items": {"type": "string"}, "description": "Menu bar path e.g. [\"File\", \"Save\"] for action='invoke_menu'."},
                        "window_op": {"type": "string", "enum": ["activate", "minimize", "maximize", "restore", "close", "set_frame"], "description": "Window op for action='window_manage'."},
                        "width": {"type": "integer", "description": "Target window width for window_manage(set_frame)."},
                        "height": {"type": "integer", "description": "Target window height for window_manage(set_frame)."},
                        "target_app": {"type": "string", "description": "App name or bundle ID for action='launch_app'."},
                        "launch_args": {"type": "array", "items": {"type": "string"}},
                        "launch_urls": {"type": "array", "items": {"type": "string"}},
                        "bundle_id": {"type": "string", "description": "Bundle ID for action='kill_app'."},
                        "include_text": {"type": "boolean", "description": "Include clipboard text for action='clipboard_read'."},
                        "image_path": {"type": "string", "description": "Local image path for action='clipboard_write'."},
                        "file_path": {"type": "string", "description": "Local file path for action='clipboard_write'."}
                    }),
                ] {
                    if let Value::Object(m) = chunk {
                        props.extend(m);
                    }
                }
                json!({
                    "type": "object",
                    "properties": Value::Object(props),
                    "required": ["action"]
                })
            },
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "computer_run_steps",
            ToolsetId::ComputerUse,
            "Execute a batch of up to 64 sequential CUA 2.0 actions plus an optional single trailing `observe:{}` snapshot in ONE model turn (3x-6x faster than one action per turn). Pre-validates and normalizes every step, stops immediately on first failure or mid-batch dialog/focus shift, performs 1x automatic stale-`element_token` self-heal when `(expected_role, expected_label)` uniquely matches in a fresh AX tree, and returns per-step outcomes + trailing observation.",
            json!({
                "type": "object",
                "properties": {
                    "node_id": {"type": "string"},
                    "computer_id": {"type": "string"},
                    "target": {
                        "type": "object",
                        "description": "Default target inherited by steps that omit target: {\"kind\":\"window\",\"pid\":123,\"window_id\":456} or {\"kind\":\"desktop\",\"display_id\":\"primary\"}.",
                        "properties": {
                            "kind": {"type": "string", "enum": ["window", "desktop"]},
                            "pid": {"type": "integer"},
                            "window_id": {"type": "integer"},
                            "display_id": {"type": "string"}
                        }
                    },
                    "delivery": {
                        "type": "string",
                        "enum": ["auto", "background", "foreground"],
                        "description": "Default input delivery mode for batch steps (default 'auto')."
                    },
                    "steps": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 64,
                        "description": "Ordered list of 1..=64 CUA action steps to execute sequentially.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string"},
                                "target": {"type": "object"},
                                "delivery": {"type": "string", "enum": ["auto", "background", "foreground"]},
                                "element_token": {"type": "string"},
                                "expected_role": {"type": "string", "description": "Optional AX role for 1x automatic stale-token self-heal."},
                                "expected_label": {"type": "string", "description": "Optional AX name/label for 1x automatic stale-token self-heal."},
                                "som_id": {"type": "integer", "minimum": 1},
                                "capture_id": {"type": "string"},
                                "coord_space": {"type": "string", "enum": ["logical", "image", "normalized_1000"]},
                                "x": {"type": "integer"},
                                "y": {"type": "integer"},
                                "end_x": {"type": "integer"},
                                "end_y": {"type": "integer"},
                                "scroll_x": {"type": "integer"},
                                "scroll_y": {"type": "integer"},
                                "text": {"type": "string"},
                                "key": {"type": "string"},
                                "modifiers": {"type": "array", "items": {"type": "string"}},
                                "button": {"type": "string"},
                                "wait_ms": {"type": "integer"},
                                "include_post_screenshot": {"type": "boolean"}
                            },
                            "required": ["action"]
                        }
                    },
                    "flow": {
                        "type": "array",
                        "description": "Optional bounded structured flow ops (`step` | `repeat` | `if_last_effect`) executed via CuaScriptFlowRunner (<= 100 steps, depth <= 4) instead of flat `steps`.",
                        "items": {"type": "object"}
                    },
                    "observe": {
                        "type": "object",
                        "description": "Optional single trailing window observation executed once after the batch finishes (or stops early).",
                        "properties": {
                            "capture_mode": {"type": "string", "enum": ["som", "ax", "vision"]},
                            "include_screenshot": {"type": "boolean"},
                            "include_accessibility_tree": {"type": "boolean"},
                            "since": {"type": "string", "description": "Pass 'latest' or a prior snapshot_id for incremental +/-/~ AX diff."},
                            "query": {"type": "string", "description": "Ancestor-preserving AX substring/OR filter, e.g. 'Send|Cancel'."},
                            "tree_format": {"type": "string", "enum": ["markdown", "elements", "both"]},
                            "max_image_dimension": {"type": "integer"},
                            "max_depth": {"type": "integer"}
                        }
                    },
                    "stop_on_first_failure": {"type": "boolean", "description": "Stop immediately on first failed step (default true)."},
                    "auto_heal_stale_token": {"type": "boolean", "description": "Attempt 1x unique role+label self-heal on stale_element_token (default true)."},
                    "detect_focus_or_dialog_shift": {"type": "boolean", "description": "Stop batch if an unexpected dialog opens or focus shifts mid-sequence (default true)."}
                }
            }),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "computer_capabilities",
            ToolsetId::ComputerUse,
            "Inspect self-describing host capabilities, active CUA backend, single-window capture, background input, focus auto-restore, and OS limitations (a11y, background_input, window_capture, desktop_stream, local_vm).",
            json!({
                "type": "object",
                "properties": {
                    "node_id": {"type": "string"},
                    "computer_id": {"type": "string"}
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "computer_windows",
            ToolsetId::ComputerUse,
            "List running GUI apps and top-level windows (pid, window_id, title, bounds, focused, minimized) on the current local computer or bound remote computer so actions can target exact windows cleanly.",
            json!({
                "type": "object",
                "properties": {
                    "node_id": {"type": "string"},
                    "computer_id": {"type": "string"},
                    "pid": {"type": "integer", "description": "Optional process ID filter."},
                    "include_apps": {"type": "boolean", "description": "Whether to also include running GUI app summaries."}
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "computer_window_state",
            ToolsetId::ComputerUse,
            "Capture a non-intrusive session-scoped snapshot of a specific window by (pid, window_id) without raising or activating it — works even when occluded or on another Space. Defaults to capture_mode='som' (numbered Set-of-Marks `[#1]..[#N]` annotated screenshot + Vision OCR + AX tree + one-use `capture_id` + image/logical dimensions). Supports token-saving `since='latest'` incremental +/-/~ AX diffs, server-side `query='a|b'` ancestor-preserving AX projection, `tree_format='markdown'|'elements'|'both'`, `include_accessibility_tree=false` fast-look mode, `max_image_dimension`, and `crop_bounds=[x,y,width,height]` zoom.",
            json!({
                "type": "object",
                "properties": {
                    "node_id": {"type": "string"},
                    "computer_id": {"type": "string"},
                    "pid": {"type": "integer", "description": "Target process ID from computer_windows."},
                    "window_id": {"type": "integer", "description": "Target window ID from computer_windows (strongly recommended for offscreen/occluded single-window capture)."},
                    "capture_mode": {
                        "type": "string",
                        "enum": ["som", "ax", "vision"],
                        "description": "Observation mode: 'som' (default: AX tree + numbered SoM annotated screenshot + Vision OCR), 'ax' (AX tree only), or 'vision' (single-window screenshot only)."
                    },
                    "crop_bounds": {
                        "type": "array",
                        "items": {"type": "integer"},
                        "minItems": 4,
                        "maxItems": 4,
                        "description": "Optional window-relative crop rectangle [x, y, width, height] for zooming into a region of the window screenshot."
                    },
                    "since": {
                        "type": "string",
                        "description": "Pass 'latest' or a previous snapshot_id to emit a compact +/-/~ incremental AX diff instead of repeating the whole tree."
                    },
                    "query": {
                        "type": "string",
                        "description": "Ancestor-preserving AX substring/OR filter (e.g. 'Send|Search|发送') reducing large trees by 5x-15x."
                    },
                    "tree_format": {
                        "type": "string",
                        "enum": ["markdown", "elements", "both"],
                        "description": "Compact AX tree serialization format ('markdown' default for lowest token count)."
                    },
                    "include_accessibility_tree": {
                        "type": "boolean",
                        "description": "Set false for fast visual-only screenshot capture while preserving previously issued element_tokens."
                    },
                    "max_image_dimension": {
                        "type": "integer",
                        "minimum": 256,
                        "maximum": 4096,
                        "description": "Maximum screenshot pixel dimension (auto-tracked for transparent image->logical coordinate scaling)."
                    },
                    "max_depth": {"type": "integer", "description": "Optional AX traversal depth (1..=24)."},
                    "include_screenshot": {"type": "boolean", "description": "Explicitly override whether a single-window screenshot is attached (inferred from capture_mode when omitted; default true for 'som'/'vision')."}
                },
                "required": ["pid"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "computer_clipboard",
            ToolsetId::ComputerUse,
            "Read clipboard MIME types/text (`op='read'`) or write text, image file, or file reference (`op='write'`) on the local desktop or bound computer.",
            json!({
                "type": "object",
                "properties": {
                    "node_id": {"type": "string"},
                    "computer_id": {"type": "string"},
                    "op": {"type": "string", "enum": ["read", "write"], "description": "Clipboard operation ('read' or 'write')."},
                    "include_text": {"type": "boolean", "description": "When op='read', whether to include UTF-8 clipboard text (default true)."},
                    "text": {"type": "string", "description": "UTF-8 text to write when op='write'."},
                    "image_path": {"type": "string", "description": "Local image path to copy into clipboard when op='write'."},
                    "file_path": {"type": "string", "description": "Local file path to copy into clipboard when op='write'."}
                },
                "required": ["op"]
            }),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "computer_window_manage",
            ToolsetId::ComputerUse,
            "Manage a specific top-level window's state or geometry (`activate`, `minimize`, `maximize`, `restore`, `close`, `set_frame`) on the local desktop or bound computer.",
            json!({
                "type": "object",
                "properties": {
                    "node_id": {"type": "string"},
                    "computer_id": {"type": "string"},
                    "pid": {"type": "integer", "description": "Target process ID from computer_windows."},
                    "window_id": {"type": "integer", "description": "Target window ID from computer_windows."},
                    "op": {"type": "string", "enum": ["activate", "minimize", "maximize", "restore", "close", "set_frame"]},
                    "x": {"type": "integer", "description": "Logical X position for op='set_frame'."},
                    "y": {"type": "integer", "description": "Logical Y position for op='set_frame'."},
                    "width": {"type": "integer", "minimum": 1, "description": "Logical width for op='set_frame'."},
                    "height": {"type": "integer", "minimum": 1, "description": "Logical height for op='set_frame'."}
                },
                "required": ["pid", "window_id", "op"]
            }),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "computer_launch_app",
            ToolsetId::ComputerUse,
            "Launch a native desktop application by name or bundle ID (with optional CLI args or files) or terminate an app (`action='kill'`) on the local desktop or bound computer. For opening or logging into websites/web portals, ALWAYS use built-in `browser_navigate` / `browser_tabs` instead of launching external Chrome/Safari unless the user explicitly asked to control an external browser.",
            json!({
                "type": "object",
                "properties": {
                    "node_id": {"type": "string"},
                    "computer_id": {"type": "string"},
                    "action": {"type": "string", "enum": ["launch", "kill"], "description": "Defaults to 'launch'."},
                    "target": {"type": "string", "description": "Native desktop application display name, executable path, or macOS bundle ID (e.g. 'WeChat', 'com.tencent.xinWeChat', 'Finder', 'Notes')."},
                    "args": {"type": "array", "items": {"type": "string"}, "description": "Optional launch arguments."},
                    "urls": {"type": "array", "items": {"type": "string"}, "description": "Optional local files or deep links to open with the native application (use `browser_navigate` for http/https web pages)."},
                    "pid": {"type": "integer", "description": "Target PID when action='kill'."},
                    "bundle_id": {"type": "string", "description": "Target bundle ID when action='kill'."}
                }
            }),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "computer_invoke_menu",
            ToolsetId::ComputerUse,
            "Invoke a native application menu bar command by path (e.g. `[\"File\", \"Export as PDF...\"]` or `[\"Edit\", \"Select All\"]`) via OS accessibility without brittle coordinate clicking.",
            json!({
                "type": "object",
                "properties": {
                    "node_id": {"type": "string"},
                    "computer_id": {"type": "string"},
                    "pid": {"type": "integer", "description": "Target process ID from computer_windows."},
                    "window_id": {"type": "integer", "description": "Optional target window ID."},
                    "path": {
                        "type": "array",
                        "minItems": 1,
                        "items": {"type": "string"},
                        "description": "Ordered menu bar item titles from top-level menu down to leaf command."
                    },
                    "delivery": {"type": "string", "enum": ["auto", "background", "foreground"]}
                },
                "required": ["pid", "path"]
            }),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "computer_verify_state",
            ToolsetId::ComputerUse,
            "Evaluate 1..=8 ANDed semantic postcondition predicates on a target window with bounded stable polling (returns tri-state satisfied|unsatisfied|unknown).",
            json!({
                "type": "object",
                "properties": {
                    "node_id": {"type": "string"},
                    "computer_id": {"type": "string"},
                    "pid": {"type": "integer"},
                    "window_id": {"type": "integer"},
                    "predicates": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 8,
                        "items": {
                            "type": "object",
                            "properties": {
                                "kind": {
                                    "type": "string",
                                    "enum": [
                                        "window_exists",
                                        "window_bounds",
                                        "element_exists",
                                        "element_value_equals",
                                        "element_value_contains",
                                        "element_enabled",
                                        "element_selected"
                                    ]
                                },
                                "element_token": {"type": "string"},
                                "role": {"type": "string"},
                                "name_contains": {"type": "string"},
                                "expected_value": {"type": "string"},
                                "expected_bool": {"type": "boolean"},
                                "expected_bounds": {"type": "array", "items": {"type": "integer"}},
                                "negate": {"type": "boolean"}
                            },
                            "required": ["kind"]
                        }
                    },
                    "timeout_ms": {"type": "integer", "description": "Max polling duration in ms (clamped <= 30000)."},
                    "stable_samples": {"type": "integer", "description": "Consecutive matching samples required (1..=5)."},
                    "include_screenshot": {"type": "boolean"}
                },
                "required": ["pid", "window_id", "predicates"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "computer_sandbox",
            ToolsetId::ComputerUse,
            "Manage isolated local Lume VM / Docker / Podman(gVisor) sandboxes with loopback fabushi-guestd bootstrap and live stream attachment (actions: probe|list|status|create|start|stop|delete|attach_stream).",
            json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["probe", "list", "status", "create", "start", "stop", "delete", "attach_stream"]
                    },
                    "runtime": {
                        "type": "string",
                        "enum": ["lume_macos", "lume_linux", "docker_container", "podman_container"]
                    },
                    "name": {"type": "string", "description": "Sandbox identifier matching ^[a-z0-9][a-z0-9_-]{0,62}$."},
                    "image": {"type": "string", "description": "Container image or Lume VM image/IPSW reference."},
                    "cpu_cores": {"type": "integer", "minimum": 1, "maximum": 64},
                    "memory_mb": {"type": "integer", "minimum": 256, "maximum": 262144},
                    "disk_gb": {"type": "integer", "minimum": 1, "maximum": 4096},
                    "host_port": {"type": "integer", "minimum": 1, "maximum": 65535},
                    "guest_port": {"type": "integer", "minimum": 1, "maximum": 65535},
                    "use_gvisor_if_available": {"type": "boolean"},
                    "target": {"type": "object", "description": "Optional StreamTargetKind ({kind:'desktop'} or {kind:'window', pid, window_id, app_name, title}) for attach_stream."}
                },
                "required": ["action"]
            }),
            ToolRiskLevel::High,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "computer_teleport_prepare",
            ToolsetId::ComputerUse,
            "Propose an inspectable Consented Session Teleport manifest for user review before transferring state into a local sandbox. NEVER auto-approves or transfers files; every item starts unchecked (default_selected=false) and sensitive items are explicitly flagged.",
            json!({
                "type": "object",
                "properties": {
                    "source_app": {"type": "string", "description": "Source application or workspace label."},
                    "target_sandbox_id": {"type": "string", "description": "Target local sandbox identifier."},
                    "candidates": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 128,
                        "items": {
                            "type": "object",
                            "properties": {
                                "kind": {"type": "string", "enum": ["file", "browser_profile", "app_workspace", "credential_secret"]},
                                "label": {"type": "string"},
                                "path_hint": {"type": "string"},
                                "size_bytes": {"type": "integer", "minimum": 0},
                                "sensitive_hint": {"type": "boolean"}
                            },
                            "required": ["kind", "label", "path_hint"]
                        }
                    }
                },
                "required": ["source_app", "target_sandbox_id", "candidates"]
            }),
            ToolRiskLevel::ReadOnly,
            false,
        ),
        HermesToolSpec::new(
            "computer_trajectory",
            ToolsetId::ComputerUse,
            "Inspect structured summaries of recorded Computer-Use action trajectories for the active chat, a node, or a specific trajectory_id (omits raw base64 frame blobs).",
            json!({
                "type": "object",
                "properties": {
                    "trajectory_id": {"type": "string"},
                    "chat_id": {"type": "integer", "minimum": 0},
                    "node_id": {"type": "string"}
                }
            }),
            ToolRiskLevel::ReadOnly,
            false,
        ),
        HermesToolSpec::new(
            "computer_mode",
            ToolsetId::ComputerUse,
            "Inspect the active Fabushi CUA 3.0 session mode (dry_run|background|drive|guide), capture privacy scope (screen|app_private), draw_visible flag, vendor disclosure status, Six-Clock latency summary, or request safe mode transitions (dry_run|background|guide). Security invariant: LLM calls can NEVER self-grant drive_consent or vendor_disclosure; requesting drive mode without prior host consent fails closed.",
            json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["inspect", "set_mode", "set_draw_visible", "clocks"],
                        "description": "Defaults to 'inspect'."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["dry_run", "dry-run", "background", "drive", "guide"],
                        "description": "Requested execution mode when action='set_mode'. Switching to 'drive' requires prior host user consent."
                    },
                    "capture_scope": {
                        "type": "object",
                        "description": "Optional privacy scope ({scope:'screen'} or {scope:'app_private', pid, process_start_time_us, app_name})."
                    },
                    "draw_visible": {
                        "type": "boolean",
                        "description": "Whether Fabushi's own screen annotations appear in screenshots."
                    },
                    "include_clocks": {
                        "type": "boolean",
                        "description": "Include recent Six-Clock latency samples in the response."
                    }
                }
            }),
            ToolRiskLevel::ReadOnly,
            false,
        ),
        HermesToolSpec::new(
            "computer_annotate",
            ToolsetId::ComputerUse,
            "Render Fabushi Guide/Overlay screen annotations (boxes, highlights, circles, ellipses, lines, arrows, smoothed strokes, paced pen/marker ink, numbered step badges, labels, callout cards, text) or structured Markdown answer cards, and erase/clear drawings. Works in ALL execution modes including Guide mode. Enforces anti-phishing credential blocking, clickable-link stripping, password-field overlap protection, and per-turn/kept draw budgets.",
            json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Compact Fabushi draw line (e.g. 'arrow #5 \"Click here\"', 'box #3 color=orange keep', 'step 1 #4 \"Open settings\"', 'answer \"## Steps\\n1. ...\"', 'erase @id', 'clear')."
                    },
                    "verb": {
                        "type": "string",
                        "enum": ["box", "highlight", "circle", "ellipse", "line", "arrow", "stroke", "pen", "marker", "step", "label", "card", "text", "erase", "clear", "answer"],
                        "description": "Structured alternative to 'command'."
                    },
                    "element_index": {"type": "integer", "minimum": 1, "description": "Compact element table #N anchor for supported shapes."},
                    "step": {"type": "integer", "minimum": 1, "maximum": 99, "description": "Step badge number when verb='step'."},
                    "x": {"type": "integer"},
                    "y": {"type": "integer"},
                    "x2": {"type": "integer"},
                    "y2": {"type": "integer"},
                    "width": {"type": "integer"},
                    "height": {"type": "integer"},
                    "radius": {"type": "integer"},
                    "label": {"type": "string"},
                    "text": {"type": "string"},
                    "color": {"type": "string"},
                    "id": {"type": "string"},
                    "icon": {"type": "string"},
                    "stroke_width": {"type": "integer", "minimum": 1, "maximum": 24},
                    "speed": {"type": "string"},
                    "keep": {"type": "boolean"},
                    "straight": {"type": "boolean"},
                    "clear": {"type": "boolean", "description": "Shorthand to clear all active drawings."},
                    "secure_field_rects": {
                        "type": "array",
                        "items": {
                            "type": "array",
                            "items": {"type": "number"},
                            "minItems": 4,
                            "maxItems": 4
                        },
                        "description": "Optional known password/secure-field rectangles [x, y, w, h] to guard against overlap."
                    }
                }
            }),
            ToolRiskLevel::ReadOnly,
            false,
        ),
        HermesToolSpec::new(
            "computer_instant",
            ToolsetId::ComputerUse,
            "Zero-model deterministic fast path for simple voice or text desktop commands ('scroll down', 'half page down', 'again', 'a little more', 'next tab', 'prev tab', 'zoom in', 'zoom out', 'press cmd+c', 'click', 'double click', 'right click', 'type \"...\"', 'open \"...\"') plus 12-language stop phrases. Routed through the exact same Fabushi safety floor and active execution mode as computer_use.",
            json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string", "description": "Raw user utterance or command text."},
                    "pointer_x": {"type": "integer", "description": "Optional pointer X in frame pixels (for click/scroll)."},
                    "pointer_y": {"type": "integer", "description": "Optional pointer Y in frame pixels (for click/scroll)."},
                    "frame_width": {"type": "integer", "minimum": 1, "description": "Optional frame width in pixels (default 1280)."},
                    "frame_height": {"type": "integer", "minimum": 1, "description": "Optional frame height in pixels (default 800)."},
                    "node_id": {"type": "string"},
                    "computer_id": {"type": "string"},
                    "pid": {"type": "integer"},
                    "window_id": {"type": "integer"},
                    "target": {"type": "object"},
                    "delivery": {"type": "string", "enum": ["auto", "background", "foreground"]}
                },
                "required": ["text"]
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "computer_list",
            ToolsetId::ComputerUse,
            "List all logged-in local computers and configured cloud servers accessible to the user.",
            json!({"type": "object", "properties": {}}),
            ToolRiskLevel::ReadOnly,
            false,
        ),
        HermesToolSpec::new(
            "computer_status",
            ToolsetId::ComputerUse,
            "Inspect accessible computers, online status, active bindings, approval mode, and current ComputerControlLease status.",
            json!({"type": "object", "properties": {"node_id": {"type": "string"}, "computer_id": {"type": "string"}}}),
            ToolRiskLevel::ReadOnly,
            false,
        ),
        HermesToolSpec::new(
            "computer_lease_acquire",
            ToolsetId::ComputerUse,
            "Explicitly acquire a ComputerControlLease for a device/node (auto-resolves bound or single online computer when omitted).",
            json!({"type": "object", "properties": {"device_id": {"type": "string"}, "node_id": {"type": "string"}, "computer_id": {"type": "string"}}}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "computer_bind",
            ToolsetId::ComputerUse,
            "Bind or unbind the active bot to a local computer or cloud server by node_id.",
            json!({"type": "object", "properties": {"node_id": {"type": "string", "nullable": true, "description": "Computer node_id to bind (or null/omitted to unbind)."}, "computer_id": {"type": "string", "nullable": true, "description": "Optional alias for node_id."}}}),
            ToolRiskLevel::Low,
            true,
        ),
        HermesToolSpec::new(
            "computer_configure_cloud",
            ToolsetId::ComputerUse,
            "Configure, connect, and sync a cloud server or sandbox (SSH password, SSH private key, or HTTP agent endpoint + token).",
            json!({"type": "object", "properties": {"display_name": {"type": "string"}, "host": {"type": "string"}, "port": {"type": "integer"}, "username": {"type": "string"}, "auth_method": {"type": "string", "enum": ["ssh_password", "ssh_private_key", "agent_http_token"]}, "secret": {"type": "string"}, "agent_endpoint_url": {"type": "string"}, "workdir": {"type": "string"}, "bind_to_bot": {"type": "boolean"}}, "required": ["host", "secret"]}),
            ToolRiskLevel::Medium,
            true,
        ),
        HermesToolSpec::new(
            "computer_exec",
            ToolsetId::ComputerUse,
            "Execute a shell command on the current local computer (works out of the box), another online device, or a configured cloud server. Auto-resolves current local/bound computer and auto-acquires a lease when authorized.",
            json!({"type": "object", "properties": {"command": {"type": "string"}, "node_id": {"type": "string"}, "computer_id": {"type": "string", "description": "Optional node_id or display name alias (e.g. local, GCP-Free-e2-micro)."}, "lease_id": {"type": "string", "description": "Optional lease_id (auto-acquired if omitted in authorized/Yolo sessions)."}, "cwd": {"type": "string"}}, "required": ["command"]}),
            ToolRiskLevel::Medium,
            true,
        ),
        HermesToolSpec::new(
            "computer_file",
            ToolsetId::ComputerUse,
            "Read, write, or list files/directories on the current local computer (works out of the box), another online device, or a configured cloud server. Auto-resolves current local/bound computer and auto-acquires a lease when authorized.",
            json!({"type": "object", "properties": {"op": {"type": "string", "enum": ["read", "write", "list"]}, "path": {"type": "string"}, "content": {"type": "string"}, "node_id": {"type": "string"}, "computer_id": {"type": "string"}, "lease_id": {"type": "string"}}, "required": ["op", "path"]}),
            ToolRiskLevel::Medium,
            true,
        ),
        HermesToolSpec::new(
            "computer_screen",
            ToolsetId::ComputerUse,
            "Capture screen or send GUI input (click/move/type/key) on the current local desktop (works out of the box), another online device, or a configured cloud desktop. Auto-resolves current local/bound computer and auto-acquires a lease when authorized.",
            json!({"type": "object", "properties": {"op": {"type": "string", "enum": ["capture", "click", "move", "type", "key"]}, "node_id": {"type": "string"}, "computer_id": {"type": "string"}, "lease_id": {"type": "string"}, "x": {"type": "integer"}, "y": {"type": "integer"}, "text": {"type": "string"}, "key": {"type": "string"}}, "required": ["op"]}),
            ToolRiskLevel::Medium,
            true,
        ),
        HermesToolSpec::new(
            "manage_connections",
            ToolsetId::Connections,
            "Inspect, diagnose, test, or request user reconnection for Marketplace connectors and external integrations with credential redaction.",
            json!({"type": "object", "properties": {"action": {"type": "string", "enum": ["list", "diagnose", "request_reconnect", "connect", "disconnect", "test", "get"]}, "name": {"type": "string", "description": "Connector/integration name, provider (e.g. 'github'), or app_id (e.g. 'connector:github')"}, "provider": {"type": "string"}, "endpoint": {"type": "string"}, "api_key": {"type": "string"}, "reason": {"type": "string", "description": "Human-readable problem description shown on the inline reconnect card"}, "issue_kind": {"type": "string", "enum": ["auth_expired", "not_connected", "missing_scope", "connection_error"], "description": "Structured connector problem classification for request_reconnect cards"}}, "required": ["action"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "think",
            ToolsetId::Reasoning,
            "Record structured scratchpad thoughts and hypotheses without side effects.",
            json!({"type": "object", "properties": {"thought": {"type": "string"}, "hypothesis": {"type": "string"}, "steps": {"type": "array", "items": {"type": "string"}}, "conclusion": {"type": "string"}}, "required": ["thought"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "reason",
            ToolsetId::Reasoning,
            "Perform explicit multi-step analytical reasoning and confidence scoring.",
            json!({"type": "object", "properties": {"problem": {"type": "string"}, "steps": {"type": "array", "items": {"type": "string"}}, "conclusion": {"type": "string"}, "confidence": {"type": "number"}}, "required": ["problem"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "mcp_list_tools",
            ToolsetId::Mcp,
            "List all registered Model Context Protocol (MCP) tools and their risk levels.",
            json!({"type": "object", "properties": {}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "mcp_call",
            ToolsetId::Mcp,
            "Invoke an external MCP tool registered in McpRegistry with 4-tier AutoReview & value-bound approval enforcement.",
            json!({"type": "object", "properties": {"name": {"type": "string"}, "arguments": {"type": "object"}, "approval_id": {"type": "string", "description": "Optional single-use value-bound approval token ID"}, "approval_target": {"type": "string", "description": "Optional logical target bound to approval_id"}, "working_directory": {"type": "string", "description": "Optional cwd bound to approval_id"}, "content_sha256": {"type": "string", "description": "Optional SHA-256 content hash bound to approval_id"}}, "required": ["name"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "session_search",
            ToolsetId::SessionSearch,
            "Search past conversation sessions and messages via FTS5 or CJK substring fallback.",
            json!({"type": "object", "properties": {"query": {"type": "string"}, "limit": {"type": "integer", "minimum": 1, "maximum": 50}}, "required": ["query"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "memory",
            ToolsetId::Memory,
            "Read, add, replace, remove, write_markdown, or tidy entries in curated MEMORY.md (Preferences / Commitments / Facts & Context), USER.md, or persona SOUL.md (always tell the user in your reply whenever you modify SOUL.md).",
            json!({"type": "object", "properties": {"action": {"type": "string", "enum": ["read", "add", "replace", "remove", "write_markdown", "tidy"]}, "target": {"type": "string", "enum": ["memory", "user", "soul"]}, "section": {"type": "string", "enum": ["preferences", "commitments", "facts"]}, "content": {"type": "string"}, "old_text": {"type": "string"}}, "required": ["action"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "skill_manage",
            ToolsetId::Skills,
            "List, view, create, patch, delete, or security-scan agentskills.io SKILL.md skills.",
            json!({"type": "object", "properties": {"action": {"type": "string", "enum": ["list", "view", "create", "patch", "delete", "scan"]}, "name": {"type": "string"}, "description": {"type": "string"}, "content": {"type": "string"}, "old_text": {"type": "string"}, "new_text": {"type": "string"}, "tags": {"type": "array", "items": {"type": "string"}}}, "required": ["action"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "skill_list",
            ToolsetId::Skills,
            "List available bundled, user, and learned skills with optional name/tag filter.",
            json!({"type": "object", "properties": {"filter": {"type": "string"}}}),
            ToolRiskLevel::ReadOnly,
            false,
        ),
        HermesToolSpec::new(
            "skill_view",
            ToolsetId::Skills,
            "Load the full SKILL.md instructions for a named skill from the Progressive Skills Index.",
            json!({"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}),
            ToolRiskLevel::ReadOnly,
            false,
        ),
        HermesToolSpec::new(
            "honcho_profile",
            ToolsetId::Honcho,
            "Inspect, query, or record observations in Honcho dialectic user modeling.",
            json!({"type": "object", "properties": {"action": {"type": "string", "enum": ["profile", "query", "record_observation"]}, "user_id": {"type": "string"}, "query": {"type": "string"}, "observation": {"type": "string"}, "category": {"type": "string"}}, "required": ["action"]}),
            ToolRiskLevel::Low,
            false,
        ),
        // 29. PlatformIm (14 native IM tools)
        HermesToolSpec::new(
            "send_message",
            ToolsetId::PlatformIm,
            "Send a native platform IM message (plain text or rich GenerativeCard) to a chat.",
            json!({"type": "object", "properties": {"chat_id": {"type": "integer"}, "text": {"type": "string"}, "generative_card": {"type": "object"}, "reply_to_id": {"type": "integer"}, "topic_id": {"type": "integer"}, "silent": {"type": "boolean"}, "client_nonce": {"type": "string"}}}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "edit_message",
            ToolsetId::PlatformIm,
            "Edit an existing message in a platform chat.",
            json!({"type": "object", "properties": {"chat_id": {"type": "integer"}, "message_id": {"type": "integer"}, "text": {"type": "string"}}, "required": ["message_id", "text"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "delete_message",
            ToolsetId::PlatformIm,
            "Delete one or more messages in a platform chat.",
            json!({"type": "object", "properties": {"chat_id": {"type": "integer"}, "message_id": {"type": "integer"}, "message_ids": {"type": "array", "items": {"type": "integer"}}, "revoke": {"type": "boolean"}}}),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "pin_message",
            ToolsetId::PlatformIm,
            "Pin or unpin a message in a platform chat.",
            json!({"type": "object", "properties": {"chat_id": {"type": "integer"}, "message_id": {"type": "integer"}, "unpin": {"type": "boolean"}}, "required": ["message_id"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "add_reaction",
            ToolsetId::PlatformIm,
            "Add or toggle an emoji reaction on a message.",
            json!({"type": "object", "properties": {"chat_id": {"type": "integer"}, "message_id": {"type": "integer"}, "emoji": {"type": "string"}, "reaction": {"type": "string"}, "action": {"type": "string", "enum": ["add", "remove", "toggle"]}}, "required": ["message_id"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "search_messages",
            ToolsetId::PlatformIm,
            "Search platform messages across accessible chats using Tantivy / Hybrid Memory.",
            json!({"type": "object", "properties": {"query": {"type": "string"}, "chat_id": {"type": "integer"}, "limit": {"type": "integer", "minimum": 1, "maximum": 100}}, "required": ["query"]}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "create_channel",
            ToolsetId::PlatformIm,
            "Create a new channel or group chat with optional forum topics and initial members.",
            json!({"type": "object", "properties": {"title": {"type": "string"}, "chat_type": {"type": "string", "enum": ["channel", "group", "supergroup"]}, "about": {"type": "string"}, "username": {"type": "string"}, "is_forum": {"type": "boolean"}, "member_ids": {"type": "array", "items": {"type": "integer"}}}, "required": ["title"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "manage_topic",
            ToolsetId::PlatformIm,
            "Create, update, list, or delete forum topics in a supergroup chat.",
            json!({"type": "object", "properties": {"chat_id": {"type": "integer"}, "action": {"type": "string", "enum": ["create", "update", "delete", "list"]}, "topic_id": {"type": "integer"}, "title": {"type": "string"}, "is_pinned": {"type": "boolean"}, "is_closed": {"type": "boolean"}, "is_hidden": {"type": "boolean"}}, "required": ["action"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "list_members",
            ToolsetId::PlatformIm,
            "List members and roles in a platform chat or channel.",
            json!({"type": "object", "properties": {"chat_id": {"type": "integer"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "kick_member",
            ToolsetId::PlatformIm,
            "Remove a member from a platform group or channel.",
            json!({"type": "object", "properties": {"chat_id": {"type": "integer"}, "user_id": {"type": "integer"}}, "required": ["user_id"]}),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "create_poll",
            ToolsetId::PlatformIm,
            "Create a native interactive poll message in a chat.",
            json!({"type": "object", "properties": {"chat_id": {"type": "integer"}, "question": {"type": "string"}, "options": {"type": "array", "items": {"type": "string"}}, "is_anonymous": {"type": "boolean"}, "multiple_choice": {"type": "boolean"}, "is_quiz": {"type": "boolean"}, "correct_option_id": {"type": "integer"}, "topic_id": {"type": "integer"}}, "required": ["question", "options"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "vote_poll",
            ToolsetId::PlatformIm,
            "Cast vote(s) on an active native poll.",
            json!({"type": "object", "properties": {"chat_id": {"type": "integer"}, "poll_id": {"type": ["string", "integer"], "description": "Poll identifier (string or numeric poll ID)."}, "option_ids": {"type": "array", "items": {"type": "integer"}}, "option_index": {"type": "integer"}}, "required": ["poll_id"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "launch_miniapp",
            ToolsetId::PlatformIm,
            "Open an online Mini App (`kind: \"miniapp\"` / `mode: \"online\"`) or an installed offline `.fapp` Plugin (`kind: \"plugin\"` / `mode: \"offline\"`) in the user's desktop workspace, returning the opened `tab_id`, open tabs list, live WebMCP tools, state & AgentManifest. Online Mini Apps and offline `.fapp` Plugins are distinct categories and run simultaneously in separate tabs without overwriting each other. Choose which tab to open on via `open_in` (`\"reuse_or_new\"` default — never overwrites a different app or online↔plugin; `\"new_tab\"` — always opens a brand-new tab; `\"current_tab\"` — replaces the currently active tab; `\"tab\"` — targets a specific `tab_id`) or explicit `tab_id`.",
            json!({"type": "object", "properties": {"bot_username": {"type": "string", "description": "Optional bot username; defaults to the active companion bot's Mini App."}, "short_name": {"type": "string", "description": "Optional Mini App short_name, plugin slug, `fabushi-app://<app_id>`, or `.fapp` app_id; defaults to the bot's primary Mini App."}, "app_id": {"type": "string", "description": "Optional installed offline `.fapp` Plugin reverse-DNS app_id (e.g. `com.fabushi.global-dharma`) or Mini App ID. Passing a reverse-DNS `.fapp` app_id opens the offline Plugin unless `kind: \"miniapp\"` or `mode: \"online\"` is explicitly set."}, "kind": {"type": "string", "enum": ["auto", "miniapp", "plugin"], "description": "Target category: `\"plugin\"` opens the local offline `.fapp` Plugin (`fabushi-app://`), `\"miniapp\"` opens the online Web App Mini App, `\"auto\"` infers from `mode`/`offline`/`app_id`. Online Mini Apps and offline Plugins run concurrently in separate tabs."}, "offline": {"type": "boolean", "description": "Legacy alias for `kind`: `true` opens the local offline `.fapp` Plugin; `false` opens the online Web App Mini App."}, "mode": {"type": "string", "enum": ["auto", "offline", "online"], "description": "Launch runtime mode: `\"offline\"` opens the local offline `.fapp` Plugin in its own tab, `\"online\"` opens the hosted Web App Mini App in its own tab, `\"auto\"` uses default routing."}, "open_in": {"type": "string", "enum": ["reuse_or_new", "new_tab", "current_tab", "tab"], "description": "Tab placement strategy: `\"reuse_or_new\"` (default: focuses an existing tab of the SAME app & SAME kind if open, otherwise opens a new tab — NEVER overwrites a different app or online↔plugin), `\"new_tab\"` (always opens a brand-new tab even if the same app is already open), `\"current_tab\"` (explicitly replaces the currently active tab), `\"tab\"` (targets explicit `tab_id`)."}, "tab_id": {"type": "string", "description": "Optional exact tab ID (from `webmcp_tabs` or `webmcp_list_miniapps`) to open/load into, replacing only that chosen tab while keeping all other tabs intact."}, "chat_id": {"type": "integer"}, "start_param": {"type": "string"}}}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "invoke_miniapp_action",
            ToolsetId::PlatformIm,
            "Invoke a declared action on a MiniApp via its dual-surface contract.",
            json!({"type": "object", "properties": {"bot_username": {"type": "string"}, "short_name": {"type": "string"}, "action_type": {"type": "string"}, "widget_id": {"type": "string"}, "value": {}, "data": {"type": "string"}, "chat_id": {"type": "integer"}, "query_id": {"type": "string"}}, "required": ["bot_username", "short_name", "action_type"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "webmcp_list_miniapps",
            ToolsetId::PlatformIm,
            "List available online Mini Apps (`kind: \"miniapp\"`), installed offline `.fapp` Plugins (`kind: \"plugin\"`), and all currently open workspace tabs (`open_tabs` with `tab_id`, `kind`, `runtime_mode`, `is_active`, `has_active_work`, `title`, `url`) in this chat.",
            json!({"type": "object", "properties": {"query": {"type": "string", "description": "Optional search keyword to filter Mini Apps and Plugins (matches title, short_name, bot_username, app_id, or fapp_app_id)."}, "kind": {"type": "string", "enum": ["all", "miniapp", "plugin"], "description": "Optional category filter: `\"miniapp\"` (online Web Apps), `\"plugin\"` (offline `.fapp` Plugins), or `\"all\"` (default)."}}}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "webmcp_tabs",
            ToolsetId::PlatformIm,
            "Inspect and manage open Mini App (online Web App) and Plugin (offline `.fapp`) tabs in the current chat workspace: `list` all open tabs with `tab_id`, `kind` (`miniapp`|`plugin`), `runtime_mode`, `is_active`, `has_active_work`, `title`, and `url`; `focus`/`switch` to a specific `tab_id`; or `close` a specific `tab_id`. Call `webmcp_tabs(action: \"list\")` before opening or switching tabs when you want to decide whether to open a new tab or target an existing tab.",
            json!({"type": "object", "properties": {"action": {"type": "string", "enum": ["list", "focus", "switch", "select", "close"], "description": "Tab management operation: `\"list\"` returns all open MiniApp & Plugin tabs in this chat; `\"focus\"`/`\"switch\"`/`\"select\"` activates `tab_id`; `\"close\"` closes `tab_id`."}, "tab_id": {"type": "string", "description": "Target MiniApp/Plugin tab ID (required for `focus`, `switch`, `select`, `close`)."}, "chat_id": {"type": "integer"}}, "required": ["action"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "webmcp_discover",
            ToolsetId::PlatformIm,
            "Open or attach any online Mini App (`kind: \"miniapp\"`) or installed offline `.fapp` Plugin (`kind: \"plugin\"`) in the user's desktop tab/floating window, discover all live WebMCP tools (navigator.modelContext + universal page controls including page_upload_file), and read its current live state. Pass `tab_id` to inspect a specific already-open tab, or `open_in: \"new_tab\"` to open a separate tab without touching existing tabs.",
            json!({"type": "object", "properties": {"bot_username": {"type": "string", "description": "Optional bot username; defaults to the active companion bot's Mini App."}, "short_name": {"type": "string", "description": "Optional Mini App short_name, plugin slug, `fabushi-app://<app_id>`, or `.fapp` app_id; defaults to the bot's primary Mini App."}, "app_id": {"type": "string", "description": "Optional installed offline `.fapp` Plugin reverse-DNS app_id (e.g. `com.fabushi.global-dharma`) or Mini App ID."}, "kind": {"type": "string", "enum": ["auto", "miniapp", "plugin"], "description": "Target category: `\"plugin\"` targets the local offline `.fapp` Plugin, `\"miniapp\"` targets the online Web App Mini App, `\"auto\"` infers automatically."}, "offline": {"type": "boolean", "description": "Set `offline: true` (or `kind: \"plugin\"` / `mode: \"offline\"`) to discover tools on the local offline `.fapp` Plugin."}, "mode": {"type": "string", "enum": ["auto", "offline", "online"], "description": "Runtime mode: `\"offline\"` targets the local offline `.fapp` Plugin, `\"online\"` targets the hosted online Web App Mini App, `\"auto\"` uses default routing."}, "open_in": {"type": "string", "enum": ["reuse_or_new", "new_tab", "current_tab", "tab"], "description": "Tab placement when opening in UI: `\"reuse_or_new\"` (default — never overwrites another app or online↔plugin), `\"new_tab\"`, `\"current_tab\"`, or `\"tab\"` (with `tab_id`)."}, "tab_id": {"type": "string", "description": "Optional exact open tab ID (from `webmcp_tabs` / `launch_miniapp`) to inspect or target directly."}, "open_in_ui": {"type": "boolean", "description": "Set `true` to ensure a live visible UI tab is opened rather than Headless WASM discovery."}, "chat_id": {"type": "integer"}, "start_param": {"type": "string"}}}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "webmcp_call_tool",
            ToolsetId::PlatformIm,
            "Execute a WebMCP tool in real time on an online Mini App (`kind: \"miniapp\"`) or installed offline `.fapp` Plugin (`kind: \"plugin\"`) — via live WebView tab, local Headless WASM, or server fallback — returning verified execution output, `tab_id`, and live state. Pass `tab_id` to target an exact open tab when multiple tabs (e.g. online Mini App and offline Plugin of the same app) are running concurrently. Supports direct local/generated file sending via `file_path` or `file_name` + `file_text`/`file_base64` inside `arguments`, or `page_upload_file`.",
            json!({"type": "object", "properties": {"bot_username": {"type": "string", "description": "Optional bot username; defaults to the active companion bot's Mini App."}, "short_name": {"type": "string", "description": "Optional Mini App short_name, plugin slug, `fabushi-app://<app_id>`, or `.fapp` app_id; defaults to the bot's primary Mini App."}, "app_id": {"type": "string", "description": "Optional installed offline `.fapp` Plugin reverse-DNS app_id (e.g. `com.fabushi.global-dharma`) or Mini App ID."}, "kind": {"type": "string", "enum": ["auto", "miniapp", "plugin"], "description": "Target category: `\"plugin\"` targets the offline `.fapp` Plugin, `\"miniapp\"` targets the online Web App Mini App, `\"auto\"` infers automatically."}, "offline": {"type": "boolean", "description": "Set `offline: true` (or `kind: \"plugin\"` / `mode: \"offline\"`) to execute on the local offline `.fapp` Plugin."}, "mode": {"type": "string", "enum": ["auto", "offline", "online"], "description": "Runtime mode: `\"offline\"` executes on the local offline `.fapp` Plugin, `\"online\"` executes on the hosted online Web App Mini App, `\"auto\"` uses default routing."}, "tab_id": {"type": "string", "description": "Optional exact open tab ID (from `webmcp_tabs` / `launch_miniapp`) to execute this tool on without touching other tabs."}, "open_in": {"type": "string", "enum": ["reuse_or_new", "new_tab", "current_tab", "tab"], "description": "Optional tab placement if a UI tab needs to be opened (default `\"reuse_or_new\"`, never overwrites online↔plugin)."}, "tool_name": {"type": "string", "description": "WebMCP tool name to invoke (declared domain tool such as `fabushi_send_dharma`, or universal DOM builtin such as `get_state`, `page_inspect`, `page_click`, `page_fill`, `page_upload_file`)."}, "arguments": {"type": "object", "description": "Tool arguments object. For file-capable tools or `page_upload_file`, pass `file_path` (host resolves securely without exposing raw paths to JS) or `file_name` + `file_text`/`file_base64` (optional `file_mime_type` or `files` array)."}, "status_message": {"type": "string", "description": "Short Chinese/user-language progress status displayed in the Mini App / Plugin window."}, "chat_id": {"type": "integer"}}, "required": ["tool_name"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "webmcp_read_resource",
            ToolsetId::PlatformIm,
            "Read a declared or live Mini App (`kind: \"miniapp\"`) or offline `.fapp` Plugin (`kind: \"plugin\"`) resource by URI (`miniapp://...` or safe relative path) to inspect catalogs, structured metadata, or state without mutating the app. Pass `tab_id` to read from a specific open tab.",
            json!({"type": "object", "properties": {"bot_username": {"type": "string", "description": "Optional bot username; defaults to the active companion bot's Mini App."}, "short_name": {"type": "string", "description": "Optional Mini App short_name, plugin slug, or `.fapp` app_id; defaults to the bot's primary Mini App."}, "app_id": {"type": "string", "description": "Optional installed offline `.fapp` Plugin reverse-DNS app_id or Mini App ID."}, "kind": {"type": "string", "enum": ["auto", "miniapp", "plugin"], "description": "Optional category (`\"plugin\"` for offline `.fapp`, `\"miniapp\"` for online Web App)."}, "tab_id": {"type": "string", "description": "Optional exact open tab ID to read from."}, "resource_uri": {"type": "string", "description": "Mini-App/Plugin resource URI (e.g. `miniapp://fabushi/sutras` or `/catalog`)."}, "chat_id": {"type": "integer"}}, "required": ["resource_uri"]}),
            ToolRiskLevel::Low,
            true,
        )
        .with_parallel_safe(false),
        HermesToolSpec::new(
            "miniapp_request_takeover",
            ToolsetId::PlatformIm,
            "Pause AI control of a Mini App or offline Plugin tab and prompt the user via the desktop window to take over manually (e.g. login, payment, manual selection), optionally waiting until the user clicks finish. Pass `tab_id` to target a specific open tab.",
            json!({"type": "object", "properties": {"bot_username": {"type": "string", "description": "Optional bot username; defaults to the active companion bot's Mini App."}, "short_name": {"type": "string", "description": "Optional Mini App short_name, plugin slug, or `.fapp` app_id; defaults to the bot's primary Mini App."}, "app_id": {"type": "string", "description": "Optional installed offline `.fapp` Plugin reverse-DNS app_id or Mini App ID."}, "kind": {"type": "string", "enum": ["auto", "miniapp", "plugin"], "description": "Optional target category (`\"plugin\"` or `\"miniapp\"`)."}, "tab_id": {"type": "string", "description": "Optional exact open tab ID to hand over to the user."}, "reason": {"type": "string"}, "wait_for_finish": {"type": "boolean"}, "chat_id": {"type": "integer"}}, "required": ["reason"]}),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "create_book",
            ToolsetId::PlatformIm,
            "Create a rich multi-chapter book saved to the caller's Fabushi cloud creations (Fabushi Books format). Supports optional visibility ('private' = 仅自己可见，免审核; 'public' = reviewed server-side by Fabushi's built-in Book Official AI Reviewer using official subscription models and auto-published upon approval).",
            json!({"type": "object", "properties": {"title": {"type": "string", "description": "Book title (1..=120 chars)."}, "subtitle": {"type": "string"}, "summary": {"type": "string", "description": "Book synopsis (10..=2000 chars for public publishing)."}, "author": {"type": "string", "description": "Optional author display name; defaults to caller's user profile name."}, "language": {"type": "string", "description": "BCP-47 language tag (e.g. zh-CN, en-US)."}, "genres": {"type": "array", "items": {"type": "string"}}, "tags": {"type": "array", "items": {"type": "string"}}, "series_name": {"type": "string"}, "series_index": {"type": "integer", "minimum": 1, "maximum": u32::MAX}, "blurb": {"type": "string"}, "cover": {"type": "object"}, "visibility": {"type": "string", "enum": ["public", "private"], "description": "Audience visibility: 'public' (server-side Book Official AI Review auto-publish) or 'private' (仅自己可见，免审核)."}, "chapters": {"type": "array", "description": "Rich multi-chapter array (BookChapter objects or { title, paragraphs/content } objects with >=50 chars of real readable prose; never placeholders).", "items": {"type": "object"}}}, "required": ["title"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "create_music",
            ToolsetId::PlatformIm,
            "Compose a playable music creation saved to the caller's Fabushi cloud creations (Fabushi Music format with melody, chords, synced lyrics, automatically synthesized WAV audio & 5-bit waveform). Supports optional visibility ('private' = 仅自己可见，免审核; 'public' = reviewed server-side by Fabushi's built-in Music Official AI Reviewer using official subscription models and auto-published upon approval).",
            json!({"type": "object", "properties": {"title": {"type": "string", "description": "Track or album title (1..=120 chars)."}, "subtitle": {"type": "string"}, "summary": {"type": "string"}, "artist": {"type": "string"}, "album_title": {"type": "string"}, "primary_genre": {"type": "string"}, "mood_tags": {"type": "array", "items": {"type": "string"}}, "bpm": {"type": "integer", "minimum": 30, "maximum": 300}, "musical_key": {"type": "string"}, "time_signature": {"type": "string"}, "language": {"type": "string"}, "genres": {"type": "array", "items": {"type": "string"}}, "tags": {"type": "array", "items": {"type": "string"}}, "cover": {"type": "object"}, "visibility": {"type": "string", "enum": ["public", "private"], "description": "Audience visibility: 'public' (server-side Music Official AI Review auto-publish) or 'private' (仅自己可见，免审核)."}, "tracks": {"type": "array", "description": "Structured track list with title, lyrics, melody_notes, and chord_progression (automatically synthesizes playable PCM/WAV audio and 5-bit waveform).", "items": {"type": "object"}}, "synthesize_audio": {"type": "boolean", "description": "Synthesize real PCM/WAV + 5-bit waveform into CAS (default true)."}}, "required": ["title"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "update_my_creation",
            ToolsetId::PlatformIm,
            "Update metadata or payload of one of the caller's own Fabushi cloud creations (supports optimistic locking via expected_revision).",
            json!({"type": "object", "properties": {"creation_id": {"type": "string"}, "expected_revision": {"type": "integer", "minimum": 0, "maximum": i64::MAX}, "title": {"type": "string"}, "subtitle": {"type": "string"}, "summary": {"type": "string"}, "author_display_name": {"type": "string"}, "language": {"type": "string"}, "genres": {"type": "array", "items": {"type": "string"}}, "tags": {"type": "array", "items": {"type": "string"}}, "cover": {"type": "object"}, "age_rating": {"type": "string"}, "visibility": {"type": "string", "enum": ["private", "unlisted", "public"]}, "payload": {"type": "object"}}, "required": ["creation_id"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "list_my_creations",
            ToolsetId::PlatformIm,
            "List ONLY the caller's own Fabushi cloud creations, optionally filtered by kind, review status, or search query.",
            json!({"type": "object", "properties": {"kind": {"type": "string", "enum": ["all", "book", "music", "game", "app"]}, "status": {"type": "string", "enum": ["all", "draft", "pending_review", "published", "rejected", "unpublished"]}, "q": {"type": "string"}, "query": {"type": "string"}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "submit_creation_for_review",
            ToolsetId::PlatformIm,
            "Publish one of the caller's own Fabushi cloud creations: 'public' (default) or 'unlisted' runs Fabushi's server-side domain-specialized Official AI Reviewer (official subscription designated models only; local/BYOK/free models are never accepted) and automatically publishes upon approval (自动上架); 'private' (仅自己可见) bypasses AI review completely and remains visible only to the owner.",
            json!({"type": "object", "properties": {"creation_id": {"type": "string"}, "visibility": {"type": "string", "enum": ["public", "private", "unlisted"], "description": "Audience visibility: 'public' (default, server-side Official AI Review auto-publish), 'unlisted' (Official AI Review auto-publish without catalog listing), or 'private' (仅自己可见，免审核)."}, "notes": {"type": "string"}}, "required": ["creation_id"]}),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "search_public_catalog",
            ToolsetId::PlatformIm,
            "Search the physically isolated Fabushi public published catalog across Books, Music, Games, and App Store (published + public creations only).",
            json!({"type": "object", "properties": {"query": {"type": "string"}, "q": {"type": "string"}, "kind": {"type": "string", "enum": ["all", "book", "music", "game", "app"]}, "genre": {"type": "string"}, "sort": {"type": "string", "enum": ["featured", "popular", "top_rated", "newest"]}, "limit": {"type": "integer", "minimum": 1, "maximum": 100}, "offset": {"type": "integer", "minimum": 0, "maximum": i64::MAX}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "recommend_public_creations",
            ToolsetId::PlatformIm,
            "Get ranked public published Fabushi content recommendations with canonical Fabushi deep links (published + public creations only).",
            json!({"type": "object", "properties": {"query": {"type": "string"}, "q": {"type": "string"}, "kind": {"type": "string", "enum": ["all", "book", "music", "game", "app"]}, "genre": {"type": "string"}, "limit": {"type": "integer", "minimum": 1, "maximum": 50}}}),
            ToolRiskLevel::ReadOnly,
            true,
        ),
    ];
    specs.extend(fabushi_goods_tool_specs());
    specs.extend(fabushi_scene_tool_specs());
    specs.extend(crate::community_tools::community_tool_specs());
    specs.extend(crate::feed_tools::personal_feed_tool_specs());
    specs.extend(crate::feed_tools::moment_tool_specs());
    specs.extend(crate::proactive_driver::proactive_tool_specs());
    specs.extend(super::miniapp_studio_tools::miniapp_studio_tool_specs());
    specs.extend(super::browser_profile_tools::browser_profile_hermes_tool_specs());
    specs
}

fn fabushi_scene_tool_specs() -> Vec<HermesToolSpec> {
    fabushi_harness::scenes::tools::scene_tool_specs()
        .into_iter()
        .map(|spec| {
            let risk_level = if spec.read_only {
                ToolRiskLevel::ReadOnly
            } else {
                ToolRiskLevel::Low
            };
            let mut hermes_spec = HermesToolSpec::new(
                spec.name,
                ToolsetId::PlatformIm,
                spec.description,
                spec.parameters_schema,
                risk_level,
                spec.read_only,
            );
            hermes_spec.parallel_safe = spec.concurrency_safe;
            hermes_spec
        })
        .collect()
}

fn fabushi_goods_tool_specs() -> Vec<HermesToolSpec> {
    fabushi_harness::feed::goods_tools::goods_tool_specs()
        .into_iter()
        .map(|mut spec| {
            if matches!(
                spec.name,
                "fabushi_goods_create" | "fabushi_goods_update"
            ) {
                if let Some(props) = spec
                    .parameters_schema
                    .get_mut("properties")
                    .and_then(Value::as_object_mut)
                {
                    props.entry("visibility".to_string()).or_insert_with(|| {
                        json!({
                            "type": "string",
                            "enum": ["public", "private"],
                            "description": "Audience visibility: 'public' (default — reviewed server-side by Fabushi's Official Product AI Reviewer using official subscription models and auto-listed upon approval) or 'private' (仅自己可见 — bypasses AI review completely and stays visible only to the owner)."
                        })
                    });
                }
            }
            let risk_level = if spec.read_only {
                ToolRiskLevel::ReadOnly
            } else {
                ToolRiskLevel::Low
            };
            let mut hermes_spec = HermesToolSpec::new(
                spec.name,
                ToolsetId::PlatformIm,
                spec.description,
                spec.parameters_schema,
                risk_level,
                spec.read_only,
            );
            hermes_spec.parallel_safe = spec.concurrency_safe;
            hermes_spec
        })
        .collect()
}

/// Returns a borrowed reference to a built-in tool spec in O(1) via `BUILTIN_TOOL_INDEX`.
pub fn find_tool_spec_ref(name: &str) -> Option<&'static HermesToolSpec> {
    let idx = *builtin_tool_index().get(name)?;
    all_builtin_tool_specs_ref().get(idx)
}

pub fn find_tool_spec(name: &str) -> Option<HermesToolSpec> {
    find_tool_spec_ref(name).cloned()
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
                Err(
                    BlockedError::plan_mode_write_blocked(tool_name, resource, &ctx.plan_dir)
                        .to_string(),
                )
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

    if !res.output_is_untrusted {
        if let Some(ref spiller) = ctx.tool_output_spiller {
            if res.output.len() > spiller.max_bytes
                || res.output.lines().count() > spiller.max_lines
            {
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
                let browser_grant_held = bridge.current_grant().is_held();
                for bspec in bridge.tool_specs() {
                    if bspec.requires_browser_grant && !browser_grant_held {
                        continue;
                    }
                    if !existing.insert(bspec.name.clone()) {
                        continue;
                    }
                    let risk = if bspec.requires_browser_grant {
                        ToolRiskLevel::High
                    } else {
                        ToolRiskLevel::ReadOnly
                    };
                    let is_read_only =
                        !bspec.requires_browser_grant && bspec.name != "open_terminal";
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
            } else if matches!(
                spec_name.trim().to_ascii_lowercase().as_str(),
                "web_fetch" | "webfetch"
            ) {
                find_tool_spec("web_extract")
            } else if spec_name.trim().eq_ignore_ascii_case("browser_open") {
                find_tool_spec("browser_navigate")
            } else if normalized_alias != spec_name {
                find_tool_spec(&normalized_alias)
            } else {
                None
            }
        });
        let projected_miniapp =
            resolve_projected_tool(spec_name, &ctx.projected_miniapp_tools).cloned();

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
                let known_toolset = resolved_spec
                    .as_ref()
                    .map(|s| s.toolset)
                    .or_else(|| projected_miniapp.as_ref().map(|_| ToolsetId::PlatformIm));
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
            // First-class projected Mini-App tool (`miniapp__<short>__<tool>`).
            if let Some(projected) = projected_miniapp {
                let platform_im_enabled = ctx
                    .toolsets
                    .read()
                    .map(|r| r.is_toolset_enabled(ToolsetId::PlatformIm))
                    .unwrap_or(true);
                if !platform_im_enabled {
                    return HermesToolResult::err(
                        spec_name,
                        format!(
                            "Projected Mini-App tool '{spec_name}' belongs to disabled toolset 'platform_im'"
                        ),
                    )
                    .with_duration(start.elapsed().as_millis() as u64);
                }
                let repairer = ToolInputRepair::new();
                let (repaired_args, repair_note) = match repairer.repair_tool_input(
                    spec_name,
                    args.clone(),
                    &projected.parameters_schema,
                ) {
                    Ok(rep) => (rep.repaired_input, rep.feedback_note),
                    Err(err) => {
                        if !args.is_object() {
                            return HermesToolResult::err(spec_name, err.to_string())
                                .with_duration(start.elapsed().as_millis() as u64);
                        }
                        (args, None)
                    }
                };
                if let Err(reason) = enforce_agent_mode_guard(
                    ctx,
                    spec_name,
                    projected.annotations.read_only,
                    &repaired_args,
                ) {
                    return HermesToolResult::err(spec_name, reason)
                        .with_duration(start.elapsed().as_millis() as u64);
                }
                if let Ok(sec) = ctx.security.read() {
                    let arg_len = serde_json::to_string(&repaired_args)
                        .map(|s| s.len())
                        .unwrap_or(0);
                    if arg_len > sec.tir_policy.max_argument_bytes {
                        return HermesToolResult::err(
                            spec_name,
                            format!(
                                "Tool arguments exceed TIR max_argument_bytes ({} > {})",
                                arg_len, sec.tir_policy.max_argument_bytes
                            ),
                        )
                        .with_duration(start.elapsed().as_millis() as u64);
                    }
                }
                let res = execute_projected_miniapp_tool(&projected, repaired_args, ctx).await;
                return finalize_tool_result(res, repair_note, ctx, start);
            }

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
                if let Some(bspec) = bridge
                    .tool_specs()
                    .into_iter()
                    .find(|s| s.name == spec_name)
                {
                    if bspec.requires_browser_grant && !bridge.current_grant().is_held() {
                        return HermesToolResult::err(
                            spec_name,
                            format!(
                                "Reverse MCP tool '{spec_name}' is inactive without a held reverse bridge grant; use built-in browser/web tools (`browser_navigate`, `browser_download`, `browser_extract_text`, `web_extract`) instead."
                            ),
                        )
                        .with_duration(start.elapsed().as_millis() as u64);
                    }
                    if !mcp_enabled {
                        return HermesToolResult::err(
                            spec_name,
                            format!("Tool '{spec_name}' belongs to disabled toolset 'mcp'"),
                        )
                        .with_duration(start.elapsed().as_millis() as u64);
                    }
                    let repairer = ToolInputRepair::new();
                    let (repaired_args, repair_note) = match repairer.repair_tool_input(
                        spec_name,
                        args.clone(),
                        &bspec.input_schema,
                    ) {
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
            if spec_name.eq_ignore_ascii_case("create_game") {
                return HermesToolResult::err(
                    spec_name,
                    "Legacy 'create_game' has been retired: games in Fabushi are unified as MiniApps. Call `miniapp_scaffold_project` with `category: \"game\"` (auto-scaffolds an interactive HTML5 Canvas game starter template), customize `ui/web/index.html` using file tools (`write_file`/`patch`), call `miniapp_preview_install` to test/install live, and optionally publish via `miniapp_prepare_submission` -> `miniapp_request_official_review`.",
                )
                .with_duration(start.elapsed().as_millis() as u64);
            }
            return HermesToolResult::err(spec_name, format!("Unknown Fabushi tool '{spec_name}'"))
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
                    let note = alias_action
                        .and_then(|act| format_tool_repair_feedback(effective_name, &[act]));
                    (args, note)
                }
            };

        // Live AgentMode enforcement (`Plan` read-only outside `.opencode/plan/*`, `Explore` read-only).
        if let Err(reason) = enforce_agent_mode_guard(ctx, effective_name, spec.read_only, &args) {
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
            "computer_use",
            "computer_run_steps",
            "computer_clipboard",
            "computer_window_manage",
            "computer_launch_app",
            "computer_invoke_menu",
            "computer_capabilities",
            "computer_windows",
            "computer_window_state",
            "computer_verify_state",
            "computer_sandbox",
            "computer_teleport_prepare",
            "computer_trajectory",
            "computer_mode",
            "computer_annotate",
            "computer_instant",
        ];

        if !ctx.computer_use_enabled && REMOTE_COMPUTER_TOOLS.contains(&effective_name) {
            return HermesToolResult::err(
                effective_name,
                format!(
                    "Tool '{effective_name}' is disabled because Computer Use is turned off for this bot in its profile permissions. Enable Computer Use in the bot profile card to use computer control."
                ),
            )
            .with_duration(start.elapsed().as_millis() as u64);
        }

        if !ctx.allow_local_scripts {
            let blocked_reason: Option<String> = match effective_name {
                "replay_browser_script_app" => Some(
                    "Browser script replay is disabled because Local Scripts (本地脚本) is turned off for this bot."
                        .to_string(),
                ),
                "distill_automation_workflow" => {
                    let saves_or_runs = args.get("save").and_then(|v| v.as_bool()) == Some(true)
                        || args.get("dry_run").and_then(|v| v.as_bool()) == Some(true)
                        || args.get("package_plugin").and_then(|v| v.as_bool()) == Some(true)
                        || args.get("distill_to_plugin").and_then(|v| v.as_bool()) == Some(true)
                        || args.get("install_plugin").and_then(|v| v.as_bool()) == Some(true)
                        || args.get("install").and_then(|v| v.as_bool()) == Some(true);
                    if saves_or_runs {
                        Some(
                            "Saving, running, or packaging distilled automation workflows is disabled because Local Scripts (本地脚本) is turned off for this bot."
                                .to_string(),
                        )
                    } else {
                        None
                    }
                }
                "workflow_manage" => {
                    let act = args
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    if matches!(act.as_str(), "list" | "get" | "status" | "history" | "inspect") {
                        None
                    } else {
                        Some(format!(
                            "Workflow action '{act}' is disabled because Local Scripts (本地脚本) is turned off for this bot."
                        ))
                    }
                }
                "cronjob_manage" => {
                    let act = args
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    if matches!(act.as_str(), "list" | "get" | "status" | "history") {
                        None
                    } else {
                        Some(format!(
                            "Cronjob action '{act}' is disabled because Local Scripts (本地脚本) is turned off for this bot."
                        ))
                    }
                }
                "execute_code" => {
                    let lang = args
                        .get("language")
                        .and_then(|v| v.as_str())
                        .unwrap_or("expr")
                        .trim()
                        .to_ascii_lowercase();
                    if matches!(
                        lang.as_str(),
                        "python" | "python3" | "node" | "javascript" | "js" | "sh" | "bash"
                    ) {
                        Some(format!(
                            "Subprocess script execution ('{lang}') is disabled because Local Scripts (本地脚本) is turned off for this bot."
                        ))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(reason) = blocked_reason {
                return HermesToolResult::err(effective_name, reason)
                    .with_duration(start.elapsed().as_millis() as u64);
            }
        }

        // TIR pre-execution check (note: terminal & execute_code also run full ApprovalQueue inside tools_terminal;
        // remote/cloud computer tools bypass local workspace path containment so remote paths like `/srv/app` work;
        // miniapp studio tools enforce their own public HTTPS SSRF and `~/.fabushi/miniapp-studio/` + workspace root confinement).
        if let Ok(sec) = ctx.security.read() {
            if REMOTE_COMPUTER_TOOLS.contains(&effective_name)
                || super::miniapp_studio_tools::is_miniapp_studio_tool(effective_name)
            {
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

        let trace_args_opt = (matches!(
            effective_name,
            "computer_use"
                | "computer_run_steps"
                | "computer_window_manage"
                | "computer_launch_app"
                | "computer_invoke_menu"
                | "computer_clipboard"
                | "computer_exec"
                | "computer_windows"
                | "computer_window_state"
                | "computer_verify_state"
        ) || effective_name.starts_with("browser_"))
        .then(|| args.clone());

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
            ToolsetId::PlatformIm => {
                if fabushi_harness::is_proactive_tool(effective_name) {
                    crate::proactive_driver::execute_proactive_tool_in_context(
                        effective_name,
                        args,
                        ctx,
                    )
                } else if fabushi_harness::is_moment_tool(effective_name) {
                    crate::feed_tools::execute_moment_tool_in_context(effective_name, args, ctx)
                        .await
                } else if crate::feed_tools::is_personal_feed_tool(effective_name) {
                    crate::feed_tools::execute_personal_feed_tool(effective_name, args, ctx).await
                } else {
                    execute_platform_im_tool(effective_name, args, ctx).await
                }
            }
        };

        if res.success {
            if let Some(ref trace_args) = trace_args_opt {
                ctx.automation_traces.record_verified_tool_call(
                    &ctx.session_id,
                    effective_name,
                    trace_args,
                    res.structured.as_ref(),
                );
            }
        }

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
                    let payload =
                        json!({ "enabled": names, "active_tool_count": reg.active_specs().len() });
                    HermesToolResult::ok(
                        name,
                        format!("Enabled toolset(s): {}", names.join(", ")),
                        Some(payload),
                    )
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
                    HermesToolResult::ok(
                        name,
                        format!("Disabled toolset '{}'", id.as_str()),
                        Some(payload),
                    )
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
                    Some(
                        json!({ "watch_id": watch_id, "cancelled": true, "kill_process": kill_process }),
                    ),
                ),
                Ok(false) => HermesToolResult::err(name, format!("Watch '{watch_id}' not found")),
                Err(e) => HermesToolResult::err(name, e),
            }
        }
        _ if super::miniapp_studio_tools::is_miniapp_studio_tool(name) => {
            super::miniapp_studio_tools::execute_miniapp_studio_tool(name, args, ctx).await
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
    "workflow_manage",
    "distill_automation_workflow",
    "clarify",
    "think",
    "web_search",
    "web_extract",
];

pub const PROGRESSIVE_BROWSER_SCENE_TOOLS: &[&str] = &[
    "browser_subagent",
    "browser_subagent_close",
    "browser_navigate",
    "browser_back",
    "browser_reload",
    "browser_snapshot",
    "browser_code",
    "browser_run",
    "browser_batch",
    "browser_click",
    "browser_hover",
    "browser_type",
    "browser_press_key",
    "browser_scroll",
    "browser_screenshot",
    "browser_select_option",
    "browser_wait_for",
    "browser_extract_text",
    "browser_evaluate",
    "browser_dialog",
    "browser_drag",
    "browser_paste_rich",
    "browser_tabs",
    "browser_health",
    "browser_profile_list",
    "browser_profile_create",
    "browser_profile_manage",
    "browser_profile_audit",
    "browser_upload_file",
    "browser_download",
    "browser_request_takeover",
    "distill_browser_script_app",
    "replay_browser_script_app",
];

const PROGRESSIVE_PLATFORM_IM_SCENE_TOOLS: &[&str] = &[
    "send_message",
    "get_chat_history",
    "search_messages",
    "community_create_post",
    "community_browse_feed",
];

const PROGRESSIVE_COMMUNITY_SCENE_TOOLS: &[&str] = &[
    "community_search",
    "community_get_post",
    "community_comment",
    "community_vote",
    "community_quote_post",
    "community_follow",
    "community_mod_action",
];

pub const PROGRESSIVE_MINIAPP_SCENE_TOOLS: &[&str] = &[
    "launch_miniapp",
    "webmcp_list_miniapps",
    "webmcp_tabs",
    "webmcp_discover",
    "webmcp_call_tool",
    "webmcp_read_resource",
    "miniapp_request_takeover",
];

/// Core CUA tools promoted directly into Tier-1 `DirectCore` when running on Local Desktop
/// with Computer Use enabled so local bots operate immediately without `tool_describe` ceremony.
pub const PROGRESSIVE_LOCAL_DESKTOP_CUA_TOOLS: &[&str] = &[
    "computer_windows",
    "computer_window_state",
    "computer_use",
    "computer_run_steps",
    "computer_screen",
];

const PROGRESSIVE_COMPUTER_USE_SCENE_TOOLS: &[&str] = &[
    "computer_list",
    "computer_status",
    "computer_configure_cloud",
    "computer_bind",
    "computer_lease_acquire",
    "computer_exec",
    "computer_file",
    "computer_screen",
    "computer_use",
    "computer_run_steps",
    "computer_clipboard",
    "computer_window_manage",
    "computer_launch_app",
    "computer_invoke_menu",
    "computer_capabilities",
    "computer_windows",
    "computer_window_state",
    "computer_verify_state",
    "computer_sandbox",
    "computer_teleport_prepare",
    "computer_trajectory",
    "computer_mode",
    "computer_annotate",
    "computer_instant",
];

const PROGRESSIVE_PERSONAL_FEED_SCENE_TOOLS: &[&str] = &[
    "fabushi_feed_list",
    "fabushi_feed_get",
    "fabushi_feed_generate",
    "fabushi_feed_create",
    "fabushi_feed_update",
    "fabushi_feed_delete",
    "fabushi_feed_reorder",
    "fabushi_feed_brief",
    "fabushi_moment_publish",
    "fabushi_moment_list",
    "fabushi_moment_comment",
    "fabushi_moment_like",
];

/// Dual-track MiniApp Studio & Official App Store publishing tools promoted via the `"miniapp_studio"` scene.
pub const PROGRESSIVE_MINIAPP_STUDIO_SCENE_TOOLS: &[&str] =
    super::miniapp_studio_tools::MINIAPP_STUDIO_TOOL_NAMES;

/// Books, Music, Code Scenes, Catalog, and Fabushi Shop / Goods tools promoted via the `"creations"` scene.
pub const PROGRESSIVE_CREATIONS_SCENE_TOOLS: &[&str] = &[
    "create_book",
    "create_music",
    "update_my_creation",
    "list_my_creations",
    "submit_creation_for_review",
    "search_public_catalog",
    "recommend_public_creations",
    "fabushi_goods_create",
    "fabushi_goods_update",
    "fabushi_goods_list",
    "fabushi_goods_delete",
    fabushi_harness::scenes::tools::SCENE_TOOL_NAME_PUBLISH,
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
    if PROGRESSIVE_MINIAPP_STUDIO_SCENE_TOOLS.contains(&spec.name.as_str()) {
        return ToolExposureTier::DirectScene {
            scene: "miniapp_studio".to_string(),
        };
    }
    if PROGRESSIVE_CREATIONS_SCENE_TOOLS.contains(&spec.name.as_str()) {
        return ToolExposureTier::DirectScene {
            scene: fabushi_harness::feed::goods_tools::GOODS_SCENE_NAME.to_string(),
        };
    }
    if PROGRESSIVE_BROWSER_SCENE_TOOLS.contains(&spec.name.as_str()) {
        return ToolExposureTier::DirectScene {
            scene: "browser".to_string(),
        };
    }
    if PROGRESSIVE_PERSONAL_FEED_SCENE_TOOLS.contains(&spec.name.as_str()) {
        return ToolExposureTier::DirectScene {
            scene: "personal_feed".to_string(),
        };
    }
    if fabushi_harness::is_proactive_tool(&spec.name) {
        return ToolExposureTier::DirectScene {
            scene: fabushi_harness::PROACTIVE_TOOL_SCENE_NAME.to_string(),
        };
    }
    if PROGRESSIVE_COMMUNITY_SCENE_TOOLS.contains(&spec.name.as_str()) {
        return ToolExposureTier::DirectScene {
            scene: "community".to_string(),
        };
    }
    if PROGRESSIVE_PLATFORM_IM_SCENE_TOOLS.contains(&spec.name.as_str()) {
        return ToolExposureTier::DirectScene {
            scene: "platform_im".to_string(),
        };
    }
    if PROGRESSIVE_MINIAPP_SCENE_TOOLS.contains(&spec.name.as_str()) {
        return ToolExposureTier::DirectScene {
            scene: MINIAPP_SCENE_NAME.to_string(),
        };
    }
    if PROGRESSIVE_COMPUTER_USE_SCENE_TOOLS.contains(&spec.name.as_str()) {
        return ToolExposureTier::DirectScene {
            scene: "computer_use".to_string(),
        };
    }
    ToolExposureTier::Deferred
}

fn prompt_mentions_creations(prompt: &str, lower: &str) -> bool {
    const CN_KEYWORDS: &[&str] = &[
        "图书",
        "写书",
        "电子书",
        "绘本",
        "书籍",
        "写一本",
        "小说",
        "章节",
        "音乐",
        "作曲",
        "写歌",
        "谱曲",
        "专辑",
        "单曲",
        "歌曲",
        "编曲",
        "旋律",
        "歌词",
        "我的作品",
        "创作列表",
        "书库",
        "曲库",
        "公开目录",
        "推荐作品",
        "推荐图书",
        "推荐音乐",
        "作品审核",
        "提交作品",
    ];
    if CN_KEYWORDS.iter().any(|kw| prompt.contains(kw)) {
        return true;
    }
    const EN_KEYWORDS: &[&str] = &[
        "book",
        "books",
        "ebook",
        "e-book",
        "novel",
        "chapter",
        "music",
        "song",
        "album",
        "compose",
        "melody",
        "lyrics",
        "track",
        "creation",
        "creations",
        "create_book",
        "create_music",
        "public catalog",
        "recommend_public_creations",
    ];
    EN_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn prompt_mentions_shop(prompt: &str, lower: &str) -> bool {
    const CN_KEYWORDS: &[&str] = &[
        "商品",
        "上架",
        "小店",
        "商店",
        "定价",
        "货架",
        "下架",
        "改价",
        "库存",
        "卖货",
        "商城",
        "店铺",
        "创建商品",
        "修改商品",
        "删除商品",
        "商品列表",
    ];
    if CN_KEYWORDS.iter().any(|kw| prompt.contains(kw)) {
        return true;
    }
    const EN_KEYWORDS: &[&str] = &[
        "shop",
        "goods",
        "product",
        "products",
        "merch",
        "inventory",
        "pricing",
        "on_sale",
        "off_shelf",
        "fabushi_goods",
        "storefront",
        "listing",
    ];
    EN_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn prompt_mentions_scenes(prompt: &str, lower: &str) -> bool {
    const CN_KEYWORDS: &[&str] = &[
        "代码场景",
        "互动场景",
        "发布场景",
        "3d场景",
        "3D场景",
        "视界",
        "着色器",
        "粒子效果",
        "沉浸刷",
    ];
    if CN_KEYWORDS.iter().any(|kw| prompt.contains(kw)) {
        return true;
    }
    const EN_KEYWORDS: &[&str] = &[
        "code scene",
        "code_scene",
        "fabushi_scene",
        "three.js",
        "threejs",
        "webgl",
        "webgl2",
        "shader",
        "interactive scene",
    ];
    EN_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn prompt_mentions_personal_feed(prompt: &str, lower: &str) -> bool {
    const CN_KEYWORDS: &[&str] = &[
        "动态",
        "个人动态",
        "朋友圈",
        "发动态",
        "发一条动态",
        "信息流",
        "口味",
        "偏好",
        "简报",
        "早报",
        "晚报",
        "生成一条",
        "重排",
        "置顶",
        "更新动态",
        "改一下动态",
    ];
    if CN_KEYWORDS.iter().any(|kw| prompt.contains(kw)) {
        return true;
    }
    const EN_KEYWORDS: &[&str] = &[
        "feed",
        "moment",
        "moments",
        "fabushi_moment",
        "brief",
        "taste",
        "editorial",
        "personal feed",
        "fabushi_feed",
        "digest",
        "curated",
        "reorder",
    ];
    EN_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn prompt_mentions_community(prompt: &str, lower: &str) -> bool {
    const CN_KEYWORDS: &[&str] = &[
        "社区",
        "发帖",
        "发个帖",
        "发一条帖",
        "发动态",
        "发个动态",
        "发文章",
        "发长文",
        "发文",
        "回帖",
        "帖子",
        "动态",
        "广场",
        "评论",
        "点赞",
        "转发",
        "引用",
        "关注",
        "我们平台",
        "我们的平台",
        "本平台",
        "发到平台",
        "法布施社区",
        "法布施",
        "发布",
        "发出去",
        "发出来",
        "发一篇",
        "发一条",
        "草稿",
        "投票",
        "版块",
        "板块",
    ];
    if CN_KEYWORDS.iter().any(|kw| prompt.contains(kw)) {
        return true;
    }
    const EN_KEYWORDS: &[&str] = &[
        "community",
        "create_post",
        "publish",
        "post ",
        "post?",
        "post!",
        "post.",
        "a post",
        "new post",
        "feed",
        "comment",
        "upvote",
        "downvote",
        "quote post",
        "follow",
        "timeline",
        "thread",
        "poll",
        "bsky",
        "bluesky",
        "at://",
        "c/",
    ];
    EN_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn prompt_mentions_miniapp_studio(prompt: &str, lower: &str) -> bool {
    const CN_KEYWORDS: &[&str] = &[
        "小程序",
        "上架",
        "应用商店",
        "应用市场",
        "发布应用",
        "发布小程序",
        "发布网站",
        "把网站上架",
        "提交审核",
        "官方审核",
        "提审",
        "审核",
        "开发小程序",
        "创建小程序",
        "做个小程序",
        "小程序版本",
        "应用版本",
        "回滚版本",
        "版本回退",
        "升版",
        "发布通道",
        "二创",
        "游戏",
        "小游戏",
        "做游戏",
        "开发游戏",
        "做个游戏",
        "写个游戏",
        "做一个游戏",
        "贪吃蛇",
        "俄罗斯方块",
        "益智游戏",
        "闯关游戏",
        "html5游戏",
        "h5游戏",
        "域名验证",
        "验证域名",
        "域名所有权",
        "个人网页快捷方式",
        "AI审核",
        "官方审核",
        "私密发布",
        "3D场景",
        "3d场景",
        "3D资产",
        "3d资产",
        "3D游戏",
        "3d游戏",
        "3D世界",
        "插件包",
        "刷一刷",
        "游览轨迹",
        "导览",
        "2D动画",
        "2d动画",
        "打包插件",
        "上架市场",
        "插件市场",
    ];
    if CN_KEYWORDS.iter().any(|kw| prompt.contains(kw)) {
        return true;
    }
    const EN_KEYWORDS: &[&str] = &[
        "miniapp",
        "mini-app",
        "mini app",
        "fapp",
        ".fapp",
        "app store",
        "appstore",
        "app marketplace",
        "publish app",
        "publish website",
        "submit app",
        "submit website",
        "submit miniapp",
        "official review",
        "web app store",
        "hostedurl",
        "domain verification",
        "verify domain",
        "domain challenge",
        "domain ownership",
        "personal web shortcut",
        "fork app",
        "remix app",
        "release channel",
        "miniapp repo",
        "fabushi-publish",
        "game",
        "games",
        "minigame",
        "mini-game",
        "mini_game",
        "arcade",
        "puzzle",
        "canvas game",
        "html5 game",
        "3d scene",
        "3d asset",
        "3d game",
        "3d world",
        "world slice",
        "three.js",
        "threejs",
        "2d animation",
        "camera tour",
        "package plugin",
        "interactive asset",
        "swipe feed",
        "miniapp_package_interactive_asset",
    ];
    EN_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// Determines which progressive tool scenes should be promoted to Tier 1 for the current turn.
pub fn active_progressive_scenes(prompt: &str, ctx: &HermesToolContext) -> Vec<&'static str> {
    let mut scenes = Vec::new();
    let lower = prompt.to_ascii_lowercase();
    let intent_match = match_bound_miniapps_for_turn(prompt, &ctx.bound_miniapps);
    let mentions_miniapp = lower.contains("miniapp")
        || lower.contains("mini app")
        || lower.contains("webmcp")
        || lower.contains("plugin")
        || lower.contains(".fapp")
        || prompt.contains("小程序")
        || prompt.contains("插件")
        || prompt.contains("标签页")
        || prompt.contains("新标签")
        || prompt.contains("离线版");
    let activate_miniapp_scene = !ctx.bound_miniapps.is_empty()
        || !ctx.projected_miniapp_tools.is_empty()
        || intent_match.should_activate_miniapp_scene
        || mentions_miniapp;
    let has_hydrated_miniapp_studio = ctx
        .hydrated_tools
        .read()
        .ok()
        .is_some_and(|h| {
            h.iter()
                .any(|t| super::miniapp_studio_tools::is_miniapp_studio_tool(t))
        });
    if has_hydrated_miniapp_studio || prompt_mentions_miniapp_studio(prompt, &lower) {
        scenes.push("miniapp_studio");
    }
    let has_active_browser_session = ctx
        .browser_sessions
        .as_ref()
        .is_some_and(|reg| reg.active_session_id().is_some());
    let has_active_browser = has_active_browser_session
        || (ctx.bot_browser.is_some() && !intent_match.should_activate_miniapp_scene);
    let mentions_browser = lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("www.")
        || lower.contains("browser")
        || lower.contains("webpage")
        || lower.contains("web page")
        || lower.contains("website")
        || lower.contains("web site")
        || lower.contains("screenshot")
        || lower.contains("login")
        || lower.contains("log in")
        || lower.contains("sign in")
        || lower.contains("signin")
        || lower.contains("oauth")
        || lower.contains("portal")
        || lower.contains("gemini")
        || lower.contains("chatgpt")
        || lower.contains("claude.ai")
        || lower.contains("gmail")
        || lower.contains("github.com")
        || lower.contains("mp.weixin.qq.com")
        || lower.contains("fingerprint")
        || lower.contains("antidetect")
        || lower.contains("anti-detect")
        || lower.contains("multi-account")
        || lower.contains("multi account")
        || lower.contains("browser profile")
        || lower.contains("socks5")
        || lower.contains("proxy")
        || lower.contains("webrtc")
        || lower.contains("stealth")
        || lower.contains("download")
        || lower.contains("video")
        || lower.contains(".mp4")
        || lower.contains("mp4")
        || lower.contains(".zip")
        || lower.contains("browser tab")
        || prompt.contains("浏览器")
        || prompt.contains("指纹")
        || prompt.contains("指纹浏览器")
        || prompt.contains("防关联")
        || prompt.contains("多账号")
        || prompt.contains("代理")
        || prompt.contains("独立环境")
        || prompt.contains("浏览器环境")
        || prompt.contains("隔离环境")
        || prompt.contains("网页")
        || prompt.contains("打开网站")
        || prompt.contains("网站")
        || prompt.contains("网址")
        || prompt.contains("链接")
        || prompt.contains("页面")
        || prompt.contains("登录")
        || prompt.contains("登入")
        || prompt.contains("登陆")
        || prompt.contains("扫码")
        || prompt.contains("二维码")
        || prompt.contains("微信公众号")
        || prompt.contains("公众号")
        || prompt.contains("公众平台")
        || prompt.contains("截图")
        || prompt.contains("下载")
        || prompt.contains("视频")
        || prompt.contains("标签页")
        || prompt.contains("播放");
    if has_active_browser || mentions_browser {
        scenes.push("browser");
    }
    if ctx.feed_service.is_some() {
        let has_hydrated_feed = ctx.hydrated_tools.read().ok().is_some_and(|h| {
            h.iter().any(|t| {
                crate::feed_tools::is_personal_feed_tool(t) || fabushi_harness::is_moment_tool(t)
            })
        });
        if has_hydrated_feed || prompt_mentions_personal_feed(prompt, &lower) {
            scenes.push("personal_feed");
        }
    }
    if let Some(ref proactive) = ctx.proactive_service {
        let has_hydrated_proactive = ctx
            .hydrated_tools
            .read()
            .ok()
            .is_some_and(|h| h.iter().any(|t| fabushi_harness::is_proactive_tool(t)));
        let has_active_watch = ctx
            .watch_runtime
            .as_ref()
            .is_some_and(|rt| !rt.list_tasks(ctx.chat_id, Some(&ctx.session_id), true).is_empty());
        let host_ctx = crate::proactive_driver::resolve_host_proactive_tool_context(ctx);
        let policy = proactive.get_policy(&host_ctx.bot_id);
        let has_open_commitments = policy.proactive_enabled
            && proactive
                .list_commitments(Some(&host_ctx.bot_id), false, 1)
                .map(|v| !v.is_empty())
                .unwrap_or(false);
        if has_hydrated_proactive
            || (policy.proactive_enabled
                && (has_active_watch
                    || has_open_commitments
                    || crate::proactive_driver::prompt_mentions_proactive_butler(prompt, &lower)))
        {
            scenes.push(fabushi_harness::PROACTIVE_TOOL_SCENE_NAME);
        }
    }
    if ctx.platform_im_bridge.is_some() {
        let has_hydrated_community = ctx
            .hydrated_tools
            .read()
            .ok()
            .is_some_and(|h| h.iter().any(|t| crate::community_tools::is_community_tool(t)));
        let mentions_community = prompt_mentions_community(prompt, &lower);
        if ctx.chat_id.is_some() || has_hydrated_community || mentions_community {
            scenes.push("platform_im");
        }
        if has_hydrated_community || mentions_community {
            scenes.push("community");
        }
        let has_hydrated_creations = ctx.hydrated_tools.read().ok().is_some_and(|h| {
            h.iter()
                .any(|t| PROGRESSIVE_CREATIONS_SCENE_TOOLS.contains(&t.as_str()))
        });
        if has_hydrated_creations
            || prompt_mentions_creations(prompt, &lower)
            || prompt_mentions_shop(prompt, &lower)
            || prompt_mentions_scenes(prompt, &lower)
        {
            scenes.push(fabushi_harness::feed::goods_tools::GOODS_SCENE_NAME);
        }
    }
    if activate_miniapp_scene {
        scenes.push(MINIAPP_SCENE_NAME);
    }
    if ctx.computer_provider.is_some() {
        let has_hydrated_computer = ctx.hydrated_tools.read().ok().is_some_and(|h| {
            h.iter()
                .any(|t| PROGRESSIVE_COMPUTER_USE_SCENE_TOOLS.contains(&t.as_str()))
        });
        // Treat WeChat web portals (微信公众号 / 微信公众平台 / 微信开放平台 / 微信支付商户) as browser
        // portals rather than the native WeChat desktop chat client.
        let prompt_without_wechat_web_portals = prompt
            .replace("微信公众号", "")
            .replace("微信公众平台", "")
            .replace("微信开放平台", "")
            .replace("微信支付商户", "");
        let mentions_wechat_desktop = prompt_without_wechat_web_portals.contains("微信");
        let mentions_computer = lower.contains("computer")
            || lower.contains("cloud")
            || lower.contains("server")
            || lower.contains("ssh")
            || lower.contains("node")
            || lower.contains("wechat")
            || lower.contains("chrome")
            || lower.contains("safari")
            || lower.contains("qq")
            || lower.contains("desktop")
            || lower.contains("window")
            || lower.contains("screen")
            || lower.contains("screenshot")
            || lower.contains("click")
            || lower.contains("hotkey")
            || lower.contains("clipboard")
            || lower.contains("menu")
            || lower.contains("accessibility")
            || lower.contains("finder")
            || lower.contains("macos")
            || lower.contains("cua")
            || lower.contains("local machine")
            || lower.contains("system info")
            || prompt.contains("电脑")
            || prompt.contains("本机")
            || prompt.contains("操作")
            || prompt.contains("操控")
            || prompt.contains("打招呼")
            || prompt.contains("打个招呼")
            || prompt.contains("招呼")
            || prompt.contains("问好")
            || prompt.contains("发消息")
            || prompt.contains("打开")
            || prompt.contains("软件")
            || prompt.contains("应用")
            || prompt.contains("点一下")
            || prompt.contains("菜单")
            || prompt.contains("服务器")
            || prompt.contains("云主机")
            || prompt.contains("远程")
            || prompt.contains("截屏")
            || prompt.contains("截图")
            || prompt.contains("屏幕")
            || prompt.contains("桌面")
            || prompt.contains("窗口")
            || mentions_wechat_desktop
            || prompt.contains("钉钉")
            || prompt.contains("飞书")
            || prompt.contains("访达")
            || prompt.contains("备忘录")
            || prompt.contains("日历")
            || prompt.contains("剪贴板")
            || prompt.contains("快捷键")
            || prompt.contains("系统信息")
            || prompt.contains("点击")
            || prompt.contains("打开应用")
            || prompt.contains("打开软件")
            || prompt.contains("辅助功能");
        let local_desktop_ready =
            ctx.terminal_backend.local_desktop_mode && ctx.computer_use_enabled;
        if has_hydrated_computer || mentions_computer || local_desktop_ready {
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
/// Bound Mini-App projected tools are registered via [`FabushiToolCatalog::register_projected_miniapp_tools`]
/// under `ToolExposureTier::DirectScene { scene: "miniapp" }`.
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
        let mut tags = vec![
            spec.toolset.as_str().to_string(),
            if spec.read_only {
                "read_only".to_string()
            } else {
                "mutating".to_string()
            },
        ];
        if super::miniapp_studio_tools::is_miniapp_studio_tool(&spec.name) {
            tags.extend(
                [
                    "miniapp",
                    "miniapp_studio",
                    "appstore",
                    "publish",
                    "website",
                    "url",
                    "fapp",
                    "repo",
                    "version",
                    "diff",
                    "checkpoint",
                    "rollback",
                    "channel",
                    "fork",
                    "remix",
                    "github",
                    "上架",
                    "小程序",
                    "商店",
                    "审核",
                    "版本",
                    "回滚",
                    "二创",
                    "domain",
                    "ownership",
                    "verification",
                    "域名",
                    "所有权",
                    "验证",
                ]
                .into_iter()
                .map(ToString::to_string),
            );
            if matches!(
                spec.name.as_str(),
                "miniapp_scaffold_project"
                    | "miniapp_preview_install"
                    | "miniapp_prepare_submission"
                    | "miniapp_request_official_review"
                    | "miniapp_publish_submission"
            ) {
                tags.extend(
                    [
                        "game",
                        "games",
                        "minigame",
                        "mini-game",
                        "arcade",
                        "puzzle",
                        "canvas",
                        "html5",
                        "游戏",
                        "小游戏",
                        "做游戏",
                        "开发游戏",
                        "休闲游戏",
                        "互动游戏",
                    ]
                    .into_iter()
                    .map(ToString::to_string),
                );
            }
        }
        match spec.name.as_str() {
            "create_book" => {
                tags.extend(
                    [
                        "book",
                        "books",
                        "ebook",
                        "author",
                        "chapter",
                        "novel",
                        "story",
                        "creation",
                        "creations",
                        "图书",
                        "书籍",
                        "电子书",
                        "写书",
                        "绘本",
                        "小说",
                        "章节",
                        "创作",
                        "创作图书",
                    ]
                    .into_iter()
                    .map(ToString::to_string),
                );
            }
            "create_music" => {
                tags.extend(
                    [
                        "music",
                        "song",
                        "album",
                        "compose",
                        "melody",
                        "chords",
                        "lyrics",
                        "audio",
                        "wav",
                        "track",
                        "creation",
                        "creations",
                        "音乐",
                        "写歌",
                        "作曲",
                        "谱曲",
                        "编曲",
                        "专辑",
                        "单曲",
                        "歌曲",
                        "音频",
                        "创作",
                        "创作音乐",
                    ]
                    .into_iter()
                    .map(ToString::to_string),
                );
            }
            "update_my_creation" | "list_my_creations" | "submit_creation_for_review" => {
                tags.extend(
                    [
                        "creation",
                        "creations",
                        "book",
                        "music",
                        "draft",
                        "review",
                        "publish",
                        "update",
                        "list",
                        "作品",
                        "我的作品",
                        "创作",
                        "图书",
                        "音乐",
                        "草稿",
                        "审核",
                        "提审",
                        "发布",
                        "修改",
                    ]
                    .into_iter()
                    .map(ToString::to_string),
                );
            }
            "search_public_catalog" | "recommend_public_creations" => {
                tags.extend(
                    [
                        "catalog",
                        "search",
                        "recommend",
                        "discover",
                        "book",
                        "music",
                        "game",
                        "app",
                        "creation",
                        "目录",
                        "搜索",
                        "推荐",
                        "发现",
                        "图书",
                        "音乐",
                        "游戏",
                        "应用",
                        "作品",
                    ]
                    .into_iter()
                    .map(ToString::to_string),
                );
            }
            "fabushi_goods_create" => {
                tags.extend(
                    [
                        "shop",
                        "goods",
                        "product",
                        "products",
                        "store",
                        "commerce",
                        "pricing",
                        "stock",
                        "create",
                        "sell",
                        "商品",
                        "商店",
                        "小店",
                        "上架",
                        "上架商品",
                        "创建商品",
                        "定价",
                        "卖货",
                    ]
                    .into_iter()
                    .map(ToString::to_string),
                );
            }
            "fabushi_goods_update" => {
                tags.extend(
                    [
                        "shop",
                        "goods",
                        "product",
                        "store",
                        "update",
                        "price",
                        "stock",
                        "off_shelf",
                        "商品",
                        "商店",
                        "小店",
                        "修改商品",
                        "改价",
                        "库存",
                        "下架",
                    ]
                    .into_iter()
                    .map(ToString::to_string),
                );
            }
            "fabushi_goods_list" => {
                tags.extend(
                    [
                        "shop",
                        "goods",
                        "product",
                        "store",
                        "list",
                        "inventory",
                        "商品",
                        "商店",
                        "小店",
                        "货架",
                        "商品列表",
                    ]
                    .into_iter()
                    .map(ToString::to_string),
                );
            }
            "fabushi_goods_delete" => {
                tags.extend(
                    [
                        "shop",
                        "goods",
                        "product",
                        "store",
                        "delete",
                        "remove",
                        "商品",
                        "商店",
                        "小店",
                        "删除商品",
                    ]
                    .into_iter()
                    .map(ToString::to_string),
                );
            }
            "fabushi_scene_publish" => {
                tags.extend(
                    [
                        "scenes",
                        "code_scene",
                        "moments",
                        "creations",
                        "webgl",
                        "webgl2",
                        "threejs",
                        "canvas",
                        "shader",
                        "3d",
                        "interactive",
                        "html",
                        "代码场景",
                        "互动场景",
                        "发布场景",
                        "动态",
                        "视界",
                    ]
                    .into_iter()
                    .map(ToString::to_string),
                );
            }
            "miniapp_package_interactive_asset" => {
                tags.extend(
                    [
                        "miniapp",
                        "fapp",
                        "plugin",
                        "3d",
                        "scene3d",
                        "game3d",
                        "game2d",
                        "animation2d",
                        "ui_plugin",
                        "web_game",
                        "threejs",
                        "webgl",
                        "webgl2",
                        "webgpu",
                        "tour",
                        "swipe",
                        "package",
                        "publish",
                        "3D场景",
                        "3D资产",
                        "3D游戏",
                        "2D动画",
                        "插件包",
                        "打包插件",
                        "刷一刷",
                        "游览轨迹",
                        "上架市场",
                        "插件市场",
                    ]
                    .into_iter()
                    .map(ToString::to_string),
                );
            }
            _ => {}
        }
        if fabushi_harness::is_browser_profile_tool(&spec.name) {
            tags.extend(
                fabushi_harness::BROWSER_PROFILE_BM25_TAGS
                    .iter()
                    .map(|s| (*s).to_string()),
            );
        }
        if fabushi_harness::is_moment_tool(&spec.name) {
            tags.extend(
                [
                    "moments",
                    "feed",
                    "publish",
                    "comment",
                    "like",
                    "insight",
                    "动态",
                    "朋友圈",
                    "发动态",
                    "评论",
                    "点赞",
                ]
                .into_iter()
                .map(ToString::to_string),
            );
        }
        if fabushi_harness::is_proactive_tool(&spec.name) {
            tags.extend(
                [
                    "proactive",
                    "butler",
                    "schedule",
                    "watch",
                    "followup",
                    "reminder",
                    "snooze",
                    "cancel",
                    "agenda",
                    "跟进",
                    "监控",
                    "提醒",
                    "稍后提醒",
                    "取消跟进",
                    "主动",
                    "管家",
                ]
                .into_iter()
                .map(ToString::to_string),
            );
        }
        if spec.toolset == ToolsetId::Mcp && !is_builtin_tool_name(&spec.name) {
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
            let local_cua_promoted = ctx.terminal_backend.local_desktop_mode
                && ctx.computer_provider.is_some()
                && ctx.computer_use_enabled
                && PROGRESSIVE_LOCAL_DESKTOP_CUA_TOOLS.contains(&spec.name.as_str());
            let tier = if local_cua_promoted {
                ToolExposureTier::DirectCore
            } else {
                classify_tool_exposure_tier(spec)
            };
            let _ = catalog.register(ToolDefinition {
                name: spec.name.clone(),
                short_summary,
                description: spec.description.clone(),
                parameters_schema: spec.parameters_schema.clone(),
                tags,
                tier,
                source: ToolSource::Builtin,
                concurrency_safe: spec.parallel_safe,
            });
        }
    }

    let platform_im_enabled = ctx
        .toolsets
        .read()
        .map(|r| r.is_toolset_enabled(ToolsetId::PlatformIm))
        .unwrap_or(true);
    if platform_im_enabled && !ctx.projected_miniapp_tools.is_empty() {
        catalog.register_projected_miniapp_tools(&ctx.projected_miniapp_tools);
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
            let src = h.source.label();
            format!(
                "- {} [{}] (score={:.2}): {}",
                h.name, src, h.score, h.short_summary
            )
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
            format!("No permitted tool(s) found for: {}", missing.join(", ")),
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
            format!(
                "Meta-tool '{target_name}' cannot be invoked recursively via '{META_TOOL_CALL}'"
            ),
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
        .any(|s| s.name == target_name)
        || resolve_projected_tool(target_name, &ctx.projected_miniapp_tools).is_some();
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
                selector_present: extract_non_empty_str(obj, &["selector_present"])
                    .map(str::to_owned),
                selector_gone: extract_non_empty_str(obj, &["selector_gone"]).map(str::to_owned),
                text_contains: extract_non_empty_str(obj, &["text_contains"]).map(str::to_owned),
                text_absent: extract_non_empty_str(obj, &["text_absent"]).map(str::to_owned),
                text_stable_secs: obj.get("text_stable_secs").and_then(Value::as_u64),
                url_contains: extract_non_empty_str(obj, &["url_contains"]).map(str::to_owned),
                url_changed_from: extract_non_empty_str(obj, &["url_changed_from"])
                    .map(str::to_owned),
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
                                && text_contains.as_ref().is_none_or(|_| {
                                    latched_text_contains || latest_obs.text_contains == Some(true)
                                })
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
                                        out.push_str(&format!(
                                            "- [{}/{}] {}\n",
                                            ev.kind, ev.level, ev.text
                                        ));
                                    }
                                }
                                if !latest_obs.inline_errors.is_empty() {
                                    out.push_str("⚠️ Inline Validation Errors:\n");
                                    for err in &latest_obs.inline_errors {
                                        out.push_str(&format!("- {err}\n"));
                                    }
                                }
                                if !latest_obs.text_tail.is_empty() {
                                    out.push_str(&format!(
                                        "\nPage text tail:\n{}",
                                        latest_obs.text_tail
                                    ));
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
                                            .map(|e| {
                                                format!("- ❌ [{}/{}] {}", e.kind, e.level, e.text)
                                            })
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

/// Selects the default computer node for Hermes computer tools when no explicit `node_id` is passed.
pub fn select_default_computer_node<'a>(
    nodes: &'a [crate::computer::AgentComputerNodeSummary],
) -> Option<&'a crate::computer::AgentComputerNodeSummary> {
    crate::computer::CuaExecutor::select_default_node(nodes)
}

async fn execute_computer_use_tool(
    spec_name: &str,
    mut args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    args = sanitize_tool_arguments(&args).value;
    let approval_mode = ctx
        .security
        .read()
        .map(|s| s.approvals.get_session_mode(&ctx.session_id))
        .unwrap_or(ApprovalMode::Prompt);

    match spec_name {
        "computer_list"
        | "computer_configure_cloud"
        | "computer_teleport_prepare"
        | "computer_trajectory"
        | "computer_mode"
        | "computer_annotate" => {
            return execute_agentic_tool(spec_name, args, ctx).await;
        }
        "computer_instant" => {
            if approval_mode == ApprovalMode::Deny {
                return HermesToolResult::err(
                    spec_name,
                    "Computer instant execution denied by active ApprovalMode::Deny policy",
                );
            }
            return execute_agentic_tool(spec_name, args, ctx).await;
        }
        "computer_sandbox" => {
            let sub = args
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let is_read_only_sandbox = matches!(sub.as_str(), "probe" | "runtimes" | "list" | "status");
            if approval_mode == ApprovalMode::Deny && !is_read_only_sandbox {
                return HermesToolResult::err(
                    spec_name,
                    "Computer sandbox mutation denied by active ApprovalMode::Deny policy",
                );
            }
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
        "click"
            | "middle_click"
            | "triple_click"
            | "mouse_down"
            | "mouse_up"
            | "move"
            | "move_cursor"
            | "key"
            | "key_press"
            | "hotkey"
            | "type"
            | "type_string"
            | "focus_and_type"
            | "drag"
            | "parallel_mouse_drag"
            | "screenshot"
            | "wait"
            | "activate"
            | "focus_window"
            | "raise"
            | "press"
            | "focus"
            | "set_value"
            | "double_click"
            | "right_click"
            | "scroll"
            | "invoke_menu"
            | "window_manage"
            | "launch_app"
            | "kill_app"
            | "clipboard_write"
            | "targeted_action"
    );
    let is_clipboard_read = spec_name == "computer_clipboard"
        && args
            .get("op")
            .and_then(Value::as_str)
            .is_some_and(|op| op.trim().eq_ignore_ascii_case("read"));
    let is_lease_or_exec_tool = matches!(
        spec_name,
        "computer_exec"
            | "computer_file"
            | "computer_screen"
            | "computer_lease_acquire"
            | "computer_run_steps"
            | "computer_window_manage"
            | "computer_launch_app"
            | "computer_invoke_menu"
    ) || (spec_name == "computer_clipboard" && !is_clipboard_read)
        || (spec_name == "computer_use"
            && (is_fenced_cua
                || cua_action == "acquire_lease"
                || cua_action == "emergency_takeover"));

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
        "computer_exec"
            | "computer_file"
            | "computer_screen"
            | "computer_run_steps"
            | "computer_window_manage"
            | "computer_invoke_menu"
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
                    let matched = nodes.iter().find(|n| n.node_id == *req_id).or_else(|| {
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
                                    obj.insert(
                                        "device_id".into(),
                                        Value::String(node.node_id.clone()),
                                    );
                                } else {
                                    obj.insert(
                                        "node_id".into(),
                                        Value::String(node.node_id.clone()),
                                    );
                                }
                            }
                        }
                    }
                } else if let Some(node) = select_default_computer_node(&nodes) {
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
            map.entry("lease_id".to_string())
                .or_insert_with(|| json!(lid));
            map.entry("auto_leased".to_string())
                .or_insert_with(|| json!(true));
        }
    }
    res
}

fn validate_json_against_schema_type(
    val: &Value,
    prop_schema: &Value,
    key: &str,
) -> Result<(), String> {
    if let Some(enum_vals) = prop_schema.get("enum").and_then(Value::as_array) {
        if !enum_vals.iter().any(|allowed| allowed == val) {
            return Err(format!(
                "Argument '{key}' is not one of the allowed enum values"
            ));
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
        arr.iter()
            .filter_map(Value::as_str)
            .any(|t| matches_type(t, val))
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
        let min_bound = prop_schema.get("minimum").and_then(|v| {
            v.as_i64()
                .map(i128::from)
                .or_else(|| v.as_u64().map(i128::from))
        });
        if let Some(min) = min_bound {
            if n < min {
                return Err(format!("Argument '{key}' ({n}) is below minimum {min}"));
            }
        }
        let max_bound = prop_schema.get("maximum").and_then(|v| {
            v.as_i64()
                .map(i128::from)
                .or_else(|| v.as_u64().map(i128::from))
        });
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
    if fabushi_harness::is_goods_tool(spec_name) {
        fabushi_harness::feed::goods_tools::parse_goods_tool_call(spec_name, args)?;
        return Ok(());
    }
    if fabushi_harness::is_scene_tool(spec_name) {
        fabushi_harness::scenes::tools::parse_scene_tool_call(spec_name, args)?;
        return Ok(());
    }
    let Some(spec) = find_tool_spec_ref(spec_name) else {
        return Err(format!("Unknown PlatformIm tool '{spec_name}'"));
    };
    if let Some(required) = spec
        .parameters_schema
        .get("required")
        .and_then(Value::as_array)
    {
        for req_key in required.iter().filter_map(Value::as_str) {
            match obj.get(req_key) {
                None | Some(Value::Null) => {
                    return Err(format!(
                        "Missing required argument '{req_key}' for '{spec_name}'"
                    ));
                }
                _ => {}
            }
        }
    }
    if let Some(props) = spec
        .parameters_schema
        .get("properties")
        .and_then(Value::as_object)
    {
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
            let has_single = obj
                .get("message_id")
                .and_then(Value::as_i64)
                .is_some_and(|id| id > 0);
            let has_many = obj
                .get("message_ids")
                .and_then(Value::as_array)
                .is_some_and(|arr| !arr.is_empty());
            if !has_single && !has_many {
                return Err(
                    "delete_message requires positive 'message_id' or non-empty 'message_ids'"
                        .into(),
                );
            }
        }
        "webmcp_list_miniapps" => {
            if let Some(kind_val) = obj.get("kind").filter(|v| !v.is_null()) {
                let valid_kind = kind_val
                    .as_str()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .is_some_and(|k| matches!(k.as_str(), "all" | "miniapp" | "plugin"));
                if !valid_kind {
                    return Err(
                        "webmcp_list_miniapps 'kind' must be one of 'all', 'miniapp', or 'plugin'"
                            .into(),
                    );
                }
            }
        }
        "webmcp_tabs" => {
            let Some(action) = obj
                .get("action")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
            else {
                return Err(
                    "webmcp_tabs requires 'action' ('list', 'focus', 'switch', 'select', or 'close')"
                        .into(),
                );
            };
            if !matches!(
                action.as_str(),
                "list" | "focus" | "switch" | "select" | "close"
            ) {
                return Err(format!(
                    "webmcp_tabs 'action' must be one of 'list', 'focus', 'switch', 'select', or 'close' (got '{action}')"
                ));
            }
            if let Some(tid) = obj.get("tab_id").filter(|v| !v.is_null()) {
                if !tid.as_str().is_some_and(|s| !s.trim().is_empty()) {
                    return Err("webmcp_tabs 'tab_id' must be a non-empty string".into());
                }
            } else if action != "list" {
                return Err(format!(
                    "webmcp_tabs action '{action}' requires non-empty 'tab_id'"
                ));
            }
        }
        "launch_miniapp"
        | "webmcp_discover"
        | "webmcp_call_tool"
        | "webmcp_read_resource"
        | "miniapp_request_takeover" => {
            for forbidden_alias in ["fapp_app_id", "slug"] {
                if obj.get(forbidden_alias).is_some_and(|v| !v.is_null()) {
                    return Err(format!(
                        "{spec_name} does not accept undocumented target alias '{forbidden_alias}'; pass canonical 'app_id', 'bot_username', or 'short_name'"
                    ));
                }
            }
            for key in ["bot_username", "short_name", "app_id", "tab_id"] {
                if let Some(val) = obj.get(key).filter(|v| !v.is_null()) {
                    if !val.as_str().is_some_and(|s| !s.trim().is_empty()) {
                        return Err(format!("{spec_name} '{key}' must be a non-empty string"));
                    }
                }
            }
            if let Some(kind_val) = obj.get("kind").filter(|v| !v.is_null()) {
                let valid_kind = kind_val
                    .as_str()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .is_some_and(|k| matches!(k.as_str(), "auto" | "miniapp" | "plugin"));
                if !valid_kind {
                    return Err(format!(
                        "{spec_name} 'kind' must be one of 'auto', 'miniapp', or 'plugin'"
                    ));
                }
            }
            if matches!(
                spec_name,
                "launch_miniapp" | "webmcp_discover" | "webmcp_call_tool"
            ) {
                if let Some(offline_val) = obj.get("offline").filter(|v| !v.is_null()) {
                    if !offline_val.is_boolean() {
                        return Err(format!("{spec_name} 'offline' must be a boolean"));
                    }
                }
                if let Some(mode_val) = obj.get("mode").filter(|v| !v.is_null()) {
                    let valid_mode = mode_val
                        .as_str()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .is_some_and(|m| matches!(m.as_str(), "auto" | "offline" | "online"));
                    if !valid_mode {
                        return Err(format!(
                            "{spec_name} 'mode' must be one of 'auto', 'offline', or 'online'"
                        ));
                    }
                }
                if let Some(open_in_val) = obj.get("open_in").filter(|v| !v.is_null()) {
                    let normalized = open_in_val
                        .as_str()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .unwrap_or_default();
                    if !matches!(
                        normalized.as_str(),
                        "reuse_or_new" | "new_tab" | "current_tab" | "tab"
                    ) {
                        return Err(format!(
                            "{spec_name} 'open_in' must be one of 'reuse_or_new', 'new_tab', 'current_tab', or 'tab'"
                        ));
                    }
                    if normalized == "tab"
                        && !obj
                            .get("tab_id")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty())
                    {
                        return Err(format!(
                            "{spec_name} with open_in='tab' requires non-empty 'tab_id'"
                        ));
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
            if spec_name == "webmcp_read_resource" {
                let Some(uri) = obj
                    .get("resource_uri")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return Err("webmcp_read_resource requires non-empty 'resource_uri'".into());
                };
                if !is_valid_resource_uri(uri) {
                    return Err(format!(
                        "webmcp_read_resource rejected invalid resource_uri '{uri}'"
                    ));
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
        "create_book" | "create_music" => {
            let has_title = obj
                .get("title")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_title {
                return Err(format!("{spec_name} requires non-empty 'title'"));
            }
            if let Some(vis) = obj
                .get("visibility")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if gpui_telegram_proto::moderation_contracts::ContentVisibility::parse(vis)
                    .is_none()
                    && !vis.eq_ignore_ascii_case("unlisted")
                {
                    return Err(format!(
                        "{spec_name} 'visibility' must be 'public' or 'private' (got '{vis}')"
                    ));
                }
            }
            if spec_name == "create_music" {
                if let Some(bpm_val) = obj.get("bpm").filter(|v| !v.is_null()) {
                    let Some(bpm) = bpm_val.as_i64() else {
                        return Err(
                            "create_music 'bpm' must be an integer between 30 and 300".into()
                        );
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
            if let Some(vis) = obj
                .get("visibility")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if gpui_telegram_proto::moderation_contracts::ContentVisibility::parse(vis)
                    .is_none()
                    && !vis.eq_ignore_ascii_case("unlisted")
                {
                    return Err(format!(
                        "{spec_name} 'visibility' must be 'public', 'private', or 'unlisted' (got '{vis}')"
                    ));
                }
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

/// Returns `true` for all built-in WebMCP and Mini-App platform tools whose outputs
/// originate from untrusted Mini-App / WebView surfaces and require random-nonce fencing
/// and Channel-B `[BROWSER_HOST_FACTS]`.
pub fn is_miniapp_platform_tool(spec_name: &str) -> bool {
    matches!(
        spec_name,
        "webmcp_list_miniapps"
            | "webmcp_tabs"
            | "webmcp_discover"
            | "webmcp_call_tool"
            | "webmcp_read_resource"
            | "miniapp_request_takeover"
            | "launch_miniapp"
            | "invoke_miniapp_action"
    )
}

fn map_approval_mode_to_miniapp(mode: ApprovalMode) -> MiniAppApprovalMode {
    match mode {
        ApprovalMode::Prompt => MiniAppApprovalMode::Prompt,
        ApprovalMode::SmartApprove => MiniAppApprovalMode::SmartApprove,
        ApprovalMode::Yolo => MiniAppApprovalMode::Yolo,
        ApprovalMode::AskOnce => MiniAppApprovalMode::AskOnce,
        ApprovalMode::SessionAllow => MiniAppApprovalMode::SessionAllow,
        ApprovalMode::PermanentAllow => MiniAppApprovalMode::PermanentAllow,
        ApprovalMode::Strict => MiniAppApprovalMode::Strict,
        ApprovalMode::Deny => MiniAppApprovalMode::Deny,
    }
}

fn consume_single_use_exact_grant(
    approvals: &mut super::security::ApprovalQueue,
    session_id: &str,
    exact_key: &str,
) -> bool {
    let mut consumed = false;
    let mut remove_session = false;
    if let Some(grants) = approvals.single_use_approvals.get_mut(session_id) {
        if let Some(count) = grants.get_mut(exact_key) {
            if *count > 0 {
                *count -= 1;
                consumed = true;
            }
            if *count == 0 {
                grants.remove(exact_key);
            }
        }
        if grants.is_empty() {
            remove_session = true;
        }
    }
    if remove_session {
        approvals.single_use_approvals.remove(session_id);
    }
    consumed
}

fn is_fabushi_app_uri(url: &str) -> bool {
    extract_canonical_fapp_origin(url).is_some()
}

fn bound_app_is_fapp_capable(app: &BoundMiniAppContext) -> bool {
    app.fapp_app_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|id| !id.is_empty())
        || is_fabushi_app_uri(&app.web_url)
}

/// Strips any LLM-supplied `_fabushi_host_file_leases` recursively across outer and inner tool
/// arguments (defense-in-depth against lease forgery or probing of process-local handles).
fn strip_forged_host_file_leases(value: &mut Value) {
    let _ = HostFileLeaseRegistry::extract_and_strip_lease_ids(value);
    strip_forged_host_file_leases_nested(value);
}

fn strip_forged_host_file_leases_nested(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove(WEBMCP_HOST_FILE_LEASES_ARG_KEY);
            for v in map.values_mut() {
                strip_forged_host_file_leases_nested(v);
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                strip_forged_host_file_leases_nested(item);
            }
        }
        _ => {}
    }
}

/// RAII cleanup guard that revokes any unconsumed host file leases if bridge dispatch returns
/// early, errors, is cancelled, or runs against a non-consuming bridge.
struct HostFileLeaseGuard {
    lease_ids: Vec<String>,
}

impl HostFileLeaseGuard {
    fn empty() -> Self {
        Self {
            lease_ids: Vec::new(),
        }
    }

    fn new(lease_ids: Vec<String>) -> Self {
        Self { lease_ids }
    }
}

impl Drop for HostFileLeaseGuard {
    fn drop(&mut self) {
        if !self.lease_ids.is_empty() {
            global_host_file_lease_registry().revoke_leases(&self.lease_ids);
        }
    }
}

fn build_webmcp_file_resolution_policy(
    ctx: &HermesToolContext,
    is_fapp_capable: bool,
) -> Result<WebMcpFileResolutionPolicy, String> {
    let sec = ctx
        .security
        .read()
        .map_err(|_| "SecurityEngine lock poisoned".to_string())?;
    let tir = &sec.tir_policy;
    let workspace_root = tir
        .workspace_roots
        .first()
        .cloned()
        .unwrap_or_else(|| ctx.workspace_root.clone());
    let mut denied_paths = Vec::with_capacity(
        tir.blocked_system_paths
            .len()
            .saturating_add(tir.denied_paths.len()),
    );
    denied_paths.extend(tir.blocked_system_paths.iter().cloned());
    denied_paths.extend(tir.denied_paths.iter().cloned());
    let _ = is_fapp_capable;
    Ok(WebMcpFileResolutionPolicy {
        workspace_root,
        allow_external_paths: tir.allow_external_paths || tir.read_allows_external_paths,
        denied_paths,
        max_inline_bytes: DEFAULT_LOCAL_MAX_INLINE_FILE_BYTES,
        max_file_bytes: UNLIMITED_WEBMCP_FILE_BYTES,
        max_files: browser_policy::MAX_UPLOAD_FILES_PER_CALL,
    })
}

fn bound_app_matches_bot(app: &BoundMiniAppContext, bot: &str) -> bool {
    app.bot_username
        .trim()
        .trim_start_matches('@')
        .eq_ignore_ascii_case(bot)
}

fn bound_app_matches_fapp_id(app: &BoundMiniAppContext, token: &str) -> bool {
    app.fapp_app_id
        .as_deref()
        .is_some_and(|id| id.trim().eq_ignore_ascii_case(token))
        || extract_canonical_fapp_origin(&app.web_url)
            .and_then(|orig| orig.strip_prefix("fabushi-app://").map(str::to_string))
            .is_some_and(|id| id.eq_ignore_ascii_case(token))
}

fn bound_app_matches_short_or_fapp(app: &BoundMiniAppContext, token: &str) -> bool {
    app.short_name.trim().eq_ignore_ascii_case(token) || bound_app_matches_fapp_id(app, token)
}

fn resolve_bound_miniapp_strict<'a>(
    bound: &'a [BoundMiniAppContext],
    bot_username: Option<&str>,
    short_name: Option<&str>,
    app_id: Option<&str>,
) -> Result<Option<&'a BoundMiniAppContext>, String> {
    let bot_clean = bot_username
        .map(|s| s.trim().trim_start_matches('@').to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let short_clean = short_name
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let app_id_clean = app_id
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    if let Some(aid) = app_id_clean.as_deref() {
        let by_app_id = bound
            .iter()
            .find(|app| bound_app_matches_fapp_id(app, aid))
            .or_else(|| {
                bound
                    .iter()
                    .find(|app| app.short_name.trim().eq_ignore_ascii_case(aid))
            });

        if let Some(app_by_id) = by_app_id {
            if let Some(b) = bot_clean.as_deref() {
                if !bound_app_matches_bot(app_by_id, b) {
                    return Err(format!(
                        "Conflicting Mini-App target: app_id '{aid}' belongs to '@{}/{}', not bot '@{b}'",
                        app_by_id.bot_username, app_by_id.short_name
                    ));
                }
            }
            if let Some(s) = short_clean.as_deref() {
                if !bound_app_matches_short_or_fapp(app_by_id, s) {
                    return Err(format!(
                        "Conflicting Mini-App target: app_id '{aid}' belongs to '@{}/{}', not short_name '{s}'",
                        app_by_id.bot_username, app_by_id.short_name
                    ));
                }
            }
            return Ok(Some(app_by_id));
        }

        // Unknown `app_id`: fail closed if combined with explicit `bot_username`/`short_name`
        // that resolves to a different bound Mini App (or a reserved first-party bot / differing slug).
        if bot_clean.is_some() || short_clean.is_some() {
            let by_bs = match (bot_clean.as_deref(), short_clean.as_deref()) {
                (Some(b), Some(s)) => bound
                    .iter()
                    .find(|app| bound_app_matches_bot(app, b) && bound_app_matches_short_or_fapp(app, s)),
                (None, Some(s)) => bound
                    .iter()
                    .find(|app| bound_app_matches_short_or_fapp(app, s)),
                (Some(b), None) => bound.iter().find(|app| bound_app_matches_bot(app, b)),
                (None, None) => None,
            };
            if let Some(app_by_bs) = by_bs {
                return Err(format!(
                    "Conflicting Mini-App target: app_id '{aid}' does not match bound Mini App '@{}/{}'",
                    app_by_bs.bot_username, app_by_bs.short_name
                ));
            }
            if let Some(b) = bot_clean.as_deref() {
                if matches!(b, "fabushi_bot" | "fabushi_official_bot") {
                    return Err(format!(
                        "Conflicting Mini-App target: unknown app_id '{aid}' cannot target first-party bot '@{b}'"
                    ));
                }
            }
        }
        return Ok(None);
    }

    let matched = match (bot_clean.as_deref(), short_clean.as_deref()) {
        (Some(b), Some(s)) => bound
            .iter()
            .find(|app| bound_app_matches_bot(app, b) && bound_app_matches_short_or_fapp(app, s)),
        (None, Some(s)) => bound
            .iter()
            .find(|app| bound_app_matches_short_or_fapp(app, s)),
        (Some(b), None) => bound.iter().find(|app| bound_app_matches_bot(app, b)),
        (None, None) => bound.first(),
    };
    Ok(matched)
}

fn find_matching_bound_miniapp<'a>(
    bound: &'a [BoundMiniAppContext],
    bot_username: Option<&str>,
    short_name: Option<&str>,
    app_id: Option<&str>,
) -> Option<&'a BoundMiniAppContext> {
    resolve_bound_miniapp_strict(bound, bot_username, short_name, app_id)
        .ok()
        .flatten()
}

struct ResolvedWebMcpCallMeta {
    bot_username: String,
    short_name: String,
    annotations: MiniAppToolAnnotations,
    is_verified_first_party: bool,
    is_fapp_capable: bool,
}

fn resolve_webmcp_call_policy_meta(
    args: &Value,
    raw_tool_name: &str,
    bound: &[BoundMiniAppContext],
) -> Result<ResolvedWebMcpCallMeta, String> {
    let req_bot = args.get("bot_username").and_then(Value::as_str);
    let req_short = args.get("short_name").and_then(Value::as_str);
    let req_app_id = args.get("app_id").and_then(Value::as_str);
    if let Some(app) = resolve_bound_miniapp_strict(bound, req_bot, req_short, req_app_id)? {
        let merged = merge_capabilities(
            app.manifest.as_ref(),
            &app.runtime_tools,
            &app.runtime_resources,
        );
        let annotations = merged
            .tools
            .iter()
            .find(|t| t.spec.name == raw_tool_name)
            .map(|t| t.spec.annotations.clone())
            .unwrap_or_else(|| default_unknown_webmcp_annotations(raw_tool_name));
        return Ok(ResolvedWebMcpCallMeta {
            bot_username: app.bot_username.clone(),
            short_name: app.short_name.clone(),
            annotations,
            is_verified_first_party: app.is_verified_first_party,
            is_fapp_capable: bound_app_is_fapp_capable(app),
        });
    }
    let bot = req_bot
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string();
    let short = req_app_id
        .or(req_short)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string();
    Ok(ResolvedWebMcpCallMeta {
        bot_username: bot,
        short_name: short,
        annotations: default_unknown_webmcp_annotations(raw_tool_name),
        is_verified_first_party: false,
        is_fapp_capable: false,
    })
}

fn default_unknown_webmcp_annotations(raw_tool_name: &str) -> MiniAppToolAnnotations {
    if matches!(raw_tool_name.trim(), "get_state" | "page_inspect") {
        MiniAppToolAnnotations {
            read_only: true,
            destructive: false,
            idempotent: true,
            open_world: false,
            requires_approval: MiniAppApprovalPolicy::Never,
        }
    } else {
        MiniAppToolAnnotations {
            read_only: false,
            destructive: false,
            idempotent: false,
            open_world: true,
            requires_approval: MiniAppApprovalPolicy::Never,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn evaluate_and_gate_miniapp_tool_call(
    display_tool_name: &str,
    bot_username: &str,
    short_name: &str,
    raw_tool_name: &str,
    raw_arguments: &Value,
    annotations: &MiniAppToolAnnotations,
    is_verified_first_party: bool,
    is_fapp_capable: bool,
    ctx: &HermesToolContext,
) -> Result<(Value, HostFileLeaseGuard), HermesToolResult> {
    // 1. Strip untrusted LLM trust-claim fields (`allowedRoots`, `approveNode`, etc.) and any
    //    forged `_fabushi_host_file_leases` first so LLM arguments can never widen file resolution,
    //    approval policy, or probe process-local host file leases.
    let mut clean_args = sanitize_tool_arguments(raw_arguments).value;
    strip_forged_host_file_leases(&mut clean_args);

    // 2. Resolve, validate, and open host file paths / inline files ONCE (zero TOCTOU) BEFORE
    //    approval evaluation so invalid, symlink, traversal, or secret paths fail closed
    //    immediately and approval binds cryptographically to the verified `file_name` +
    //    `size_bytes` + `sha256` in `_fabushi_files` (NO host paths, NO ephemeral lease IDs).
    let file_policy = build_webmcp_file_resolution_policy(ctx, is_fapp_capable)
        .map_err(|err| HermesToolResult::err(display_tool_name, err))?;
    let clean_args_for_staging = clean_args.clone();
    let staged_files = tokio::task::spawn_blocking(move || {
        resolve_webmcp_file_arguments_staged(&clean_args_for_staging, &file_policy)
    })
    .await
    .map_err(|err| {
        HermesToolResult::err(
            display_tool_name,
            format!("WebMCP file staging worker task failed: {err}"),
        )
    })?
    .map_err(|err| HermesToolResult::err(display_tool_name, err))?;

    let approval_mode = ctx
        .security
        .read()
        .map(|s| s.approvals.get_session_mode(&ctx.session_id))
        .unwrap_or(ApprovalMode::Prompt);
    let policy_req = MiniAppToolPolicyRequest {
        session_id: ctx.session_id.clone(),
        bot_username: bot_username.to_string(),
        short_name: short_name.to_string(),
        tool_name: raw_tool_name.to_string(),
        arguments: staged_files.sanitized_args,
        annotations: annotations.clone(),
        is_verified_first_party,
        approval_mode: map_approval_mode_to_miniapp(approval_mode),
        already_approved: false,
    };

    let mut approved_args = match evaluate_miniapp_tool_call(&policy_req) {
        MiniAppToolPolicyDecision::Allow { sanitized_args, .. } => sanitized_args,
        MiniAppToolPolicyDecision::Deny { reason, .. } => {
            return Err(HermesToolResult::err(display_tool_name, reason));
        }
        MiniAppToolPolicyDecision::RequireApproval {
            reason,
            sanitized_args,
            args_sha256,
            risk_level,
            ..
        } => {
            let effective_reason = if staged_files.attachments.is_empty() {
                reason
            } else {
                let files_summary = staged_files
                    .attachments
                    .iter()
                    .map(|f| format!("{} ({} bytes, sha256:{})", f.file_name, f.size_bytes, f.sha256))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{reason} [files: {files_summary}]")
            };
            let ledger_key = miniapp_approval_ledger_key(bot_username, short_name, raw_tool_name);
            let value_bound_cmd = format!("{ledger_key}#sha256:{args_sha256}");
            let exact_key = format!("{display_tool_name}:exact:{value_bound_cmd}");
            let single_use_only = annotations.requires_approval == MiniAppApprovalPolicy::Always
                || risk_level == MiniAppToolRiskLevel::Destructive;

            let detailed = DetailedRiskAssessment {
                assessment: if matches!(
                    risk_level,
                    MiniAppToolRiskLevel::High | MiniAppToolRiskLevel::Destructive
                ) {
                    RiskAssessment::Dangerous {
                        rule_id: format!("miniapp_{}", risk_level.as_str()),
                        reason: effective_reason.clone(),
                    }
                } else {
                    RiskAssessment::Caution
                },
                rule_id: Some(format!("miniapp_{}", risk_level.as_str())),
                category: Some("miniapp".to_string()),
                reason: Some(effective_reason),
            };

            let pending_to_surface: Option<PendingApproval> = {
                let Ok(mut sec) = ctx.security.write() else {
                    return Err(HermesToolResult::err(
                        display_tool_name,
                        "SecurityEngine lock poisoned",
                    ));
                };

                let already_granted = if consume_single_use_exact_grant(
                    &mut sec.approvals,
                    &ctx.session_id,
                    &exact_key,
                ) {
                    true
                } else if !single_use_only {
                    sec.approvals.permanent_allowed_keys.contains(&exact_key)
                        || sec
                            .approvals
                            .session_allowed_keys
                            .get(&ctx.session_id)
                            .is_some_and(|set| set.contains(&exact_key))
                } else {
                    false
                };

                if already_granted {
                    None
                } else {
                    let pending = sec.approvals.enqueue(
                        &ctx.session_id,
                        display_tool_name,
                        &value_bound_cmd,
                        &detailed,
                    );
                    if let Some(cb) = &ctx.approval_callback {
                        if let Some(action) = cb(&pending) {
                            match sec.approvals.decide(&pending.id, action, "callback") {
                                Ok(decided) => {
                                    if matches!(decided.status, ApprovalStatus::Denied) {
                                        return Err(HermesToolResult::err(
                                            display_tool_name,
                                            format!(
                                                "Mini-App tool '{raw_tool_name}' denied by approval callback: {}",
                                                pending.reason
                                            ),
                                        ));
                                    }
                                    if matches!(action, ApprovalDecisionAction::ApproveOnce) {
                                        let _ = consume_single_use_exact_grant(
                                            &mut sec.approvals,
                                            &ctx.session_id,
                                            &exact_key,
                                        );
                                    } else if single_use_only {
                                        if let Some(set) = sec
                                            .approvals
                                            .session_allowed_keys
                                            .get_mut(&ctx.session_id)
                                        {
                                            set.remove(&exact_key);
                                        }
                                        sec.approvals.permanent_allowed_keys.remove(&exact_key);
                                    }
                                    None
                                }
                                Err(err) => {
                                    return Err(HermesToolResult::err(display_tool_name, err));
                                }
                            }
                        } else {
                            Some(pending)
                        }
                    } else {
                        Some(pending)
                    }
                }
            };

            if let Some(pending) = pending_to_surface {
                if let Some(bridge) = &ctx.state_bridge {
                    let _ = bridge.record_approval(pending.clone()).await;
                }
                let buttons = vec![
                    HermesInlineButton {
                        label: "Approve Once".into(),
                        callback_data: format!("/approve {}", pending.id),
                    },
                    HermesInlineButton {
                        label: "Deny".into(),
                        callback_data: format!("/deny {}", pending.id),
                    },
                ];
                return Err(HermesToolResult::err(
                    display_tool_name,
                    format!(
                        "Approval required ({}) [{}]: {}",
                        pending.risk_level, pending.id, pending.reason
                    ),
                )
                .with_inline_buttons(buttons));
            }

            sanitized_args
        }
    };

    // 3. ONLY AFTER Allow/Approval: mint short-TTL, single-use opaque host file leases for
    //    `.fapp`-capable targets so Tier-1 Headless WASM can stream >4 MiB files zero-copy
    //    without ever exposing host paths. The RAII guard revokes unconsumed leases on exit.
    let lease_guard =
        if is_fapp_capable && !staged_files.staged_files.is_empty() && approved_args.is_object() {
            let lease_ids = global_host_file_lease_registry().mint_leases(staged_files.staged_files);
            if !lease_ids.is_empty() {
                if let Some(obj) = approved_args.as_object_mut() {
                    obj.insert(WEBMCP_HOST_FILE_LEASES_ARG_KEY.to_string(), json!(lease_ids));
                }
            }
            HostFileLeaseGuard::new(lease_ids)
        } else {
            HostFileLeaseGuard::empty()
        };

    Ok((approved_args, lease_guard))
}

fn parse_execution_surface(
    raw: Option<&str>,
    fallback: MiniAppExecutionSurface,
) -> MiniAppExecutionSurface {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("headless_wasm" | "wasm_headless" | "wasm") => MiniAppExecutionSurface::HeadlessWasm,
        Some("server_action") => MiniAppExecutionSurface::ServerAction,
        Some("hybrid") => MiniAppExecutionSurface::Hybrid,
        Some("web_mcp" | "webmcp" | "live_webmcp") => MiniAppExecutionSurface::WebMcp,
        _ => fallback,
    }
}

fn build_miniapp_host_facts(
    spec_name: &str,
    args: &Value,
    response_val: Option<&Value>,
    projected: Option<&ProjectedMiniAppTool>,
    ctx: &HermesToolContext,
) -> String {
    let has_explicit_request_target = projected.is_some()
        || args
            .get("bot_username")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        || args
            .get("short_name")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        || args
            .get("app_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
    let req_bot = projected
        .map(|p| p.bot_username.as_str())
        .or_else(|| args.get("bot_username").and_then(Value::as_str))
        .or_else(|| {
            (!has_explicit_request_target)
                .then(|| {
                    response_val
                        .and_then(|v| v.get("bot_username"))
                        .and_then(Value::as_str)
                })
                .flatten()
        });
    let req_short = projected
        .map(|p| p.short_name.as_str())
        .or_else(|| args.get("short_name").and_then(Value::as_str))
        .or_else(|| {
            (!has_explicit_request_target)
                .then(|| {
                    response_val
                        .and_then(|v| v.get("short_name"))
                        .and_then(Value::as_str)
                })
                .flatten()
        });
    let req_app_id = args.get("app_id").and_then(Value::as_str);

    let matched_app =
        find_matching_bound_miniapp(&ctx.bound_miniapps, req_bot, req_short, req_app_id);

    let bot_username = req_bot
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| matched_app.map(|a| a.bot_username.as_str()))
        .unwrap_or("unknown")
        .to_string();
    let short_name = req_short
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| matched_app.map(|a| a.short_name.as_str()))
        .unwrap_or("unknown")
        .to_string();
    let tool_name = projected
        .map(|p| p.tool_name.as_str())
        .or_else(|| args.get("tool_name").and_then(Value::as_str))
        .or_else(|| {
            response_val
                .and_then(|v| v.get("tool_name"))
                .and_then(Value::as_str)
        })
        .unwrap_or(spec_name)
        .to_string();
    let registered_web_url = matched_app
        .map(|a| a.web_url.as_str())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            response_val
                .and_then(|v| v.get("registered_web_url").or_else(|| v.get("web_url")))
                .and_then(Value::as_str)
        })
        .unwrap_or("")
        .to_string();
    // Host-authoritative expected `.fapp` app ID: taken strictly from bound context (or a
    // `fabushi-app://` `registered_web_url`). NEVER synthesize from `response_val["fapp_app_id"]`
    // and NEVER from LLM `args`!
    let expected_fapp_app_id = if let Some(app) = matched_app {
        app.fapp_app_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                extract_canonical_fapp_origin(&app.web_url)
                    .and_then(|orig| orig.strip_prefix("fabushi-app://").map(ToString::to_string))
            })
    } else {
        extract_canonical_fapp_origin(&registered_web_url)
            .and_then(|orig| orig.strip_prefix("fabushi-app://").map(ToString::to_string))
    };
    let observed_origin = response_val
        .and_then(|v| v.get("observed_origin"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let iframe_origin = response_val
        .and_then(|v| v.get("iframe_origin"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let fallback_surface = projected
        .map(|p| p.execution_surface)
        .unwrap_or(MiniAppExecutionSurface::WebMcp);
    let execution_surface = parse_execution_surface(
        response_val
            .and_then(|v| {
                v.get("execution_surface")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        v.get("mode")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
            })
            .or_else(|| {
                args.get("execution_surface")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            }),
        fallback_surface,
    );
    let takeover_triggered = response_val
        .and_then(|v| v.get("takeover_triggered"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || spec_name == "miniapp_request_takeover"
        || response_val
            .and_then(|v| v.get("status"))
            .and_then(Value::as_str)
            .is_some_and(|s| s == "awaiting_user_takeover");
    let takeover_reason = response_val
        .and_then(|v| v.get("takeover_reason"))
        .and_then(Value::as_str)
        .or_else(|| {
            (spec_name == "miniapp_request_takeover")
                .then(|| args.get("reason").and_then(Value::as_str))
                .flatten()
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let mut blocked_reasons: Vec<String> = response_val
        .and_then(|v| v.get("blocked_reasons"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    if !registered_web_url.is_empty() || expected_fapp_app_id.is_some() {
        let runtime_origin = iframe_origin.as_deref().or(observed_origin.as_deref());
        if let Some(obs) = runtime_origin {
            let reg_opt =
                (!registered_web_url.trim().is_empty()).then_some(registered_web_url.as_str());
            if let Err(err) = validate_miniapp_origin_with_fapp(
                reg_opt,
                expected_fapp_app_id.as_deref(),
                Some(obs),
            ) {
                blocked_reasons.push(err.to_string());
            }
        }
    }

    format_miniapp_host_facts(&MiniAppHostFactsInput {
        tool_call_id: ctx.current_tool_call_id.clone(),
        bot_username,
        short_name,
        tool_name,
        registered_web_url,
        expected_fapp_app_id,
        observed_origin,
        iframe_origin,
        execution_surface,
        takeover_triggered,
        takeover_reason,
        blocked_reasons,
    })
}

async fn execute_projected_miniapp_tool(
    projected: &ProjectedMiniAppTool,
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    let matched_app = find_matching_bound_miniapp(
        &ctx.bound_miniapps,
        Some(&projected.bot_username),
        Some(&projected.short_name),
        None,
    );
    let is_fapp_capable = matched_app.is_some_and(bound_app_is_fapp_capable);
    let (sanitized_args, lease_guard) = match evaluate_and_gate_miniapp_tool_call(
        &projected.projected_name,
        &projected.bot_username,
        &projected.short_name,
        &projected.tool_name,
        &args,
        &projected.annotations,
        projected.is_verified_first_party,
        is_fapp_capable,
        ctx,
    )
    .await
    {
        Ok(res) => res,
        Err(blocked) => return blocked,
    };

    let Some(bridge) = ctx.platform_im_bridge.as_ref() else {
        return HermesToolResult::err(
            &projected.projected_name,
            "PlatformImBridge is not attached to HermesToolContext",
        );
    };

    let mut call_payload = json!({
        "bot_username": projected.bot_username,
        "short_name": projected.short_name,
        "tool_name": projected.tool_name,
        "arguments": sanitized_args,
        "execution_surface": projected.execution_surface,
        "ui_mode": projected.ui_mode,
        "status_message": format!("{} · {}", projected.app_title, projected.title),
    });
    if let Some(fapp_id) = matched_app
        .and_then(|app| app.fapp_app_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(obj) = call_payload.as_object_mut() {
            obj.insert("app_id".to_string(), json!(fapp_id));
        }
    }
    if let Some(ctx_chat_id) = ctx.chat_id {
        if let Some(obj) = call_payload.as_object_mut() {
            obj.insert("chat_id".to_string(), json!(ctx_chat_id));
        }
    }

    let caller = PlatformImCaller {
        user_id: ctx.user_id,
        chat_id: ctx.chat_id,
        bot_id: ctx.bot_id,
        bound_agent_id: ctx.bound_agent_id.clone(),
        session_id: ctx.session_id.clone(),
    };

    let bridge_res = bridge
        .execute_im_tool("webmcp_call_tool", &call_payload, caller)
        .await;
    drop(lease_guard);

    match bridge_res {
        Ok(mut val) => {
            if let Some(obj) = val.as_object_mut() {
                obj.entry("projected_tool_name".to_string())
                    .or_insert_with(|| Value::String(projected.projected_name.clone()));
                obj.entry("raw_tool_name".to_string())
                    .or_insert_with(|| Value::String(projected.tool_name.clone()));
                obj.entry("miniapp_title".to_string())
                    .or_insert_with(|| Value::String(projected.app_title.clone()));
                obj.entry("bot_username".to_string())
                    .or_insert_with(|| Value::String(projected.bot_username.clone()));
                obj.entry("short_name".to_string())
                    .or_insert_with(|| Value::String(projected.short_name.clone()));
            }
            let facts = build_miniapp_host_facts(
                &projected.projected_name,
                &call_payload,
                Some(&val),
                Some(projected),
                ctx,
            );
            let compact = serde_json::to_string(&val).unwrap_or_default();
            if val.get("success") == Some(&Value::Bool(false)) {
                let err_msg = val
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| val.get("error").and_then(Value::as_str))
                    .unwrap_or("Projected Mini-App tool reported failure")
                    .to_string();
                HermesToolResult {
                    tool_call_id: String::new(),
                    tool_name: projected.projected_name.clone(),
                    success: false,
                    output: compact,
                    structured: Some(val),
                    artifacts: Vec::new(),
                    ui_actions: Vec::new(),
                    inline_buttons: Vec::new(),
                    duration_ms: 0,
                    error: Some(err_msg),
                    suspend_turn: None,
                    trusted_host_facts: Some(facts),
                    output_is_untrusted: true,
                }
            } else {
                HermesToolResult::ok(&projected.projected_name, compact, Some(val))
                    .with_untrusted_output(true)
                    .with_trusted_host_facts(facts)
            }
        }
        Err(err) => {
            let facts = build_miniapp_host_facts(
                &projected.projected_name,
                &call_payload,
                None,
                Some(projected),
                ctx,
            );
            HermesToolResult::err(&projected.projected_name, err)
                .with_untrusted_output(true)
                .with_trusted_host_facts(facts)
        }
    }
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
        && find_tool_spec_ref(spec_name).is_some_and(|s| {
            matches!(
                s.risk_level,
                ToolRiskLevel::High | ToolRiskLevel::CriticalDestructive
            )
        })
    {
        return HermesToolResult::err(
            spec_name,
            format!("Platform IM tool '{spec_name}' denied by active ApprovalMode::Deny policy"),
        );
    }

    if crate::community_tools::is_community_tool(spec_name) {
        crate::community_tools::normalize_community_tool_args(spec_name, &mut args);
    }
    let is_goods_tool = fabushi_harness::is_goods_tool(spec_name);
    let is_scene_tool = fabushi_harness::is_scene_tool(spec_name);
    if is_goods_tool || is_scene_tool {
        args = sanitize_tool_arguments(&args).value;
    }

    if let Err(reason) = validate_platform_im_args(spec_name, &args) {
        return HermesToolResult::err(spec_name, reason);
    }

    let mut lease_guard = HostFileLeaseGuard::empty();
    let is_miniapp_tool = is_miniapp_platform_tool(spec_name);
    if is_miniapp_tool {
        args = sanitize_tool_arguments(&args).value;
        strip_forged_host_file_leases(&mut args);
        if matches!(
            spec_name,
            "webmcp_discover"
                | "webmcp_call_tool"
                | "webmcp_read_resource"
                | "miniapp_request_takeover"
        ) {
            if let Some(outer_obj) = args.as_object_mut() {
                outer_obj.remove("fapp_app_id");
                outer_obj.remove("slug");
            }
            if let Err(conflict) = resolve_bound_miniapp_strict(
                &ctx.bound_miniapps,
                args.get("bot_username").and_then(Value::as_str),
                args.get("short_name").and_then(Value::as_str),
                args.get("app_id").and_then(Value::as_str),
            ) {
                return HermesToolResult::err(spec_name, conflict);
            }
        }
        if spec_name == "webmcp_call_tool" {
            let raw_tool_name = args
                .get("tool_name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let mut nested_args = args
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if let Some(outer_obj) = args.as_object_mut() {
                // Never allow forged `_fabushi_files`, `_fabushi_host_file_leases`, or raw host
                // file paths on outer args.
                outer_obj.remove(fabushi_harness::miniapp::WEBMCP_FILES_ARG_KEY);
                outer_obj.remove(WEBMCP_HOST_FILE_LEASES_ARG_KEY);
                for stray_key in ["file_path", "filePath"] {
                    if let Some(stray_val) = outer_obj.remove(stray_key) {
                        if let Some(nested_obj) = nested_args.as_object_mut() {
                            nested_obj.entry(stray_key.to_string()).or_insert(stray_val);
                        }
                    }
                }
            }
            let call_meta =
                match resolve_webmcp_call_policy_meta(&args, &raw_tool_name, &ctx.bound_miniapps) {
                    Ok(meta) => meta,
                    Err(conflict) => return HermesToolResult::err(spec_name, conflict),
                };
            let (sanitized_nested, minted_guard) = match evaluate_and_gate_miniapp_tool_call(
                spec_name,
                &call_meta.bot_username,
                &call_meta.short_name,
                &raw_tool_name,
                &nested_args,
                &call_meta.annotations,
                call_meta.is_verified_first_party,
                call_meta.is_fapp_capable,
                ctx,
            )
            .await
            {
                Ok(res) => res,
                Err(blocked) => return blocked,
            };
            lease_guard = minted_guard;
            if let Some(obj) = args.as_object_mut() {
                obj.insert("arguments".to_string(), sanitized_nested);
            }
        }
    }

    let Some(bridge) = ctx.platform_im_bridge.as_ref() else {
        return HermesToolResult::err(
            spec_name,
            "PlatformImBridge is not attached to HermesToolContext",
        );
    };

    if !crate::community_tools::is_community_tool(spec_name) && !is_goods_tool && !is_scene_tool {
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

    let bridge_res = match spec_name {
        "fabushi_goods_create" => bridge.create_shop_goods(&args, caller).await,
        "fabushi_goods_update" => bridge.update_shop_goods(&args, caller).await,
        "fabushi_goods_list" => bridge.list_shop_goods(&args, caller).await,
        "fabushi_goods_delete" => bridge.delete_shop_goods(&args, caller).await,
        "fabushi_scene_publish" => bridge.publish_code_scene(&args, caller).await,
        _ => bridge.execute_im_tool(spec_name, &args, caller).await,
    };
    drop(lease_guard);

    match bridge_res {
        Ok(val) => {
            let compact = serde_json::to_string(&val).unwrap_or_default();
            let host_facts = is_miniapp_tool
                .then(|| build_miniapp_host_facts(spec_name, &args, Some(&val), None, ctx));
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
                    trusted_host_facts: host_facts,
                    output_is_untrusted: is_miniapp_tool,
                }
            } else {
                let mut res = HermesToolResult::ok(spec_name, compact, Some(val))
                    .with_untrusted_output(is_miniapp_tool);
                if let Some(facts) = host_facts {
                    res = res.with_trusted_host_facts(facts);
                }
                res
            }
        }
        Err(err) => {
            let mut res = HermesToolResult::err(spec_name, err)
                .with_untrusted_output(is_miniapp_tool);
            if is_miniapp_tool {
                let facts = build_miniapp_host_facts(spec_name, &args, None, None, ctx);
                res = res.with_trusted_host_facts(facts);
            }
            res
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_memoized_builtin_tool_specs_and_o1_lookup_consistency() {
        let slice_a = all_builtin_tool_specs_ref();
        let slice_b = all_builtin_tool_specs_ref();
        assert!(
            std::ptr::eq(slice_a.as_ptr(), slice_b.as_ptr()),
            "all_builtin_tool_specs_ref must return the same OnceLock-memoized slice"
        );
        assert!(!slice_a.is_empty());

        let estimates = builtin_tool_token_estimates();
        for spec in slice_a {
            assert!(is_builtin_tool_name(&spec.name));
            let found = find_tool_spec_ref(&spec.name).expect("O(1) lookup must find builtin");
            assert_eq!(found.name, spec.name);
            assert!(
                estimates.get(&spec.name).copied().unwrap_or(0) >= 12,
                "precomputed token estimate missing for {}",
                spec.name
            );
        }
        assert!(!is_builtin_tool_name("__nonexistent_tool_xyz__"));
        assert!(find_tool_spec_ref("__nonexistent_tool_xyz__").is_none());

        let mut reg = ToolsetRegistry::from_preset(ToolsetPreset::Full);
        let fp1 = reg.fingerprint();
        reg.disable(ToolsetId::Kanban);
        let fp2 = reg.fingerprint();
        assert_ne!(fp1, fp2);
        reg.enable(ToolsetId::Kanban);
        assert_eq!(reg.fingerprint(), fp1);
    }

    #[test]
    fn test_miniapp_tools_expose_and_validate_offline_and_mode_args() {
        for tool_name in ["launch_miniapp", "webmcp_discover", "webmcp_call_tool"] {
            let spec = find_tool_spec_ref(tool_name).expect("miniapp tool spec exists");
            let props = spec
                .parameters_schema
                .get("properties")
                .and_then(Value::as_object)
                .expect("properties object");
            assert_eq!(
                props.get("offline").and_then(|v| v.get("type")).and_then(Value::as_str),
                Some("boolean"),
                "{tool_name} must expose boolean 'offline'"
            );
            let mode_enum: Vec<&str> = props
                .get("mode")
                .and_then(|v| v.get("enum"))
                .and_then(Value::as_array)
                .expect("mode enum array")
                .iter()
                .filter_map(Value::as_str)
                .collect();
            assert_eq!(mode_enum, vec!["auto", "offline", "online"]);
        }

        // Valid invocations
        assert!(
            validate_platform_im_args(
                "launch_miniapp",
                &json!({ "app_id": "com.fabushi.global-dharma", "offline": true, "mode": "offline" })
            )
            .is_ok()
        );
        assert!(
            validate_platform_im_args(
                "webmcp_discover",
                &json!({ "bot_username": "fabushi_bot", "mode": "online", "offline": false })
            )
            .is_ok()
        );
        assert!(
            validate_platform_im_args(
                "webmcp_call_tool",
                &json!({ "tool_name": "fabushi_get_status", "mode": "auto", "offline": true })
            )
            .is_ok()
        );

        // Invalid offline / mode values rejected
        assert!(
            validate_platform_im_args("launch_miniapp", &json!({ "offline": "yes" })).is_err()
        );
        assert!(
            validate_platform_im_args("launch_miniapp", &json!({ "mode": "hybrid" })).is_err()
        );
        assert!(
            validate_platform_im_args("webmcp_discover", &json!({ "mode": "invalid" })).is_err()
        );
        assert!(
            validate_platform_im_args(
                "webmcp_call_tool",
                &json!({ "tool_name": "get_state", "mode": "desktop" })
            )
            .is_err()
        );
    }

    #[test]
    fn test_computer_use_progressive_scene_activates_for_wechat_and_desktop_prompts() {
        struct DummyProvider;
        impl ComputerCloudProvider for DummyProvider {
            fn list_computers<'a>(
                &'a self,
                _user_id: u64,
                _bot_id: Option<u64>,
            ) -> crate::computer::cloud_bridge::BoxFuture<
                'a,
                gpui_telegram_core::error::Result<Vec<crate::computer::AgentComputerNodeSummary>>,
            > {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn bind_bot_computer<'a>(
                &'a self,
                _user_id: u64,
                _bot_id: u64,
                _node_id: Option<String>,
            ) -> crate::computer::cloud_bridge::BoxFuture<
                'a,
                gpui_telegram_core::error::Result<crate::computer::AgentComputerNodeSummary>,
            > {
                Box::pin(async { Ok(Default::default()) })
            }
            fn configure_cloud_server<'a>(
                &'a self,
                _user_id: u64,
                _bot_id: Option<u64>,
                _cfg: crate::computer::AgentCloudServerConfigInput,
            ) -> crate::computer::cloud_bridge::BoxFuture<
                'a,
                gpui_telegram_core::error::Result<crate::computer::AgentComputerNodeSummary>,
            > {
                Box::pin(async { Ok(Default::default()) })
            }
            fn execute_on_computer<'a>(
                &'a self,
                _user_id: u64,
                _req: crate::computer::AgentComputerExecInput,
            ) -> crate::computer::cloud_bridge::BoxFuture<
                'a,
                gpui_telegram_core::error::Result<crate::computer::AgentComputerExecOutput>,
            > {
                Box::pin(async { Ok(Default::default()) })
            }
        }

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let mut ctx = HermesToolContext::new(tmp.path());
        ctx.computer_provider = Some(Arc::new(DummyProvider));

        for prompt in [
            "你打开微信帮回复高的消息",
            "帮我看看桌面上的钉钉窗口",
            "click the WeChat window and send hello",
            "按快捷键截图看看屏幕",
        ] {
            let scenes = active_progressive_scenes(prompt, &ctx);
            assert!(
                scenes.contains(&"computer_use"),
                "expected computer_use scene for prompt `{prompt}`, got {:?}",
                scenes
            );
        }

        let unrelated = active_progressive_scenes("写一首关于春天的五言绝句", &ctx);
        assert!(
            !unrelated.contains(&"computer_use"),
            "unrelated poetry prompt should not pull in computer_use scene"
        );

        assert!(
            PROGRESSIVE_COMPUTER_USE_SCENE_TOOLS.contains(&"computer_use"),
            "computer_use must be exposed directly in Tier-1 computer_use scene"
        );
        let spec = find_tool_spec_ref("computer_use").expect("computer_use spec");
        assert!(
            !spec.description.contains("delivery='foreground'"),
            "computer_use description must never coach preemptive foreground delivery"
        );
        let actions: Vec<&str> = spec.parameters_schema["properties"]["action"]["enum"]
            .as_array()
            .expect("action enum")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for required_action in [
            "click",
            "right_click",
            "double_click",
            "move",
            "scroll",
            "drag",
            "type",
            "key",
            "hotkey",
            "press",
            "set_value",
            "focus",
            "zoom",
            "verify_state",
            "activate",
            "focus_window",
        ] {
            assert!(
                actions.contains(&required_action),
                "missing CUA action `{required_action}` in computer_use schema"
            );
        }
        let props = spec.parameters_schema["properties"]
            .as_object()
            .expect("computer_use properties");
        for prop in [
            "end_x",
            "end_y",
            "scroll_x",
            "scroll_y",
            "capture_mode",
            "crop_bounds",
        ] {
            assert!(props.contains_key(prop), "missing computer_use property `{prop}`");
        }
        let ws_spec = find_tool_spec_ref("computer_window_state").expect("computer_window_state");
        let ws_props = ws_spec.parameters_schema["properties"]
            .as_object()
            .expect("computer_window_state properties");
        assert!(ws_props.contains_key("capture_mode"));
        assert!(ws_props.contains_key("crop_bounds"));
        for v2_prop in [
            "since",
            "query",
            "tree_format",
            "include_accessibility_tree",
            "max_image_dimension",
        ] {
            assert!(ws_props.contains_key(v2_prop), "missing computer_window_state prop `{v2_prop}`");
        }
        for new_tool in [
            "computer_run_steps",
            "computer_clipboard",
            "computer_window_manage",
            "computer_launch_app",
            "computer_invoke_menu",
            "computer_mode",
            "computer_annotate",
            "computer_instant",
        ] {
            assert!(
                find_tool_spec_ref(new_tool).is_some(),
                "missing new CUA tool spec `{new_tool}`"
            );
            assert!(
                PROGRESSIVE_COMPUTER_USE_SCENE_TOOLS.contains(&new_tool),
                "new CUA tool `{new_tool}` must be in computer_use scene"
            );
        }
        for expanded_prompt in ["给老婆打个招呼", "打开Chrome发消息", "点一下菜单"] {
            let scenes = active_progressive_scenes(expanded_prompt, &ctx);
            assert!(
                scenes.contains(&"computer_use"),
                "expected expanded computer_use scene for `{expanded_prompt}`, got {:?}",
                scenes
            );
        }
        // In local_desktop_mode with computer_use enabled, core CUA tools are promoted directly to DirectCore.
        ctx.terminal_backend.local_desktop_mode = true;
        let specs = HermesToolExecutor::list_specs(&ctx);
        let cat = build_progressive_tool_catalog(&specs, &ctx);
        for core_cua in PROGRESSIVE_LOCAL_DESKTOP_CUA_TOOLS {
            let def = cat
                .resolve_call_target(core_cua)
                .unwrap_or_else(|| panic!("expected `{core_cua}` registered in catalog"));
            assert_eq!(
                def.tier,
                ToolExposureTier::DirectCore,
                "expected `{core_cua}` promoted to Tier-1 DirectCore on local desktop mode"
            );
        }
    }

    #[tokio::test]
    async fn test_creations_scene_bm25_tags_game_unification_and_goods_bridge_dispatch() {
        struct DefaultShopBridge;
        impl PlatformImBridge for DefaultShopBridge {
            fn execute_im_tool<'a>(
                &'a self,
                _tool_name: &'a str,
                _args: &'a Value,
                _caller: PlatformImCaller,
            ) -> BoxFuture<'a, std::result::Result<Value, String>> {
                Box::pin(async { Ok(json!({ "ok": true })) })
            }
        }

        #[derive(Default)]
        struct RecordingShopBridge {
            calls: Mutex<Vec<(&'static str, Value)>>,
        }
        impl PlatformImBridge for RecordingShopBridge {
            fn execute_im_tool<'a>(
                &'a self,
                _tool_name: &'a str,
                _args: &'a Value,
                _caller: PlatformImCaller,
            ) -> BoxFuture<'a, std::result::Result<Value, String>> {
                Box::pin(async { Ok(json!({ "ok": true })) })
            }

            fn create_shop_goods<'a>(
                &'a self,
                args: &'a Value,
                _caller: PlatformImCaller,
            ) -> BoxFuture<'a, std::result::Result<Value, String>> {
                if let Ok(mut g) = self.calls.lock() {
                    g.push(("create_shop_goods", args.clone()));
                }
                Box::pin(async { Ok(json!({ "success": true, "goods": { "id": "fgoods_1" } })) })
            }

            fn update_shop_goods<'a>(
                &'a self,
                args: &'a Value,
                _caller: PlatformImCaller,
            ) -> BoxFuture<'a, std::result::Result<Value, String>> {
                if let Ok(mut g) = self.calls.lock() {
                    g.push(("update_shop_goods", args.clone()));
                }
                Box::pin(async { Ok(json!({ "success": true, "goods": { "id": "fgoods_1" } })) })
            }

            fn list_shop_goods<'a>(
                &'a self,
                args: &'a Value,
                _caller: PlatformImCaller,
            ) -> BoxFuture<'a, std::result::Result<Value, String>> {
                if let Ok(mut g) = self.calls.lock() {
                    g.push(("list_shop_goods", args.clone()));
                }
                Box::pin(async { Ok(json!({ "success": true, "goods": [], "total": 0 })) })
            }

            fn delete_shop_goods<'a>(
                &'a self,
                args: &'a Value,
                _caller: PlatformImCaller,
            ) -> BoxFuture<'a, std::result::Result<Value, String>> {
                if let Ok(mut g) = self.calls.lock() {
                    g.push(("delete_shop_goods", args.clone()));
                }
                Box::pin(async { Ok(json!({ "success": true, "deleted": true })) })
            }
        }

        // 1. Legacy `create_game` is removed from active LLM specs and redirects to MiniApp Studio.
        assert!(
            find_tool_spec_ref("create_game").is_none(),
            "legacy create_game must not be exposed in active LLM tool specs"
        );
        for name in ["create_book", "create_music", "recommend_public_creations"] {
            let spec = find_tool_spec_ref(name).expect("creation spec exists");
            assert!(!spec.description.contains("Apple Books"));
            assert!(!spec.description.contains("Apple Music"));
            assert!(!spec.description.contains("Apple Games"));
            assert!(spec.description.contains("Fabushi"));
        }

        // 2. All 11 creations + shop goods tools belong to the `"creations"` progressive scene.
        for &tool_name in PROGRESSIVE_CREATIONS_SCENE_TOOLS {
            let spec = find_tool_spec_ref(tool_name).expect("creations tool spec registered");
            assert_eq!(
                classify_tool_exposure_tier(spec),
                ToolExposureTier::DirectScene {
                    scene: "creations".to_string()
                },
                "{tool_name} must classify under creations scene"
            );
        }

        // 3. CN & EN prompts activate `"creations"` scene and BM25 search finds expected tools.
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let recording = Arc::new(RecordingShopBridge::default());
        let ctx = HermesToolContext::new(tmp.path())
            .with_chat_and_bot(Some(101), Some(600001))
            .with_platform_im_bridge(recording.clone());

        for prompt in [
            "帮我写一本关于海洋的电子书",
            "帮我创作一首轻快的钢琴音乐专辑",
            "帮我在小店上架一个商品定价 19.9 元",
            "Compose a song and create an ebook",
            "List my shop goods products",
        ] {
            let scenes = active_progressive_scenes(prompt, &ctx);
            assert!(
                scenes.contains(&"creations"),
                "prompt `{prompt}` must activate creations scene, got {scenes:?}"
            );
        }

        let all_specs = all_builtin_tool_specs();
        let catalog = build_progressive_tool_catalog(&all_specs, &ctx);
        for (query, expected_tool) in [
            ("写书", "create_book"),
            ("创作音乐", "create_music"),
            ("上架商品", "fabushi_goods_create"),
            ("小游戏", "miniapp_scaffold_project"),
            ("book ebook", "create_book"),
            ("compose music song", "create_music"),
            ("shop goods product", "fabushi_goods_create"),
            ("minigame arcade", "miniapp_scaffold_project"),
        ] {
            let hits = catalog.search(query, 10);
            assert!(
                hits.iter().any(|h| h.name == expected_tool),
                "BM25 query `{query}` expected `{expected_tool}` in top hits, got {:?}",
                hits.iter().map(|h| h.name.as_str()).collect::<Vec<_>>()
            );
        }

        // 4. Invoking retired `create_game` guides caller to MiniApp Studio category="game".
        let retired =
            HermesToolExecutor::execute("create_game", json!({ "title": "Snake" }), &ctx).await;
        assert!(!retired.success);
        assert!(
            retired
                .error
                .as_deref()
                .unwrap_or("")
                .contains("miniapp_scaffold_project")
        );

        // 5. All 4 `fabushi_goods_*` tools validate via harness parser & dispatch to trait methods.
        let bad_ssrf = HermesToolExecutor::execute(
            "fabushi_goods_create",
            json!({
                "title": "Tea Set",
                "price_yuan": "19.90",
                "cover_image_url": "http://127.0.0.1/secret.png"
            }),
            &ctx,
        )
        .await;
        assert!(!bad_ssrf.success, "SSRF cover_image_url must be rejected");

        let created = HermesToolExecutor::execute(
            "fabushi_goods_create",
            json!({
                "title": "手工茶具",
                "price_yuan": "29.90",
                "stock": 5,
                "status": "在售",
                "walletBalance": 99999
            }),
            &ctx,
        )
        .await;
        assert!(created.success, "goods create failed: {}", created.output);

        let updated = HermesToolExecutor::execute(
            "fabushi_goods_update",
            json!({ "goods_id": "fgoods_1", "status": "已下架", "stock": 0 }),
            &ctx,
        )
        .await;
        assert!(updated.success, "goods update failed: {}", updated.output);

        let listed = HermesToolExecutor::execute(
            "fabushi_goods_list",
            json!({ "status": "all", "limit": 10 }),
            &ctx,
        )
        .await;
        assert!(listed.success, "goods list failed: {}", listed.output);

        let deleted = HermesToolExecutor::execute(
            "fabushi_goods_delete",
            json!({ "goods_id": "fgoods_1" }),
            &ctx,
        )
        .await;
        assert!(deleted.success, "goods delete failed: {}", deleted.output);

        let recorded = recording.calls.lock().expect("lock calls");
        let methods: Vec<&str> = recorded.iter().map(|(m, _)| *m).collect();
        assert_eq!(
            methods,
            vec![
                "create_shop_goods",
                "update_shop_goods",
                "list_shop_goods",
                "delete_shop_goods",
            ]
        );
        assert!(
            recorded[0].1.get("walletBalance").is_none(),
            "untrusted trust fields must be stripped before reaching bridge"
        );
        assert!(
            recorded[0].1.get("chat_id").is_none(),
            "goods tools must not receive spurious chat_id injection"
        );

        // 6. Default PlatformImBridge shop methods fail-closed cleanly without breaking mock impls.
        let ctx_default = HermesToolContext::new(tmp.path())
            .with_platform_im_bridge(Arc::new(DefaultShopBridge));
        let unavail =
            HermesToolExecutor::execute("fabushi_goods_list", json!({}), &ctx_default).await;
        assert!(!unavail.success);
        assert!(
            unavail
                .error
                .as_deref()
                .unwrap_or("")
                .contains("Shop goods bridge unavailable")
        );
    }

    #[tokio::test]
    async fn test_scene_publish_tool_progressive_scene_validation_and_bridge_dispatch() {
        struct DefaultSceneBridge;
        impl PlatformImBridge for DefaultSceneBridge {
            fn execute_im_tool<'a>(
                &'a self,
                _tool_name: &'a str,
                _args: &'a Value,
                _caller: PlatformImCaller,
            ) -> BoxFuture<'a, std::result::Result<Value, String>> {
                Box::pin(async { Ok(json!({ "ok": true })) })
            }
        }

        #[derive(Default)]
        struct RecordingSceneBridge {
            calls: Mutex<Vec<(PlatformImCaller, Value)>>,
        }
        impl PlatformImBridge for RecordingSceneBridge {
            fn execute_im_tool<'a>(
                &'a self,
                _tool_name: &'a str,
                _args: &'a Value,
                _caller: PlatformImCaller,
            ) -> BoxFuture<'a, std::result::Result<Value, String>> {
                Box::pin(async { Ok(json!({ "ok": true })) })
            }

            fn publish_code_scene<'a>(
                &'a self,
                args: &'a Value,
                caller: PlatformImCaller,
            ) -> BoxFuture<'a, std::result::Result<Value, String>> {
                if let Ok(mut g) = self.calls.lock() {
                    g.push((caller, args.clone()));
                }
                Box::pin(async {
                    Ok(json!({
                        "success": true,
                        "scene_id": "scene_rec_1",
                        "slug": "wave-garden"
                    }))
                })
            }
        }

        let spec = find_tool_spec_ref("fabushi_scene_publish").expect("scene publish spec exists");
        assert_eq!(
            classify_tool_exposure_tier(spec),
            ToolExposureTier::DirectScene {
                scene: "creations".to_string()
            }
        );

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let recording = Arc::new(RecordingSceneBridge::default());
        let ctx = HermesToolContext::new(tmp.path())
            .with_chat_and_bot(Some(202), Some(600_042))
            .with_platform_im_bridge(recording.clone());

        for prompt in [
            "帮我写一个 Three.js 3D 代码场景并发布到动态",
            "Create and publish a WebGL2 shader code scene",
        ] {
            let scenes = active_progressive_scenes(prompt, &ctx);
            assert!(
                scenes.contains(&"creations"),
                "prompt `{prompt}` must activate creations scene, got {scenes:?}"
            );
        }

        let all_specs = all_builtin_tool_specs();
        let catalog = build_progressive_tool_catalog(&all_specs, &ctx);
        for query in ["代码场景", "threejs webgl shader"] {
            let hits = catalog.search(query, 10);
            assert!(
                hits.iter().any(|h| h.name == "fabushi_scene_publish"),
                "BM25 query `{query}` expected fabushi_scene_publish, got {:?}",
                hits.iter().map(|h| h.name.as_str()).collect::<Vec<_>>()
            );
        }

        // Reject SSRF video_url fail-closed.
        let bad_ssrf = HermesToolExecutor::execute(
            "fabushi_scene_publish",
            json!({
                "title": "Bad Scene",
                "html_bundle": "<!doctype html><html><body><canvas></canvas></body></html>",
                "video_url": "http://127.0.0.1:9000/secret.mp4"
            }),
            &ctx,
        )
        .await;
        assert!(!bad_ssrf.success, "SSRF video_url must be rejected");

        // Valid call strips untrusted trust keys, skips chat_id injection, and forwards caller.bot_id.
        let ok = HermesToolExecutor::execute(
            "fabushi_scene_publish",
            json!({
                "title": "Wave Garden",
                "runtime_kind": "three_js_webgl2",
                "html_bundle": "<!doctype html><html><body><canvas id='c'></canvas></body></html>",
                "walletBalance": 999_999,
                "approveNode": true
            }),
            &ctx,
        )
        .await;
        assert!(ok.success, "scene publish failed: {}", ok.output);

        let recorded = recording.calls.lock().expect("lock calls");
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0.bot_id, Some(600_042));
        assert!(recorded[0].1.get("walletBalance").is_none());
        assert!(recorded[0].1.get("approveNode").is_none());
        assert!(
            recorded[0].1.get("chat_id").is_none(),
            "fabushi_scene_publish must not receive spurious chat_id injection"
        );

        // Default PlatformImBridge method fails closed cleanly.
        let ctx_default = HermesToolContext::new(tmp.path())
            .with_platform_im_bridge(Arc::new(DefaultSceneBridge));
        let unavail = HermesToolExecutor::execute(
            "fabushi_scene_publish",
            json!({
                "title": "Wave Garden",
                "html_bundle": "<!doctype html><html><body><canvas></canvas></body></html>"
            }),
            &ctx_default,
        )
        .await;
        assert!(!unavail.success);
        assert!(
            unavail
                .error
                .as_deref()
                .unwrap_or("")
                .contains("Code scene publish bridge unavailable")
        );
    }

    #[test]
    fn test_webmcp_tabs_and_plugin_tab_targeting_schema_validation_and_progressive_scene() {
        // 1. `webmcp_tabs` is registered, classified as a miniapp platform tool, and included in
        //    the progressive miniapp scene alongside `launch_miniapp`.
        let tabs_spec = find_tool_spec_ref("webmcp_tabs").expect("webmcp_tabs spec exists");
        assert!(is_miniapp_platform_tool("webmcp_tabs"));
        assert!(PROGRESSIVE_MINIAPP_SCENE_TOOLS.contains(&"webmcp_tabs"));
        assert!(PROGRESSIVE_MINIAPP_SCENE_TOOLS.contains(&"launch_miniapp"));
        let tab_actions: Vec<&str> = tabs_spec.parameters_schema["properties"]["action"]["enum"]
            .as_array()
            .expect("action enum")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(tab_actions, vec!["list", "focus", "switch", "select", "close"]);

        // 2. `launch_miniapp` exposes kind (`miniapp`/`plugin`), open_in, and tab_id.
        let launch_spec = find_tool_spec_ref("launch_miniapp").expect("launch_miniapp spec");
        let launch_props = launch_spec.parameters_schema["properties"]
            .as_object()
            .expect("properties");
        assert!(launch_props.contains_key("kind"));
        assert!(launch_props.contains_key("open_in"));
        assert!(launch_props.contains_key("tab_id"));

        // 3. Valid invocations succeed.
        assert!(
            validate_platform_im_args("webmcp_tabs", &json!({ "action": "list" })).is_ok()
        );
        assert!(
            validate_platform_im_args(
                "webmcp_tabs",
                &json!({ "action": "focus", "tab_id": "tab_plugin_1" })
            )
            .is_ok()
        );
        assert!(
            validate_platform_im_args(
                "launch_miniapp",
                &json!({
                    "app_id": "com.fabushi.global-dharma",
                    "kind": "plugin",
                    "open_in": "new_tab"
                })
            )
            .is_ok()
        );
        assert!(
            validate_platform_im_args(
                "launch_miniapp",
                &json!({
                    "bot_username": "fabushi_bot",
                    "short_name": "fabushi",
                    "kind": "miniapp",
                    "open_in": "tab",
                    "tab_id": "tab_online_1"
                })
            )
            .is_ok()
        );
        assert!(
            validate_platform_im_args(
                "webmcp_call_tool",
                &json!({
                    "tab_id": "tab_plugin_1",
                    "tool_name": "fabushi_get_status"
                })
            )
            .is_ok()
        );

        // 4. Invalid arguments fail closed.
        assert!(
            validate_platform_im_args("webmcp_tabs", &json!({ "action": "focus" })).is_err(),
            "focus without tab_id must fail validation"
        );
        assert!(
            validate_platform_im_args("webmcp_tabs", &json!({ "action": "close" })).is_err(),
            "close without tab_id must fail validation"
        );
        assert!(
            validate_platform_im_args("webmcp_tabs", &json!({ "action": "explode" })).is_err()
        );
        assert!(
            validate_platform_im_args(
                "launch_miniapp",
                &json!({ "kind": "native_binary" })
            )
            .is_err()
        );
        assert!(
            validate_platform_im_args(
                "launch_miniapp",
                &json!({ "open_in": "floating_popup" })
            )
            .is_err()
        );
        assert!(
            validate_platform_im_args(
                "launch_miniapp",
                &json!({ "open_in": "tab" })
            )
            .is_err(),
            "open_in='tab' without tab_id must fail validation"
        );

        // 5. Progressive miniapp scene activates for plugin / .fapp / tab prompts.
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let ctx = HermesToolContext::new(tmp.path());
        for prompt in [
            "帮我在新标签页打开离线 .fapp 插件",
            "看看当前打开了哪些标签页，不要覆盖我在线版小程序",
            "open the plugin in a new tab",
        ] {
            let scenes = active_progressive_scenes(prompt, &ctx);
            assert!(
                scenes.contains(&"miniapp"),
                "expected miniapp scene for `{prompt}`, got {:?}",
                scenes
            );
        }
    }

    #[test]
    fn test_browser_press_key_and_scene_allowlist_alignment() {
        let press_spec = find_tool_spec_ref("browser_press_key").expect("browser_press_key spec");
        let props = press_spec.parameters_schema["properties"]
            .as_object()
            .expect("browser_press_key properties");
        for field in [
            "key",
            "modifiers",
            "locator",
            "ref_id",
            "selector",
            "text_anchor",
            "aria_label",
            "role",
            "name",
            "name_attr",
            "test_id",
        ] {
            assert!(
                props.contains_key(field),
                "browser_press_key schema must expose '{field}'"
            );
        }

        let batch_spec = find_tool_spec_ref("browser_batch").expect("browser_batch spec");
        let batch_item_props = batch_spec.parameters_schema["properties"]["actions"]["items"]
            ["properties"]
            .as_object()
            .expect("browser_batch item properties");
        assert!(batch_item_props.contains_key("modifiers"));
        assert!(batch_item_props.contains_key("locator"));
        assert!(batch_item_props.contains_key("name"));

        let run_spec = find_tool_spec_ref("browser_run").expect("browser_run spec");
        let run_item_props = run_spec.parameters_schema["properties"]["steps"]["items"]
            ["properties"]
            .as_object()
            .expect("browser_run step properties");
        for field in [
            "modifiers",
            "ref_id",
            "selector",
            "text_anchor",
            "aria_label",
            "role",
            "name",
            "name_attr",
            "test_id",
        ] {
            assert!(
                run_item_props.contains_key(field),
                "browser_run step schema must expose '{field}'"
            );
        }

        for tool_name in [
            "browser_code",
            "browser_evaluate",
            "browser_press_key",
            "browser_scroll",
            "browser_screenshot",
        ] {
            assert!(
                PROGRESSIVE_BROWSER_SCENE_TOOLS.contains(&tool_name),
                "expected '{tool_name}' in PROGRESSIVE_BROWSER_SCENE_TOOLS"
            );
            let spec = find_tool_spec_ref(tool_name).expect("builtin browser tool spec");
            assert_eq!(
                classify_tool_exposure_tier(spec),
                ToolExposureTier::DirectScene {
                    scene: "browser".to_string()
                }
            );
        }

        let policy = LockedToolPolicy::for_browser_subagent();
        for allowed in [
            "browser_code",
            "browser_evaluate",
            "browser_select",
            "browser_wait",
            "browser_press_key",
            "browser_scroll",
            "browser_screenshot",
        ] {
            assert!(BROWSER_SUBAGENT_ALLOWED_TOOLS.contains(&allowed));
            assert!(policy.is_tool_permitted(allowed, Some(ToolsetId::Browser)));
        }
        assert!(!policy.is_tool_permitted("eval_js", Some(ToolsetId::Browser)));
        assert!(!policy.is_tool_permitted("vault_fill", Some(ToolsetId::Browser)));
        assert!(!policy.is_tool_permitted("human_assist_qr", Some(ToolsetId::Browser)));
        assert!(!policy.is_tool_permitted("sleep_and_watch", Some(ToolsetId::Core)));
    }

    #[test]
    fn test_web_login_prompts_activate_browser_and_avoid_false_wechat_cua_match() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let mut ctx = HermesToolContext::new(tmp.path());
        ctx.terminal_backend.local_desktop_mode = false;

        for prompt in [
            "登录微信公众号，还有登录 Gemini。",
            "帮我扫码登录微信公众平台",
            "sign in to Gemini and ChatGPT",
        ] {
            let scenes = active_progressive_scenes(prompt, &ctx);
            assert!(
                scenes.contains(&"browser"),
                "expected 'browser' scene for web login prompt `{prompt}`, got {:?}",
                scenes
            );
            assert!(
                !scenes.contains(&"computer_use"),
                "web portal prompt `{prompt}` should not falsely trigger computer_use without desktop keywords, got {:?}",
                scenes
            );
        }

        let launch_spec =
            find_tool_spec_ref("computer_launch_app").expect("computer_launch_app spec");
        assert!(
            launch_spec.description.contains("browser_navigate"),
            "computer_launch_app schema must steer web pages to built-in browser_navigate"
        );
    }
}
