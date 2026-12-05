//! Channel task merging, validation, and draft helpers.

use std::collections::{BTreeMap, HashSet};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use super::avatar::AvatarHue;
use super::channels_core::*;
use super::conversation::ConversationMessageStatus;
use super::limits::{
    ContractError, INPUT_LIMITS, double_option, is_bounded_string, is_identifier, is_iso_timestamp, non_null_option, utf16_len,
};
use super::routines::{RoutineLimitPolicy, RoutineMissedPolicy, RoutineSchedule};


pub fn channel_page_tasks(tasks: &[ChannelTask], messages: &[ChannelMessage]) -> Vec<ChannelTask> {
    let open_runs: HashSet<&str> = tasks
        .iter()
        .filter(|t| !finished_channel_task(t))
        .map(|t| t.root_task_id.as_str())
        .collect();
    let msg_task_ids: HashSet<&str> = messages
        .iter()
        .filter_map(|m| m.task_id.as_deref())
        .collect();
    let msg_ids: HashSet<&str> = messages.iter().map(|m| m.id.as_str()).collect();
    tasks
        .iter()
        .filter(|t| {
            open_runs.contains(t.root_task_id.as_str())
                || msg_task_ids.contains(t.id.as_str())
                || msg_ids.contains(t.request_message_id.as_str())
        })
        .cloned()
        .collect()
}

pub fn merge_channel_tasks(
    newer: &[ChannelTask],
    older: &[ChannelTask],
    messages: &[ChannelMessage],
) -> Vec<ChannelTask> {
    let newer_ids: HashSet<&str> = newer.iter().map(|t| t.id.as_str()).collect();
    let msg_task_ids: HashSet<&str> = messages
        .iter()
        .filter_map(|m| m.task_id.as_deref())
        .collect();
    let msg_ids: HashSet<&str> = messages.iter().map(|m| m.id.as_str()).collect();
    let mut kept: Vec<ChannelTask> = older
        .iter()
        .filter(|t| {
            !newer_ids.contains(t.id.as_str())
                && finished_channel_task(t)
                && (msg_task_ids.contains(t.id.as_str())
                    || msg_ids.contains(t.request_message_id.as_str()))
        })
        .cloned()
        .collect();
    kept.extend_from_slice(newer);
    kept
}

pub fn closed_channel_task_sequences(
    newer: &[ChannelTask],
    older: &[ChannelTask],
    messages: &[ChannelMessage],
) -> Vec<u64> {
    let newer_ids: HashSet<&str> = newer.iter().map(|t| t.id.as_str()).collect();
    let closed: Vec<&ChannelTask> = older
        .iter()
        .filter(|t| !newer_ids.contains(t.id.as_str()) && !finished_channel_task(t))
        .collect();
    if closed.is_empty() {
        return Vec::new();
    }
    let mut seqs: Vec<u64> = messages
        .iter()
        .filter(|m| {
            closed
                .iter()
                .any(|t| m.task_id.as_deref() == Some(t.id.as_str()) || m.id == t.request_message_id)
        })
        .map(|m| m.sequence)
        .collect();
    seqs.sort_unstable_by(|a, b| b.cmp(a));
    seqs.dedup();
    seqs
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ChannelRoutineOrigin {
    Routine {
        #[serde(rename = "routineId")]
        routine_id: String,
        #[serde(rename = "routineName")]
        routine_name: String,
        #[serde(rename = "runId")]
        run_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ChannelCommand {
    Save {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "channelId")]
        channel_id: String,
        draft: ChannelDraft,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "non_null_option"
        )]
        update: Option<bool>,
    },
    Restore {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "channelId")]
        channel_id: String,
    },
    Archive {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "channelId")]
        channel_id: String,
    },
    Send {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "channelId")]
        channel_id: String,
        text: String,
        #[serde(rename = "recipientAgentId", deserialize_with = "Option::deserialize")]
        recipient_agent_id: Option<String>,
        #[serde(rename = "replyToMessageId", deserialize_with = "Option::deserialize")]
        reply_to_message_id: Option<String>,
        #[serde(rename = "attachmentDraftIds")]
        attachment_draft_ids: Vec<String>,
    },
    Request {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "channelId")]
        channel_id: String,
        text: String,
        #[serde(rename = "recipientAgentId", deserialize_with = "Option::deserialize")]
        recipient_agent_id: Option<String>,
        #[serde(rename = "requestMessageId")]
        request_message_id: String,
        origin: ChannelRoutineOrigin,
    },
    Stop {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "channelId")]
        channel_id: String,
        #[serde(rename = "taskId")]
        task_id: String,
        #[serde(rename = "recipientAgentId", deserialize_with = "Option::deserialize")]
        recipient_agent_id: Option<String>,
    },
    Resume {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "channelId")]
        channel_id: String,
        #[serde(rename = "taskId")]
        task_id: String,
        #[serde(rename = "recipientAgentId", deserialize_with = "Option::deserialize")]
        recipient_agent_id: Option<String>,
    },
    Reassign {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "channelId")]
        channel_id: String,
        #[serde(rename = "taskId")]
        task_id: String,
        #[serde(rename = "recipientAgentId", deserialize_with = "Option::deserialize")]
        recipient_agent_id: Option<String>,
    },
    Cancel {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "channelId")]
        channel_id: String,
        #[serde(rename = "taskId")]
        task_id: String,
        #[serde(rename = "recipientAgentId", deserialize_with = "Option::deserialize")]
        recipient_agent_id: Option<String>,
    },
    Read {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "channelId")]
        channel_id: String,
        #[serde(rename = "throughSequence")]
        through_sequence: u64,
    },
}

/// 5-shape Lead-Agent router decision (`channel-service.ts:L141-L156`), rejecting excess keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelRoutingDecision {
    AssignAgents { agent_ids: Vec<String> },
    ResumeTask { task_id: String },
    Idle,
    AskLead { agent_id: String },
    ClarifyQuestion { question: String },
}

impl Serialize for ChannelRoutingDecision {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            Self::AssignAgents { agent_ids } => map.serialize_entry("agentIds", agent_ids)?,
            Self::ResumeTask { task_id } => map.serialize_entry("taskId", task_id)?,
            Self::Idle => map.serialize_entry("idle", &true)?,
            Self::AskLead { agent_id } => map.serialize_entry("agentId", agent_id)?,
            Self::ClarifyQuestion { question } => map.serialize_entry("question", question)?,
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for ChannelRoutingDecision {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let val = serde_json::Value::deserialize(deserializer)?;
        Self::decode_strict(&val, None).map_err(serde::de::Error::custom)
    }
}

/// Builds `(agent_id -> mK, mK -> agent_id)` deduplicating repeated `member_ids` and skipping any `mK` that collides with a literal `agent_id`.
pub fn build_member_alias_map(
    member_ids: &[String],
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let literal_set: HashSet<&str> = member_ids.iter().map(String::as_str).collect();
    let mut agent_to_alias = BTreeMap::new();
    let mut alias_to_agent = BTreeMap::new();
    let mut k = 1usize;
    for member_id in member_ids {
        if agent_to_alias.contains_key(member_id.as_str()) {
            continue;
        }
        loop {
            let candidate = format!("m{k}");
            k += 1;
            if !literal_set.contains(candidate.as_str()) {
                agent_to_alias.insert(member_id.clone(), candidate.clone());
                alias_to_agent.insert(candidate, member_id.clone());
                break;
            }
        }
    }
    (agent_to_alias, alias_to_agent)
}

impl ChannelRoutingDecision {
    pub fn decode_strict(
        value: &serde_json::Value,
        alias_to_agent: Option<&BTreeMap<String, String>>,
    ) -> Result<Self, ContractError> {
        let serde_json::Value::Object(map) = value else {
            return Err(ContractError::InvalidValue("Routing decision must be a JSON object.".to_string()));
        };
        if map.len() != 1 {
            return Err(ContractError::InvalidValue(
                "Routing decision must contain exactly 1 key (excess properties rejected).".to_string(),
            ));
        }
        let resolve = |raw_id: &str| -> String {
            alias_to_agent
                .and_then(|m| m.get(raw_id))
                .cloned()
                .unwrap_or_else(|| raw_id.to_string())
        };
        if let Some(val) = map.get("agentIds") {
            let Some(arr) = val.as_array() else {
                return Err(ContractError::InvalidValue("agentIds must be an array.".to_string()));
            };
            if arr.is_empty() || arr.len() > INPUT_LIMITS.agents {
                return Err(ContractError::InvalidValue("agentIds must have 1..=100 items.".to_string()));
            }
            let mut ids = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str().filter(|s| !s.is_empty()) else {
                    return Err(ContractError::InvalidValue("agentIds item must be non-empty string.".to_string()));
                };
                ids.push(resolve(s));
            }
            return Ok(Self::AssignAgents { agent_ids: ids });
        }
        if let Some(val) = map.get("taskId") {
            let Some(s) = val.as_str().filter(|s| !s.is_empty()) else {
                return Err(ContractError::InvalidValue("taskId must be non-empty string.".to_string()));
            };
            return Ok(Self::ResumeTask {
                task_id: s.to_string(),
            });
        }
        if let Some(val) = map.get("idle") {
            if val.as_bool() == Some(true) {
                return Ok(Self::Idle);
            }
            return Err(ContractError::InvalidValue("idle must be literal true.".to_string()));
        }
        if let Some(val) = map.get("agentId") {
            let Some(s) = val.as_str().filter(|s| !s.is_empty()) else {
                return Err(ContractError::InvalidValue("agentId must be non-empty string.".to_string()));
            };
            return Ok(Self::AskLead {
                agent_id: resolve(s),
            });
        }
        if let Some(val) = map.get("question") {
            let Some(s) = val.as_str() else {
                return Err(ContractError::InvalidValue("question must be a string.".to_string()));
            };
            return Ok(Self::ClarifyQuestion {
                question: s.to_string(),
            });
        }
        Err(ContractError::InvalidValue("Unknown routing decision shape.".to_string()))
    }

    /// Parses raw Lead-Router JSON text, falling back to `AskLead { agent_id: lead_agent_id }` on error.
    pub fn decode_or_lead_fallback(
        raw_json: &str,
        alias_to_agent: Option<&BTreeMap<String, String>>,
        lead_agent_id: &str,
    ) -> Self {
        serde_json::from_str::<serde_json::Value>(raw_json)
            .ok()
            .and_then(|v| Self::decode_strict(&v, alias_to_agent).ok())
            .unwrap_or_else(|| Self::AskLead {
                agent_id: lead_agent_id.to_string(),
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelHandoffToolInput {
    pub recipient_agent_id: String,
    pub task: String,
    pub expected_result: String,
    pub source_message_ids: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub resources: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub dependencies: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SendToChannelToolInput {
    pub channel_id: String,
    pub text: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub recipient_agent_ids: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub paths: Option<Vec<String>>,
}

/// Core 6 `ChannelToolCall` variants (`PROJECT.md § Interface Contracts § 1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum ChannelToolCall {
    Assign(ChannelHandoffToolInput),
    Transfer(ChannelHandoffToolInput),
    Reply {
        #[serde(rename = "messageId")]
        message_id: String,
        text: String,
    },
    Result {
        text: String,
    },
    Cancel {
        #[serde(rename = "taskId")]
        task_id: String,
    },
    SendToChannel(SendToChannelToolInput),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelToolDefinition {
    pub name: &'static str,
    pub person_only: bool,
}

/// Complete 15 in-channel `channel_*` tools (`src/backend/channel-tools.ts:L29-L134`).
pub const CHANNEL_TOOL_DEFINITIONS: [ChannelToolDefinition; 15] = [
    ChannelToolDefinition { name: "channel_history", person_only: false },
    ChannelToolDefinition { name: "channel_assign", person_only: false },
    ChannelToolDefinition { name: "channel_transfer", person_only: false },
    ChannelToolDefinition { name: "channel_result", person_only: false },
    ChannelToolDefinition { name: "channel_reply", person_only: false },
    ChannelToolDefinition { name: "channel_cancel", person_only: true },
    ChannelToolDefinition { name: "channel_remember", person_only: false },
    ChannelToolDefinition { name: "channel_forget_memory", person_only: false },
    ChannelToolDefinition { name: "channel_add_member", person_only: true },
    ChannelToolDefinition { name: "channel_remove_member", person_only: true },
    ChannelToolDefinition { name: "channel_set_instructions", person_only: true },
    ChannelToolDefinition { name: "channel_list_routines", person_only: true },
    ChannelToolDefinition { name: "channel_create_routine", person_only: true },
    ChannelToolDefinition { name: "channel_update_routine", person_only: true },
    ChannelToolDefinition { name: "channel_delete_routine", person_only: true },
];

pub const EXTERNAL_CHANNEL_TOOL_NAMES: [&str; 4] = [
    "list_channels",
    "send_to_channel",
    "create_channel",
    "update_channel",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelHistoryToolInput {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub before_sequence: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub attachment_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub message_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub offset: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ChannelCreateRoutineToolInput {
    pub name: String,
    pub instruction: String,
    pub schedule: RoutineSchedule,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub active: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub timezone: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub limit_policy: Option<RoutineLimitPolicy>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub missed_policy: Option<RoutineMissedPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ChannelUpdateRoutineToolInput {
    pub routine_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub name: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub instruction: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub schedule: Option<RoutineSchedule>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub active: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub limit_policy: Option<RoutineLimitPolicy>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub missed_policy: Option<RoutineMissedPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CreateChannelToolIcon {
    pub name: ChannelIconName,
    pub hue: AvatarHue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CreateChannelToolInput {
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub title: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub instructions: Option<String>,
    pub member_agent_ids: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub lead_agent_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub isolated: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub icon: Option<CreateChannelToolIcon>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub image_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListChannelsToolInput {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub archived: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct UpdateChannelToolInput {
    pub channel_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub name: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub title: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub instructions: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub add_member_agent_ids: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub remove_member_agent_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub lead_agent_id: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub isolated: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub icon: Option<Option<CreateChannelToolIcon>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub image_path: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub archived: Option<bool>,
}

/// Deterministic UUIDv8-style channel ID from `sha256("create_channel:" + idempotency_key)` (`channel-agent-tools.ts:L187-L192`).
pub fn deterministic_create_channel_id(idempotency_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"create_channel:");
    hasher.update(idempotency_key.as_bytes());
    let mut bytes: [u8; 16] = hasher.finalize()[..16].try_into().expect("16 bytes");
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x0f) | 0xa0;
    uuid::Uuid::from_bytes(bytes).to_string()
}

pub fn strip_memory_bracket_id(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(stripped) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        stripped.trim()
    } else {
        trimmed
    }
}

fn request_reply_count(tasks: &[ChannelTask], root: &ChannelTask) -> usize {
    let roots: HashSet<&str> = tasks
        .iter()
        .filter(|t| t.parent_task_id.is_none() && t.request_message_id == root.request_message_id)
        .map(|t| t.id.as_str())
        .collect();
    tasks
        .iter()
        .filter(|t| {
            t.parent_task_id.is_some()
                && roots.contains(t.root_task_id.as_str())
                && t.source_message_ids
                    .first()
                    .is_some_and(|s| s.starts_with(CHANNEL_REPLY_ID_PREFIX))
        })
        .count()
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChannelReplyOutcome {
    Accepted { target: Box<ChannelMessage>, text: String },
    Refused { reason: String },
}

fn refuse_reply(reason: impl AsRef<str>) -> ChannelReplyOutcome {
    ChannelReplyOutcome::Refused {
        reason: format!("{} Do not mention this refusal.", reason.as_ref()),
    }
}

/// Exact `checkChannelReply` validator (`src/backend/channel-replies.ts:L42-L65`).
pub fn check_channel_reply<F>(
    message_id: Option<&str>,
    raw_text: Option<&str>,
    agent_id: &str,
    root: &ChannelTask,
    tasks: &[ChannelTask],
    target: Option<&ChannelMessage>,
    result_posted: bool,
    is_available: F,
) -> ChannelReplyOutcome
where
    F: Fn(&str) -> bool,
{
    let text = raw_text.map(str::trim).unwrap_or("");
    if message_id.is_none() || text.is_empty() || utf16_len(text) > CHANNEL_REPLY_CHARACTERS {
        return refuse_reply(format!(
            "A reply needs messageId, the id of another member's message in this channel, and text of at most {CHANNEL_REPLY_CHARACTERS} characters."
        ));
    }
    if result_posted {
        return refuse_reply("You published your result. Do not reply after it.");
    }
    if matches!(root.state, ChannelTaskState::Completed | ChannelTaskState::Cancelled) {
        return refuse_reply("This request has ended. Do not reply.");
    }
    let Some(target) = target else {
        return refuse_reply("The message is not in this channel, or it is still streaming.");
    };
    if target.message.status == ConversationMessageStatus::Streaming {
        return refuse_reply("The message is not in this channel, or it is still streaming.");
    }
    if target.author.kind != ChannelMessageAuthorKind::Agent || target.author.id == agent_id {
        return refuse_reply("Reply only to a message of another channel member. Answer a person in your own reply.");
    }
    if !is_available(&target.author.id) {
        return refuse_reply(format!(
            "{} takes no work now. Do your task without it.",
            target.author.name
        ));
    }
    if request_reply_count(tasks, root) >= CHANNEL_REPLY_LIMIT {
        return refuse_reply(format!(
            "This request has its {CHANNEL_REPLY_LIMIT} member replies. Do not reply again: decide with what you have and finish your task."
        ));
    }
    ChannelReplyOutcome::Accepted {
        target: Box::new(target.clone()),
        text: text.to_string(),
    }
}

pub fn channel_reply_sender(sender_id: &str, sender_name: &str) -> String {
    format!(
        "Reply from channel member {sender_name} ({sender_id}) to your message. It is not a message from the user."
    )
}

pub fn channel_reply_expected_result(sender_id: &str, sender_name: &str) -> String {
    format!(
        "This is a reply from channel member {sender_name} ({sender_id}) to your message, not a message from the user and not an assignment. {sender_name} waits for your answer. Answer it in one short message: answer its question, say if you agree, or say what you disagree with and why. Your message goes back to {sender_name}. Do not thank. Do not use channel_reply, channel_assign or channel_transfer, and do not change the channel."
    )
}
