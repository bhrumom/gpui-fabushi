//! Pure-Rust conversation status, subagent, memory-change & turn-trace contracts.

use super::limits::{
    INPUT_LIMITS, double_option, is_bounded_string, is_identifier, is_iso_timestamp,
    is_nullable_bounded_string, non_null_option,
};
use serde::{Deserialize, Serialize};

pub const CONVERSATION_SUBAGENT_LIMIT: usize = 24;
pub const CONVERSATION_SUBAGENT_STEP_LIMIT: usize = 40;
pub const CONVERSATION_SUBAGENT_TITLE_LIMIT: usize = 300;
pub const CONVERSATION_TRACE_STEP_LIMIT: usize = 500;
pub const CONVERSATION_TRACE_TEXT_LIMIT: usize = 500;

/// Lightweight conversation message summary for channel transport compatibility.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMessage {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub status: ConversationMessageStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConversationMessageStatus {
    Streaming,
    #[default]
    Completed,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConversationSubagentStatus {
    Running,
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConversationSubagentStepKind {
    Thinking,
    Text,
    Search,
    Read,
    Edit,
    Command,
    Web,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSubagentStep {
    pub id: String,
    pub kind: ConversationSubagentStepKind,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSubagent {
    pub id: String,
    pub title: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub agent_type: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub prompt: Option<String>,
    pub status: ConversationSubagentStatus,
    pub started_at: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub ended_at: Option<String>,
    pub steps: Vec<ConversationSubagentStep>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub error: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub background: Option<bool>,
}

impl ConversationSubagent {
    pub fn is_valid(&self) -> bool {
        is_identifier(&self.id)
            && is_bounded_string(&self.title, CONVERSATION_SUBAGENT_TITLE_LIMIT)
            && is_nullable_bounded_string(self.agent_type.as_deref(), 80)
            && is_nullable_bounded_string(self.prompt.as_deref(), 2_000)
            && is_bounded_string(&self.started_at, 160)
            && is_nullable_bounded_string(self.ended_at.as_deref(), 160)
            && self.steps.len() <= CONVERSATION_SUBAGENT_STEP_LIMIT
            && self
                .steps
                .iter()
                .all(|s| is_identifier(&s.id) && is_bounded_string(&s.text, 500))
            && is_nullable_bounded_string(self.error.as_deref(), 500)
            && self.background.is_none_or(|b| b)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConversationMemoryChangeAction {
    Saved,
    Updated,
    Forgotten,
    NotChanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMemoryChange {
    pub memory_id: String,
    pub action: ConversationMemoryChangeAction,
    pub text: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub previous_text: Option<String>,
}

impl ConversationMemoryChange {
    pub fn is_valid(&self) -> bool {
        is_identifier(&self.memory_id)
            && is_bounded_string(&self.text, INPUT_LIMITS.agent_memory_text)
            && self
                .previous_text
                .as_deref()
                .is_none_or(|p| is_bounded_string(p, INPUT_LIMITS.agent_memory_text))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInstructionsChange {
    pub before: String,
    pub after: String,
}

impl AgentInstructionsChange {
    pub fn is_valid(&self) -> bool {
        is_bounded_string(&self.before, INPUT_LIMITS.agent_instructions_file)
            && is_bounded_string(&self.after, INPUT_LIMITS.agent_instructions_file)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationSkillSuggestion {
    pub name: String,
}

impl ConversationSkillSuggestion {
    pub fn is_valid(&self) -> bool {
        !self.name.trim().is_empty() && is_bounded_string(&self.name, 200)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConversationTraceStepKind {
    Reasoning,
    Tool,
    Message,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationTraceStep {
    pub id: String,
    pub kind: ConversationTraceStepKind,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub text: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub command: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub recipient_agent_ids: Option<Vec<String>>,
    pub started_at: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub ended_at: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub failed: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub error: Option<String>,
}

const MAX_JS_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationTurnTrace {
    pub started_at: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub ended_at: Option<String>,
    pub steps: Vec<ConversationTraceStep>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub tokens: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub cached_input: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    pub cost_usd: Option<Option<f64>>,
}

impl ConversationTurnTrace {
    pub fn is_valid(&self) -> bool {
        is_bounded_string(&self.started_at, 160)
            && is_nullable_bounded_string(self.ended_at.as_deref(), 160)
            && self.steps.len() <= CONVERSATION_TRACE_STEP_LIMIT
            && self.steps.iter().all(|s| {
                is_identifier(&s.id)
                    && s.text
                        .as_deref()
                        .is_none_or(|t| is_bounded_string(t, CONVERSATION_TRACE_TEXT_LIMIT))
                    && s.command
                        .as_deref()
                        .is_none_or(|c| is_bounded_string(c, CONVERSATION_TRACE_TEXT_LIMIT))
                    && s.error
                        .as_deref()
                        .is_none_or(|e| is_bounded_string(e, CONVERSATION_TRACE_TEXT_LIMIT))
                    && s.recipient_agent_ids.as_ref().is_none_or(|ids| {
                        ids.len() <= INPUT_LIMITS.message_recipients
                            && ids.iter().all(|id| is_identifier(id))
                    })
                    && is_bounded_string(&s.started_at, 160)
                    && is_nullable_bounded_string(s.ended_at.as_deref(), 160)
                    && s.failed.is_none_or(|f| f)
            })
            && self.tokens.is_none_or(|t| t <= MAX_JS_SAFE_INTEGER)
            && self.cached_input.is_none_or(|c| c <= MAX_JS_SAFE_INTEGER)
            && self
                .cost_usd
                .as_ref()
                .is_none_or(|opt| opt.is_none_or(|c| c.is_finite() && c >= 0.0))
    }
}
