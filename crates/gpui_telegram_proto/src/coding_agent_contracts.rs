//! Local Coding Agent Bot & Host ACP/CLI execution contracts.
//!
//! Defines provider kinds, permission modes, approval decisions, bot configuration,
//! host commands (`UpdateEvent::CodingHostCommand`), and host events
//! (`WsClientFrame::CodingHostEvent`) shared across proto, coding runtime, server,
//! client, and desktop crates.

use serde::{Deserialize, Serialize};

/// Supported local coding CLI / ACP provider backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CodingProviderKind {
    #[default]
    #[serde(alias = "claude", alias = "claudecode")]
    ClaudeCode,
    Codex,
    #[serde(alias = "opencode")]
    OpenCode,
    #[serde(alias = "cursor", alias = "cursor-agent", alias = "cursor_agent")]
    CursorCli,
    #[serde(alias = "agy")]
    Antigravity,
    #[serde(alias = "acp", alias = "custom_acp")]
    AcpCustom,
}

impl CodingProviderKind {
    /// Returns all supported provider kinds in canonical display order.
    pub const ALL: [Self; 6] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::OpenCode,
        Self::CursorCli,
        Self::Antigravity,
        Self::AcpCustom,
    ];

    /// Canonical snake_case identifier matching serde serialization.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude_code",
            Self::Codex => "codex",
            Self::OpenCode => "open_code",
            Self::CursorCli => "cursor_cli",
            Self::Antigravity => "antigravity",
            Self::AcpCustom => "acp_custom",
        }
    }

    /// Human-readable display name for UI pickers and status messages.
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
            Self::CursorCli => "Cursor CLI",
            Self::Antigravity => "Antigravity",
            Self::AcpCustom => "Custom ACP",
        }
    }

    /// Recommended default Telegram bot username for this provider.
    pub fn recommended_username(&self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude_code_bot",
            Self::Codex => "codex_bot",
            Self::OpenCode => "opencode_bot",
            Self::CursorCli => "cursor_cli_bot",
            Self::Antigravity => "antigravity_bot",
            Self::AcpCustom => "acp_coding_bot",
        }
    }

    /// Default executable name searched on `PATH` when no override is configured.
    pub fn default_binary(&self) -> Option<&'static str> {
        match self {
            Self::ClaudeCode => Some("claude"),
            Self::Codex => Some("codex"),
            Self::OpenCode => Some("opencode"),
            Self::CursorCli => Some("cursor-agent"),
            Self::Antigravity => Some("agy"),
            Self::AcpCustom => None,
        }
    }

    /// Whether the provider speaks Agent Client Protocol (ACP) directly.
    pub fn supports_acp(&self) -> bool {
        matches!(self, Self::OpenCode | Self::CursorCli | Self::AcpCustom)
    }

    /// Parses a provider kind from canonical names or common CLI aliases.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude_code" | "claudecode" | "claude-code" | "claude" => Some(Self::ClaudeCode),
            "codex" | "openai_codex" | "openai-codex" => Some(Self::Codex),
            "open_code" | "opencode" | "open-code" => Some(Self::OpenCode),
            "cursor_cli" | "cursorcli" | "cursor-cli" | "cursor" | "cursor-agent"
            | "cursor_agent" => Some(Self::CursorCli),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "acp_custom" | "acpcustom" | "acp-custom" | "acp" | "custom_acp" => {
                Some(Self::AcpCustom)
            }
            _ => None,
        }
    }
}

/// Execution approval policy for local coding agent file edits and tool commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CodingPermissionMode {
    #[default]
    Ask,
    AutoEdit,
    FullAccess,
}

impl CodingPermissionMode {
    /// Canonical snake_case identifier matching serde serialization.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::AutoEdit => "auto_edit",
            Self::FullAccess => "full_access",
        }
    }

    /// Localized Chinese label for desktop/miniapp UI.
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Ask => "每次询问",
            Self::AutoEdit => "自动编辑",
            Self::FullAccess => "完全访问",
        }
    }

    /// Localized English label for desktop/miniapp UI.
    pub fn label_en(&self) -> &'static str {
        match self {
            Self::Ask => "Ask",
            Self::AutoEdit => "Auto Edit",
            Self::FullAccess => "Full Access",
        }
    }

    /// Parses a permission mode from canonical strings or aliases.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ask" | "prompt" => Some(Self::Ask),
            "auto_edit" | "autoedit" | "auto-edit" => Some(Self::AutoEdit),
            "full_access" | "fullaccess" | "full-access" | "full" | "autonomous" => {
                Some(Self::FullAccess)
            }
            _ => None,
        }
    }
}

/// User decision in response to an interactive coding tool/command approval prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodingApprovalDecision {
    AllowOnce,
    AllowSession,
    Deny,
}

/// Per-bot local coding agent configuration stored on Fabushi/Bot Registry entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CodingAgentBotConfig {
    pub provider_kind: CodingProviderKind,
    pub workspace_path: String,
    pub use_worktree: bool,
    pub permission_mode: CodingPermissionMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable_override: Option<String>,
    #[serde(default)]
    pub extra_args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_node_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    #[serde(default)]
    pub allow_group_members: bool,
}

/// Discovery record for a coding provider CLI probed on a local host device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DetectedCodingProvider {
    pub kind: CodingProviderKind,
    pub display_name: String,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub installed: bool,
    pub recommended_username: String,
    pub supports_acp: bool,
    pub login_hint: String,
}

/// Summary of workspace git diff changes produced by a coding turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CodingDiffStat {
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub changed_files: Vec<String>,
}

/// Token and cost telemetry reported for a completed coding turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CodingTokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cost_usd: Option<f64>,
}

/// Slash-command / inspector control actions dispatched to a local coding host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum CodingControlAction {
    SetWorkspace {
        path: String,
    },
    WorktreeOp {
        op: String,
        #[serde(default)]
        branch: Option<String>,
    },
    GetDiff {
        #[serde(default)]
        turn_idx: Option<u64>,
    },
    RollbackCheckpoint {
        #[serde(default)]
        turn_idx: Option<u64>,
    },
    ListModels,
    SetModel {
        model: String,
    },
    SetPermissionMode {
        mode: CodingPermissionMode,
    },
    CommitAndPr {
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        title: Option<String>,
    },
    GetStatus,
    CheckLogin,
    ResetSession,
    BuildHandoffSummary {
        target_bot_username: String,
    },
}

/// Commands pushed from server to desktop/host runtime (`UpdateEvent::CodingHostCommand`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum CodingHostCommand {
    ProbeProviders {
        req_id: String,
        owner_user_id: u64,
        #[serde(default)]
        target_device_id: Option<String>,
    },
    StartTurn {
        turn_id: String,
        owner_user_id: u64,
        #[serde(default)]
        target_device_id: Option<String>,
        bot_user_id: i64,
        chat_id: i64,
        #[serde(default)]
        topic_id: Option<i64>,
        #[serde(default)]
        is_forum_topic: bool,
        prompt: String,
        config: CodingAgentBotConfig,
    },
    CancelTurn {
        turn_id: String,
        owner_user_id: u64,
        #[serde(default)]
        target_device_id: Option<String>,
    },
    ResolveApproval {
        turn_id: String,
        request_id: String,
        owner_user_id: u64,
        #[serde(default)]
        target_device_id: Option<String>,
        decision: CodingApprovalDecision,
    },
    Control {
        req_id: String,
        owner_user_id: u64,
        #[serde(default)]
        target_device_id: Option<String>,
        bot_user_id: i64,
        chat_id: i64,
        #[serde(default)]
        topic_id: Option<i64>,
        #[serde(default)]
        is_forum_topic: bool,
        config: CodingAgentBotConfig,
        action: CodingControlAction,
    },
}

/// Events emitted from desktop/host runtime back to server (`WsClientFrame::CodingHostEvent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum CodingHostEvent {
    HostRegister {
        device_id: String,
        display_name: String,
        os_name: String,
        providers: Vec<DetectedCodingProvider>,
    },
    ProbeResult {
        req_id: String,
        device_id: String,
        providers: Vec<DetectedCodingProvider>,
    },
    TurnStarted {
        turn_id: String,
        #[serde(default)]
        provider_session_id: Option<String>,
        workspace_path: String,
        #[serde(default)]
        worktree_path: Option<String>,
        #[serde(default)]
        git_branch: Option<String>,
        turn_idx: u64,
    },
    TurnActivity {
        turn_id: String,
        state: String,
        #[serde(default)]
        detail: Option<String>,
    },
    TurnThinkingDelta {
        turn_id: String,
        delta: String,
    },
    TurnTextDelta {
        turn_id: String,
        delta: String,
    },
    TurnToolStep {
        turn_id: String,
        call_id: String,
        tool_name: String,
        title: String,
        status: String,
        #[serde(default)]
        output_preview: Option<String>,
    },
    TurnApprovalRequested {
        turn_id: String,
        request_id: String,
        kind: String,
        title: String,
        detail: String,
        rule_key: String,
    },
    TurnCompleted {
        turn_id: String,
        ok: bool,
        final_text: String,
        #[serde(default)]
        error: Option<String>,
        turn_idx: u64,
        #[serde(default)]
        checkpoint_ref: Option<String>,
        #[serde(default)]
        diff_stat: Option<CodingDiffStat>,
        #[serde(default)]
        token_usage: Option<CodingTokenUsage>,
    },
    ControlResult {
        req_id: String,
        ok: bool,
        markdown_reply: String,
        #[serde(default)]
        updated_workspace: Option<String>,
        #[serde(default)]
        updated_use_worktree: Option<bool>,
        #[serde(default)]
        updated_model: Option<String>,
        #[serde(default)]
        updated_permission_mode: Option<CodingPermissionMode>,
        #[serde(default)]
        handoff_summary: Option<String>,
    },
}
