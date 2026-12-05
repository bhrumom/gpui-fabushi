//! Channel reply, routing, and validation helpers.

use std::collections::{BTreeMap, HashSet};

use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use super::avatar::AvatarHue;
use super::channels_core::*;
use super::channels_ext::*;
use super::conversation::ConversationMessageStatus;
use super::limits::{
    ContractError, INPUT_LIMITS, double_option, is_bounded_string, is_identifier, is_iso_timestamp,
    non_null_option, utf16_len,
};
use super::routines::{RoutineLimitPolicy, RoutineMissedPolicy, RoutineSchedule};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelToolDefinition {
    pub name: &'static str,
    pub person_only: bool,
}

/// Complete 15 in-channel `channel_*` tools (`src/backend/channel-tools.ts:L29-L134`).
pub const CHANNEL_TOOL_DEFINITIONS: [ChannelToolDefinition; 15] = [
    ChannelToolDefinition {
        name: "channel_history",
        person_only: false,
    },
    ChannelToolDefinition {
        name: "channel_assign",
        person_only: false,
    },
    ChannelToolDefinition {
        name: "channel_transfer",
        person_only: false,
    },
    ChannelToolDefinition {
        name: "channel_result",
        person_only: false,
    },
    ChannelToolDefinition {
        name: "channel_reply",
        person_only: false,
    },
    ChannelToolDefinition {
        name: "channel_cancel",
        person_only: true,
    },
    ChannelToolDefinition {
        name: "channel_remember",
        person_only: false,
    },
    ChannelToolDefinition {
        name: "channel_forget_memory",
        person_only: false,
    },
    ChannelToolDefinition {
        name: "channel_add_member",
        person_only: true,
    },
    ChannelToolDefinition {
        name: "channel_remove_member",
        person_only: true,
    },
    ChannelToolDefinition {
        name: "channel_set_instructions",
        person_only: true,
    },
    ChannelToolDefinition {
        name: "channel_list_routines",
        person_only: true,
    },
    ChannelToolDefinition {
        name: "channel_create_routine",
        person_only: true,
    },
    ChannelToolDefinition {
        name: "channel_update_routine",
        person_only: true,
    },
    ChannelToolDefinition {
        name: "channel_delete_routine",
        person_only: true,
    },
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
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    pub lead_agent_id: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub isolated: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    pub icon: Option<Option<CreateChannelToolIcon>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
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
    Accepted {
        target: Box<ChannelMessage>,
        text: String,
    },
    Refused {
        reason: String,
    },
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
    if matches!(
        root.state,
        ChannelTaskState::Completed | ChannelTaskState::Cancelled
    ) {
        return refuse_reply("This request has ended. Do not reply.");
    }
    let Some(target) = target else {
        return refuse_reply("The message is not in this channel, or it is still streaming.");
    };
    if target.message.status == ConversationMessageStatus::Streaming {
        return refuse_reply("The message is not in this channel, or it is still streaming.");
    }
    if target.author.kind != ChannelMessageAuthorKind::Agent || target.author.id == agent_id {
        return refuse_reply(
            "Reply only to a message of another channel member. Answer a person in your own reply.",
        );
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
