use crate::extensions::inference::provider_session::{ProviderMessage, ProviderSessionError};
use crate::extensions::telemetry::sand_error_tags::SandErrorValue;
use crate::extensions::telemetry::turn_empty_delivery_telemetry::TurnEmptyDeliveryReport;
use crate::runner::{StreamFailureKind, TransientStreamError, TurnRunOptions};
use crate::runner::would_recover_via_prepend;

use super::send_pipeline::{PersistedSendContext, RecoverySend};

pub const MAX_REPLY_NUDGES: usize = 3;
pub const REPLY_NUDGE_PROMPT: &str = "Your previous turn left the user without the result they're waiting on — you never called SendMessage that turn, or every SendMessage you tried failed to deliver. Either way they received nothing and are still waiting. Do not assume a send from an earlier turn covered it: an opening acknowledgement back then did not deliver this result (ack ≠ delivery). Deliver the result now by actually invoking the SendMessage tool — make a real tool/function call, not text you write. Plain assistant text is NEVER shown to the user; only a real SendMessage tool invocation reaches them, so if you don't call the tool they just keep seeing silence.";
pub const CLOSING_SEND_NUDGE_PROMPT: &str = "Your previous turn acknowledged the user and then ran tool calls, but ended without a follow-up SendMessage — the last thing the user saw is that opening acknowledgement, so whatever the tool calls produced after it never reached them. If that work produced the result or answer they are waiting on, deliver it now by actually invoking the SendMessage tool — make a real tool/function call, not text you write. Plain assistant text is NEVER shown to the user; only a real SendMessage tool invocation reaches them. If the work is genuinely unfinished, continue it and send the result once you have it.";

pub fn is_delivery_owed(sent_message_count: u64, reacted: bool) -> bool {
    sent_message_count == 0 && !reacted
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnTerminalKind {
    WaitingUser,
    Cancelled,
    Completed,
    Failed,
}

impl TurnTerminalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WaitingUser => "waiting_user",
            Self::Cancelled => "cancelled",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnTerminalProjection {
    pub kind: TurnTerminalKind,
    pub delivered: bool,
    pub reply_nudge_owed: bool,
}




#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyNudgeTurnInput {
    pub lifecycle_messages: Vec<ProviderMessage>,
    pub provider_messages: Vec<ProviderMessage>,
    pub options: TurnRunOptions,
}

fn shape_hidden_nudge_turn_input(
    lifecycle_messages: &[ProviderMessage],
    provider_messages: &[ProviderMessage],
    options: &TurnRunOptions,
    prompt: &str,
) -> ReplyNudgeTurnInput {
    let pending_user_request = provider_messages
        .iter()
        .rev()
        .find(|message| message.role == "user" && !message.content.trim().is_empty())
        .or_else(|| {
            lifecycle_messages
                .iter()
                .rev()
                .find(|message| message.role == "user" && !message.content.trim().is_empty())
        })
        .map(|message| message.content.trim());
    let nudge_content = pending_user_request.map_or_else(
        || prompt.to_string(),
        |request| {
            format!(
                "{prompt}\n\nThe user request still pending from this same turn is reproduced verbatim below. Answer this exact request when you invoke SendMessage; preserve every explicit marker, constraint, and requested output detail.\n\n--- BEGIN PENDING USER REQUEST ---\n{request}\n--- END PENDING USER REQUEST ---"
            )
        },
    );
    let nudge = ProviderMessage {
        role: "user".into(),
        content: nudge_content.clone(),
    };
    let mut shaped_lifecycle_messages = lifecycle_messages.to_vec();
    shaped_lifecycle_messages.push(nudge.clone());
    let mut shaped_provider_messages = provider_messages.to_vec();
    shaped_provider_messages.push(nudge);
    let mut shaped_options = options.clone();
    shaped_options.message_id = None;
    shaped_options.recent_message_text = Some(nudge_content);
    shaped_options.recent_message_rich_text = None;
    shaped_options.recent_user_messages.clear();
    shaped_options.is_fork = false;
    shaped_options.attachment_count = 0;
    shaped_options.image_count = 0;
    shaped_options.video_count = 0;
    shaped_options.has_reply_context = false;
    ReplyNudgeTurnInput {
        lifecycle_messages: shaped_lifecycle_messages,
        provider_messages: shaped_provider_messages,
        options: shaped_options,
    }
}




pub struct QueuedTurnRecoveryCheck<'a> {
    pub epoch: u64,
    pub current_epoch: u64,
    pub recovery_break_epoch: u64,
    pub prompt: &'a str,
    pub context: &'a PersistedSendContext,
    pub latest_recovery: Option<&'a RecoverySend>,
    pub is_fork: bool,
    pub has_reply_context: bool,
    pub attachment_count: usize,
    pub image_count: usize,
    pub video_count: usize,
}

pub fn should_supersede_stale_turn(args: QueuedTurnRecoveryCheck<'_>) -> bool {
    if args.epoch == args.current_epoch {
        return false;
    }
    let Some(message_id) = args
        .context
        .user_message_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return false;
    };
    if args.is_fork
        || args.has_reply_context
        || args.attachment_count > 0
        || args.image_count > 0
        || args.video_count > 0
    {
        return false;
    }
    let Some(raw_text) = args
        .context
        .recent_user_messages
        .iter()
        .find(|message| message.id == message_id)
        .map(|message| message.text.as_str())
    else {
        return false;
    };
    if raw_text != args.prompt.trim() || args.epoch <= args.recovery_break_epoch {
        return false;
    }
    let Some(latest) = args.latest_recovery else {
        return false;
    };
    latest.epoch == args.current_epoch
        && would_recover_via_prepend(
            &latest.recent_user_messages,
            &latest.message_id,
            message_id,
        )
}
