//! Pure-Rust agent configuration contract enums & constants.

use serde::{Deserialize, Serialize};

pub const AGENT_BACKUP_MODEL_LIMIT: usize = 8;
pub const AGENT_FOLDER_LIMIT: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentReasoningEffort {
    None,
    Minimal,
    #[default]
    Low,
    Medium,
    High,
    XHigh,
    Max,
    Ultra,
}

impl AgentReasoningEffort {
    pub const ALL: [Self; 8] = [
        Self::None,
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::XHigh,
        Self::Max,
        Self::Ultra,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|e| e.as_str() == raw)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentAccess {
    #[default]
    Full,
    Workspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BusyMessageMode {
    Queue,
    #[default]
    Steer,
}

pub const DEFAULT_BUSY_MESSAGE_MODE: BusyMessageMode = BusyMessageMode::Steer;
