//! Channel reply, routing, and validation helpers.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::std_util::{format_uuid, sha256_slices};

use super::avatar::AvatarHue;
use super::channels_core::*;
use super::conversation::ConversationMessageStatus;
use super::limits::utf16_len;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CreateChannelToolIcon {
    pub name: ChannelIconName,
    pub hue: AvatarHue,
}




/// Deterministic UUIDv8-style channel ID from `sha256("create_channel:" + idempotency_key)` (`channel-agent-tools.ts:L187-L192`).
pub fn deterministic_create_channel_id(idempotency_key: &str) -> String {
    let digest = sha256_slices(&[b"create_channel:", idempotency_key.as_bytes()]);
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x0f) | 0xa0;
    format_uuid(bytes)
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


