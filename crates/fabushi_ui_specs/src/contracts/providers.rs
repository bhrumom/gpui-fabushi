//! All 18 `AgentProviderId`s, `ForeignProviderId`, `AgentProviderDescriptor` table,
//! custom provider endpoints & model ID codecs, custom ACP agents, and local server detection.
//! Mirrors `packages/contracts/src/{agent-providers,ipc-custom-providers,ipc-provider-detection,ipc-custom-agents,acp-agent-presets}.ts`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};


pub use super::agents::AgentReasoningEffort;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentProviderId {
    Codex,
    Claude,
    Grok,
    OpenCode,
    Antigravity,
    Cursor,
    Cline,
    Pi,
    Muse,
    Inception,
    DeepSeek,
    OpenRouter,
    Hermes,
    Acp,
    Kimi,
    Devin,
    Copilot,
    Mistral,
}

impl AgentProviderId {
    pub const ALL: [Self; 18] = [
        Self::Codex,
        Self::Claude,
        Self::Grok,
        Self::OpenCode,
        Self::Antigravity,
        Self::Cursor,
        Self::Cline,
        Self::Pi,
        Self::Muse,
        Self::Inception,
        Self::DeepSeek,
        Self::OpenRouter,
        Self::Hermes,
        Self::Acp,
        Self::Kimi,
        Self::Devin,
        Self::Copilot,
        Self::Mistral,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Grok => "grok",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
            Self::Cursor => "cursor",
            Self::Cline => "cline",
            Self::Pi => "pi",
            Self::Muse => "muse",
            Self::Inception => "inception",
            Self::DeepSeek => "deepseek",
            Self::OpenRouter => "openrouter",
            Self::Hermes => "hermes",
            Self::Acp => "acp",
            Self::Kimi => "kimi",
            Self::Devin => "devin",
            Self::Copilot => "copilot",
            Self::Mistral => "mistral",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|p| p.as_str() == raw)
    }
}

pub const AGENT_PROVIDERS: [AgentProviderId; 18] = AgentProviderId::ALL;

pub fn is_provider_id_pattern(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Validated `^[a-z][a-z0-9-]{0,63}$` that is NOT one of the 18 built-in `AgentProviderId`s.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ForeignProviderId(String);

impl ForeignProviderId {
    pub fn parse(value: &str) -> Option<Self> {
        if is_provider_id_pattern(value) && AgentProviderId::parse(value).is_none() {
            Some(Self(value.to_string()))
        } else {
            None
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Serialize for ForeignProviderId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ForeignProviderId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid ForeignProviderId: {raw}")))
    }
}

/// Either a known `AgentProviderId` or an open-protocol `ForeignProviderId`, serialized as plain JSON string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AgentProviderRef {
    Known(AgentProviderId),
    Foreign(ForeignProviderId),
}

impl AgentProviderRef {
    pub fn parse(value: &str) -> Option<Self> {
        if let Some(known) = AgentProviderId::parse(value) {
            Some(Self::Known(known))
        } else {
            ForeignProviderId::parse(value).map(Self::Foreign)
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Known(k) => k.as_str(),
            Self::Foreign(f) => f.as_str(),
        }
    }

    pub const fn as_known(&self) -> Option<AgentProviderId> {
        match self {
            Self::Known(k) => Some(*k),
            Self::Foreign(_) => None,
        }
    }

    pub const fn as_foreign(&self) -> Option<&ForeignProviderId> {
        match self {
            Self::Known(_) => None,
            Self::Foreign(f) => Some(f),
        }
    }
}

impl From<AgentProviderId> for AgentProviderRef {
    fn from(value: AgentProviderId) -> Self {
        Self::Known(value)
    }
}

impl Serialize for AgentProviderRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AgentProviderRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid AgentProviderRef: {raw}")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderCodeSignInKind {
    Device,
    Paste,
    Link,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderSignInPageEnd {
    Callback,
    Page,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderHomeSkillsMode {
    Native,
    Plugin,
    Instructions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkspaceEnforcementKind {
    ToolSandbox,
    CommandSandbox,
    ConfinedProcess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderSteerMode {
    Native,
    Deferred,
    Reported,
}
