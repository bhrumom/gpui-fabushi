//! Channel task merging, validation, and draft helpers.

use super::channels_core::*;
use super::limits::{ContractError, INPUT_LIMITS, non_null_option};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;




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


impl ChannelRoutingDecision {
    pub fn decode_strict(
        value: &serde_json::Value,
        alias_to_agent: Option<&BTreeMap<String, String>>,
    ) -> Result<Self, ContractError> {
        let serde_json::Value::Object(map) = value else {
            return Err(ContractError::InvalidValue(
                "Routing decision must be a JSON object.".to_string(),
            ));
        };
        if map.len() != 1 {
            return Err(ContractError::InvalidValue(
                "Routing decision must contain exactly 1 key (excess properties rejected)."
                    .to_string(),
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
                return Err(ContractError::InvalidValue(
                    "agentIds must be an array.".to_string(),
                ));
            };
            if arr.is_empty() || arr.len() > INPUT_LIMITS.agents {
                return Err(ContractError::InvalidValue(
                    "agentIds must have 1..=100 items.".to_string(),
                ));
            }
            let mut ids = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str().filter(|s| !s.is_empty()) else {
                    return Err(ContractError::InvalidValue(
                        "agentIds item must be non-empty string.".to_string(),
                    ));
                };
                ids.push(resolve(s));
            }
            return Ok(Self::AssignAgents { agent_ids: ids });
        }
        if let Some(val) = map.get("taskId") {
            let Some(s) = val.as_str().filter(|s| !s.is_empty()) else {
                return Err(ContractError::InvalidValue(
                    "taskId must be non-empty string.".to_string(),
                ));
            };
            return Ok(Self::ResumeTask {
                task_id: s.to_string(),
            });
        }
        if let Some(val) = map.get("idle") {
            if val.as_bool() == Some(true) {
                return Ok(Self::Idle);
            }
            return Err(ContractError::InvalidValue(
                "idle must be literal true.".to_string(),
            ));
        }
        if let Some(val) = map.get("agentId") {
            let Some(s) = val.as_str().filter(|s| !s.is_empty()) else {
                return Err(ContractError::InvalidValue(
                    "agentId must be non-empty string.".to_string(),
                ));
            };
            return Ok(Self::AskLead {
                agent_id: resolve(s),
            });
        }
        if let Some(val) = map.get("question") {
            let Some(s) = val.as_str() else {
                return Err(ContractError::InvalidValue(
                    "question must be a string.".to_string(),
                ));
            };
            return Ok(Self::ClarifyQuestion {
                question: s.to_string(),
            });
        }
        Err(ContractError::InvalidValue(
            "Unknown routing decision shape.".to_string(),
        ))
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
