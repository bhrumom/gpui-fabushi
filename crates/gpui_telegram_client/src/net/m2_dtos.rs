use gpui_telegram_proto::cards::{PollCard, TodoCard};
use gpui_telegram_proto::contracts::SearchHitDto;
use gpui_telegram_proto::message::{InlineKeyboardButton, MessageContent, MessageEntity, ReplyMarkup};
use gpui_telegram_proto::miniapp_contracts::BotCommandSpec;
use gpui_telegram_proto::sync::GroupCallParticipantDto;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

fn default_true() -> bool {
    true
}

fn default_one_u32() -> u32 {
    1
}

fn is_false(v: &bool) -> bool {
    !*v
}

// ============================================================================
// A. Scheduled Messages (TD-F27)
// ============================================================================

#[derive(Debug, Deserialize)]
struct ScheduledMessageDtoWire {
    #[serde(default)]
    scheduled_id: Option<i64>,
    #[serde(default)]
    message_id: Option<i64>,
    #[serde(default)]
    id: Option<i64>,
    chat_id: i64,
    #[serde(default)]
    sender_id: u64,
    #[serde(default)]
    topic_id: Option<i64>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    content: Option<MessageContent>,
    #[serde(default)]
    entities: Vec<MessageEntity>,
    #[serde(default)]
    reply_to: Option<i64>,
    #[serde(default)]
    silent: bool,
    scheduled_at_ms: i64,
    #[serde(default)]
    send_when_online: bool,
    #[serde(default)]
    repeat_period_seconds: Option<u32>,
    #[serde(default)]
    schedule_repeat_period: Option<u32>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    created_at_ms: i64,
    #[serde(default)]
    updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "ScheduledMessageDtoWire")]
pub struct ScheduledMessageDto {
    pub scheduled_id: i64,
    pub chat_id: i64,
    #[serde(default)]
    pub sender_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<i64>,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<MessageContent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<MessageEntity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<i64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub silent: bool,
    pub scheduled_at_ms: i64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub send_when_online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_period_seconds: Option<u32>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl From<ScheduledMessageDtoWire> for ScheduledMessageDto {
    fn from(w: ScheduledMessageDtoWire) -> Self {
        Self {
            scheduled_id: w.scheduled_id.or(w.message_id).or(w.id).unwrap_or(0),
            chat_id: w.chat_id,
            sender_id: w.sender_id,
            topic_id: w.topic_id,
            text: w.text,
            content: w.content,
            entities: w.entities,
            reply_to: w.reply_to,
            silent: w.silent,
            scheduled_at_ms: w.scheduled_at_ms,
            send_when_online: w.send_when_online,
            repeat_period_seconds: w.repeat_period_seconds.or(w.schedule_repeat_period),
            status: w.status,
            created_at_ms: w.created_at_ms,
            updated_at_ms: w.updated_at_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct EditScheduledMessageRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<MessageContent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<MessageEntity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_when_online: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_repeat_period: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent: Option<bool>,
}

// ============================================================================
// B. Scoped Deletion (TD-F23)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeleteMessagesScopedRequest {
    pub chat_id: i64,
    pub message_ids: Vec<i64>,
    pub for_everyone: bool,
    pub revoke: bool,
}

impl DeleteMessagesScopedRequest {
    pub fn new(chat_id: i64, message_ids: Vec<i64>, for_everyone: bool) -> Self {
        Self {
            chat_id,
            message_ids,
            for_everyone,
            revoke: for_everyone,
        }
    }
}

#[derive(Debug, Deserialize)]
struct DeleteMessagesScopedResponseWire {
    #[serde(default = "default_true")]
    success: bool,
    #[serde(default)]
    chat_id: i64,
    #[serde(default)]
    deleted_ids: Vec<i64>,
    #[serde(default)]
    for_everyone: Option<bool>,
    #[serde(default)]
    revoke: Option<bool>,
    #[serde(default)]
    pts: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "DeleteMessagesScopedResponseWire")]
pub struct DeleteMessagesScopedResponse {
    pub success: bool,
    pub chat_id: i64,
    #[serde(default)]
    pub deleted_ids: Vec<i64>,
    #[serde(default)]
    pub for_everyone: bool,
    #[serde(default)]
    pub pts: u64,
}

impl From<DeleteMessagesScopedResponseWire> for DeleteMessagesScopedResponse {
    fn from(w: DeleteMessagesScopedResponseWire) -> Self {
        Self {
            success: w.success,
            chat_id: w.chat_id,
            deleted_ids: w.deleted_ids,
            for_everyone: w.for_everyone.or(w.revoke).unwrap_or(false),
            pts: w.pts,
        }
    }
}

// ============================================================================
// C. Join Requests (TD-F49)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRequestDto {
    #[serde(default, alias = "id", skip_serializing_if = "Option::is_none")]
    pub request_id: Option<i64>,
    pub chat_id: i64,
    pub user_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default)]
    pub first_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bio: Option<String>,
    #[serde(default, alias = "invite_id", skip_serializing_if = "Option::is_none")]
    pub invite_link: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<u64>,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at_ms: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct JoinRequestActionResponseWire {
    #[serde(default)]
    success: Option<bool>,
    #[serde(default)]
    approved: Option<bool>,
    #[serde(default)]
    declined: Option<bool>,
    #[serde(default)]
    chat_id: Option<i64>,
    #[serde(default)]
    user_id: Option<u64>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    request: Option<JoinRequestDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "JoinRequestActionResponseWire")]
pub struct JoinRequestActionResponse {
    pub success: bool,
    pub chat_id: i64,
    pub user_id: u64,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<JoinRequestDto>,
}

impl From<JoinRequestActionResponseWire> for JoinRequestActionResponse {
    fn from(w: JoinRequestActionResponseWire) -> Self {
        let chat_id = w
            .chat_id
            .or_else(|| w.request.as_ref().map(|r| r.chat_id))
            .unwrap_or(0);
        let user_id = w
            .user_id
            .or_else(|| w.request.as_ref().map(|r| r.user_id))
            .unwrap_or(0);
        Self {
            success: w.success.or(w.approved).or(w.declined).unwrap_or(true),
            chat_id,
            user_id,
            status: w.status,
            request: w.request,
        }
    }
}

// ============================================================================
// D. Chat Permissions, Member Restrictions, Admin Rights, Settings & Ownership
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateChatPermissionsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_banned_rights: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_send_messages: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_send_media: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_send_polls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_send_other: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_add_web_page_previews: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_change_info: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_invite_users: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_pin_messages: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_manage_topics: Option<bool>,
}

impl UpdateChatPermissionsRequest {
    pub fn from_mask(default_banned_rights: u32) -> Self {
        Self {
            default_banned_rights: Some(default_banned_rights),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatPermissionsResponse {
    #[serde(default = "default_true")]
    pub success: bool,
    pub chat_id: i64,
    #[serde(default)]
    pub default_banned_rights: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RestrictChatMemberRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default)]
    pub banned_rights: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_date_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateChatMemberRightsRequest {
    pub role: String,
    #[serde(default)]
    pub admin_rights: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_anonymous: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct MemberUpdateResponseWire {
    #[serde(default = "default_true")]
    success: bool,
    #[serde(default)]
    chat_id: i64,
    #[serde(default)]
    user_id: u64,
    #[serde(default)]
    role: String,
    #[serde(default)]
    admin_rights: u32,
    #[serde(default)]
    banned_rights: u32,
    #[serde(default)]
    admin_title: Option<String>,
    #[serde(default)]
    custom_title: Option<String>,
    #[serde(default)]
    until_date_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "MemberUpdateResponseWire")]
pub struct MemberUpdateResponse {
    pub success: bool,
    pub chat_id: i64,
    pub user_id: u64,
    pub role: String,
    #[serde(default)]
    pub admin_rights: u32,
    #[serde(default)]
    pub banned_rights: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_date_ms: Option<i64>,
}

impl From<MemberUpdateResponseWire> for MemberUpdateResponse {
    fn from(w: MemberUpdateResponseWire) -> Self {
        Self {
            success: w.success,
            chat_id: w.chat_id,
            user_id: w.user_id,
            role: w.role,
            admin_rights: w.admin_rights,
            banned_rights: w.banned_rights,
            admin_title: w.admin_title.or(w.custom_title),
            until_date_ms: w.until_date_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateChatSettingsExtendedRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo_file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_forum: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slowmode_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_forwards: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_to_send: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_by_request: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_banned_rights: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSettingsExtendedResponse {
    pub chat_id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default)]
    pub is_forum: bool,
    #[serde(default)]
    pub slowmode_seconds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_chat_id: Option<i64>,
    #[serde(default)]
    pub no_forwards: bool,
    #[serde(default)]
    pub join_to_send: bool,
    #[serde(default)]
    pub join_by_request: bool,
    #[serde(default)]
    pub default_banned_rights: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TransferChatOwnershipRequest {
    pub new_owner_user_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TransferChatOwnershipResponseWire {
    #[serde(default)]
    success: Option<bool>,
    #[serde(default)]
    transferred: Option<bool>,
    pub chat_id: i64,
    #[serde(default)]
    pub previous_owner_id: u64,
    #[serde(default)]
    pub new_owner_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "TransferChatOwnershipResponseWire")]
pub struct TransferChatOwnershipResponse {
    pub success: bool,
    pub chat_id: i64,
    pub previous_owner_id: u64,
    pub new_owner_id: u64,
}

impl From<TransferChatOwnershipResponseWire> for TransferChatOwnershipResponse {
    fn from(w: TransferChatOwnershipResponseWire) -> Self {
        Self {
            success: w.success.or(w.transferred).unwrap_or(true),
            chat_id: w.chat_id,
            previous_owner_id: w.previous_owner_id,
            new_owner_id: w.new_owner_id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelPostCommentsResponse {
    pub chat_id: i64,
    pub message_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discussion_chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discussion_message_id: Option<i64>,
    #[serde(default)]
    pub comments: Vec<crate::net::HistoricalMessage>,
    #[serde(default)]
    pub total: usize,
}

// ============================================================================
// E. Admin Log & Channel Boosts (TD-F52)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AdminLogQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdminLogEntryDto {
    #[serde(alias = "id")]
    pub entry_id: i64,
    pub chat_id: i64,
    pub actor_user_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_user_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_message_id: Option<i64>,
    pub action: String,
    #[serde(default, alias = "details")]
    pub details_json: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
    #[serde(default)]
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdminLogResponse {
    pub chat_id: i64,
    #[serde(default)]
    pub entries: Vec<AdminLogEntryDto>,
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatBoostDto {
    pub boost_id: String,
    pub chat_id: i64,
    pub user_id: u64,
    #[serde(default, alias = "slot_id")]
    pub slot: u32,
    #[serde(default = "default_one_u32")]
    pub multiplier: u32,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatBoostsResponse {
    pub chat_id: i64,
    #[serde(default)]
    pub level: u32,
    #[serde(default)]
    pub boost_count: u32,
    #[serde(default)]
    pub next_level_boosts: u32,
    #[serde(default)]
    pub my_boosts: u32,
    #[serde(default)]
    pub boosts: Vec<ChatBoostDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boost_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

// ============================================================================
// F. Rich Send/Forward, Todo, Extended Polls, Saved Tags, Unread, Reports, Translate
// ============================================================================

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ExtendedSendMessageRequest {
    pub chat_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<MessageContent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<MessageEntity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_nonce: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_from_chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_from_msg_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forward_message_ids: Vec<i64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub drop_author: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub drop_captions: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub silent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grouped_id: Option<i64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub media_spoiler: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub invert_caption: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_keyboard: Option<Vec<Vec<InlineKeyboardButton>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_markup: Option<ReplyMarkup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub send_when_online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_repeat_period: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_as_peer_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_result_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_query: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub skip_server_bot_reply: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ExtendedSendMessageResponse {
    #[serde(default)]
    pub message_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_id: Option<i64>,
    #[serde(default)]
    pub pts: u64,
    #[serde(default)]
    pub pts_count: u32,
    #[serde(default)]
    pub duplicate: bool,
    #[serde(default)]
    pub date_ms: i64,
    #[serde(default)]
    pub sender_id: u64,
    #[serde(default)]
    pub chat_id: i64,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grouped_id: Option<i64>,
    #[serde(default)]
    pub media_spoiler: bool,
    #[serde(default)]
    pub invert_caption: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_markup: Option<ReplyMarkup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_bot_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ForwardMessagesRequest {
    pub from_chat_id: i64,
    pub to_chat_id: i64,
    pub message_ids: Vec<i64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub drop_author: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub drop_captions: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub silent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NewTodoItemInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TodoMutationResponse {
    #[serde(default = "default_true")]
    pub success: bool,
    #[serde(default)]
    pub chat_id: i64,
    #[serde(default)]
    pub message_id: i64,
    #[serde(default)]
    pub pts: u64,
    pub todo: TodoCard,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CreatePollExtendedRequest {
    pub question: String,
    pub options: Vec<String>,
    #[serde(default = "default_true")]
    pub is_anonymous: bool,
    #[serde(default)]
    pub multiple_choice: bool,
    #[serde(default)]
    pub is_quiz: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correct_option_id: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solution: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub solution_entities: Vec<MessageEntity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_period: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_date: Option<i64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub shuffle_options: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub revoting_disabled: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub open_answers: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_adding_options: bool,
    #[serde(default, alias = "hide_results_until_closes", skip_serializing_if = "is_false")]
    pub hide_results_until_close: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_nonce: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PollCreateExtendedResponse {
    #[serde(default = "default_true")]
    pub success: bool,
    pub chat_id: i64,
    pub message_id: i64,
    #[serde(default)]
    pub pts: u64,
    pub poll: PollCard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollVoterDto {
    pub user_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default)]
    pub first_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_id: Option<u8>,
    #[serde(default)]
    pub option_ids: Vec<u8>,
    #[serde(default)]
    pub voted_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollVotersResponse {
    pub poll_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_id: Option<u8>,
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub voters: Vec<PollVoterDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTagDto {
    #[serde(default, alias = "id")]
    pub tag_id: String,
    #[serde(default, alias = "tag")]
    pub emoji: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_emoji_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, alias = "count")]
    pub message_count: u32,
    #[serde(default)]
    pub message_ids: Vec<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AddSavedTagRequest {
    pub emoji: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_emoji_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct MarkUnreadResponseWire {
    #[serde(default = "default_true")]
    success: bool,
    chat_id: i64,
    #[serde(default)]
    marked_unread: Option<bool>,
    #[serde(default)]
    unread: Option<bool>,
    #[serde(default)]
    unread_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "MarkUnreadResponseWire")]
pub struct MarkUnreadResponse {
    pub success: bool,
    pub chat_id: i64,
    pub marked_unread: bool,
    #[serde(default)]
    pub unread_count: u32,
}

impl From<MarkUnreadResponseWire> for MarkUnreadResponse {
    fn from(w: MarkUnreadResponseWire) -> Self {
        let marked_unread = w.marked_unread.or(w.unread).unwrap_or(false);
        Self {
            success: w.success,
            chat_id: w.chat_id,
            marked_unread,
            unread_count: w.unread_count,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SubmitReportRequest {
    pub target_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub story_id: Option<String>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitReportResponse {
    pub report_id: String,
    pub status: String,
    #[serde(default)]
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TranslateMessageRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<i64>,
    pub target_lang: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_lang: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranslateMessageResponse {
    pub translated_text: String,
    #[serde(default, alias = "from_lang")]
    pub source_lang: String,
    #[serde(default, alias = "to_lang")]
    pub target_lang: String,
    #[serde(default)]
    pub provider: String,
}

// ============================================================================
// G. OpenGraph Preview, Instant View, Stickers/GIFs Upload, Shared Media, Search
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebPagePreviewDto {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default)]
    pub has_instant_view: bool,
}

#[derive(Debug, Deserialize)]
struct InstantViewBlockDtoWire {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default, rename = "type")]
    block_type: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    items: Vec<String>,
    #[serde(default)]
    rows: Vec<Vec<String>>,
    #[serde(default, alias = "src")]
    url: Option<String>,
    #[serde(default, alias = "alt")]
    caption: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    level: Option<u8>,
    #[serde(default)]
    ordered: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "InstantViewBlockDtoWire")]
pub struct InstantViewBlockDto {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordered: Option<bool>,
}

impl From<InstantViewBlockDtoWire> for InstantViewBlockDto {
    fn from(w: InstantViewBlockDtoWire) -> Self {
        Self {
            kind: w.kind.or(w.block_type).unwrap_or_default(),
            text: w.text,
            items: w.items,
            rows: w.rows,
            url: w.url,
            caption: w.caption,
            language: w.language,
            level: w.level,
            ordered: w.ordered,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstantViewPageDto {
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, alias = "cover_image", skip_serializing_if = "Option::is_none")]
    pub cover_image_url: Option<String>,
    #[serde(default)]
    pub blocks: Vec<InstantViewBlockDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CreateStickerInput {
    pub emoji: String,
    pub file_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_animated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_video: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CreateStickerSetRequest {
    pub short_name: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_animated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_video: bool,
    pub stickers: Vec<CreateStickerInput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UploadGifRequest {
    pub file_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_file_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SharedMediaQuery {
    pub media_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SharedMediaItemDto {
    #[serde(default)]
    pub chat_id: i64,
    #[serde(default)]
    pub message_id: i64,
    #[serde(default)]
    pub sender_id: u64,
    #[serde(default)]
    pub date_ms: i64,
    #[serde(default)]
    pub media_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grouped_id: Option<i64>,
    #[serde(flatten, default, skip_serializing_if = "Map::is_empty")]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharedMediaPageDto {
    pub chat_id: i64,
    #[serde(default, alias = "type")]
    pub media_type: String,
    #[serde(default)]
    pub items: Vec<SharedMediaItemDto>,
    #[serde(default, alias = "next_before_id", skip_serializing_if = "Option::is_none")]
    pub next_offset_id: Option<i64>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UnifiedSearchQuery {
    #[serde(default)]
    pub q: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_date: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_date: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hashtag: Option<String>,
    #[serde(default)]
    pub include_public: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicPeerSearchHitDto {
    #[serde(default)]
    pub kind: String,
    #[serde(default, alias = "chat_id", alias = "user_id")]
    pub peer_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, alias = "first_name")]
    pub title: String,
    #[serde(default, alias = "bio", skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_count: Option<u32>,
    #[serde(default)]
    pub is_verified: bool,
    #[serde(default)]
    pub is_bot: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnifiedSearchResponseDto {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub hits: Vec<SearchHitDto>,
    #[serde(default)]
    pub results: Vec<crate::net::SearchResultItemDto>,
    #[serde(default, alias = "peers")]
    pub public_peers: Vec<PublicPeerSearchHitDto>,
}

// ============================================================================
// H. Stories Reply, Secret Chats, Group Calls SFU (TD-F54, TD-F55, TD-F57)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoryReplyResponse {
    #[serde(default = "default_true")]
    pub success: bool,
    pub story_id: String,
    pub chat_id: i64,
    pub message_id: i64,
    #[serde(default)]
    pub pts: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InitSecretChatRequest {
    pub peer_user_id: u64,
    pub dh_public_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AcceptSecretChatRequest {
    pub chat_id: i64,
    pub dh_public_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RekeySecretChatRequest {
    pub chat_id: i64,
    pub new_dh_public_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretChatDto {
    pub chat_id: i64,
    pub initiator_user_id: u64,
    #[serde(alias = "recipient_user_id")]
    pub participant_user_id: u64,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiator_public_key_b64: Option<String>,
    #[serde(default, alias = "recipient_public_key_b64", skip_serializing_if = "Option::is_none")]
    pub participant_public_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_fingerprint: Option<String>,
    #[serde(default)]
    pub ttl_seconds: u32,
    #[serde(default, alias = "rekey_generation")]
    pub rekey_epoch: u32,
    #[serde(default)]
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CreateGroupCallRequest {
    pub chat_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, alias = "muted")]
    pub join_muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct JoinGroupCallRequest {
    pub chat_id: i64,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub video_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdp_offer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MuteGroupCallParticipantRequest {
    pub chat_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_user_id: Option<u64>,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupCallStateDto {
    pub chat_id: i64,
    #[serde(default)]
    pub room_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub active: bool,
    #[serde(default, alias = "created_by")]
    pub creator_user_id: u64,
    #[serde(default)]
    pub participants: Vec<GroupCallParticipantDto>,
    #[serde(default)]
    pub active_speakers: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_sharer: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdp_answer: Option<String>,
    #[serde(default, alias = "created_at_ms")]
    pub started_at_ms: i64,
}

// ============================================================================
// I. Bot Management & General Inline Query (TD-F63, TD-F64, TD-F69, TD-F71)
// ============================================================================

#[derive(Debug, Deserialize)]
struct RotateBotTokenResponseWire {
    bot_user_id: i64,
    #[serde(default)]
    username: String,
    #[serde(default)]
    bot_token: Option<String>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    rotated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RotateBotTokenResponseWire")]
pub struct RotateBotTokenResponse {
    pub bot_user_id: i64,
    #[serde(default)]
    pub username: String,
    pub bot_token: String,
    #[serde(default)]
    pub rotated_at_ms: i64,
}

impl From<RotateBotTokenResponseWire> for RotateBotTokenResponse {
    fn from(w: RotateBotTokenResponseWire) -> Self {
        Self {
            bot_user_id: w.bot_user_id,
            username: w.username,
            bot_token: w.bot_token.or(w.token).unwrap_or_default(),
            rotated_at_ms: w.rotated_at_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotLocalizedInfoDto {
    pub bot_user_id: i64,
    #[serde(default)]
    pub language_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_description: Option<String>,
    #[serde(default)]
    pub commands: Vec<BotCommandSpec>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateBotLocalizedInfoRequest {
    pub language_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands: Option<Vec<BotCommandSpec>>,
}

#[derive(Debug, Deserialize)]
struct BotMediaPreviewDtoWire {
    preview_id: String,
    bot_user_id: i64,
    #[serde(default)]
    language_code: String,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    file_id: String,
    #[serde(default)]
    caption: Option<String>,
    #[serde(default)]
    is_story: bool,
    #[serde(default)]
    sort_order: i32,
    #[serde(default)]
    created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "BotMediaPreviewDtoWire")]
pub struct BotMediaPreviewDto {
    pub preview_id: String,
    pub bot_user_id: i64,
    #[serde(default)]
    pub language_code: String,
    pub media_type: String,
    pub file_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(default)]
    pub is_story: bool,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default)]
    pub created_at_ms: i64,
}

impl From<BotMediaPreviewDtoWire> for BotMediaPreviewDto {
    fn from(w: BotMediaPreviewDtoWire) -> Self {
        Self {
            preview_id: w.preview_id,
            bot_user_id: w.bot_user_id,
            language_code: w.language_code,
            media_type: w.media_type.or(w.kind).unwrap_or_default(),
            file_id: w.file_id,
            caption: w.caption,
            is_story: w.is_story,
            sort_order: w.sort_order,
            created_at_ms: w.created_at_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AddBotMediaPreviewRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_code: Option<String>,
    pub media_type: String,
    pub file_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_story: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TransferBotOwnershipRequest {
    pub new_owner_user_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TransferBotOwnershipResponseWire {
    #[serde(default)]
    success: Option<bool>,
    #[serde(default)]
    ok: Option<bool>,
    bot_user_id: i64,
    #[serde(default)]
    previous_owner_id: u64,
    #[serde(default)]
    new_owner_id: Option<u64>,
    #[serde(default)]
    new_owner_user_id: Option<u64>,
    #[serde(default)]
    owner_user_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "TransferBotOwnershipResponseWire")]
pub struct TransferBotOwnershipResponse {
    pub success: bool,
    pub bot_user_id: i64,
    #[serde(default)]
    pub previous_owner_id: u64,
    pub new_owner_id: u64,
}

impl From<TransferBotOwnershipResponseWire> for TransferBotOwnershipResponse {
    fn from(w: TransferBotOwnershipResponseWire) -> Self {
        Self {
            success: w.success.or(w.ok).unwrap_or(true),
            bot_user_id: w.bot_user_id,
            previous_owner_id: w.previous_owner_id,
            new_owner_id: w
                .new_owner_id
                .or(w.new_owner_user_id)
                .or(w.owner_user_id)
                .unwrap_or(0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotPrivacyModeResponse {
    #[serde(default = "default_true", alias = "ok")]
    pub success: bool,
    pub bot_user_id: i64,
    pub can_read_all_group_messages: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InlineBotQueryRequest {
    pub bot_username: String,
    #[serde(default)]
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct InlineBotResultItemDto {
    pub id: String,
    #[serde(rename = "type", default)]
    pub result_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_message_content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_markup: Option<Value>,
    #[serde(flatten, default, skip_serializing_if = "Map::is_empty")]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
struct InlineBotQueryResponseDtoWire {
    #[serde(default)]
    query_id: String,
    #[serde(default)]
    bot_username: String,
    #[serde(default)]
    query: String,
    #[serde(default)]
    next_offset: Option<String>,
    #[serde(default)]
    cache_time: Option<u32>,
    #[serde(default)]
    is_personal: bool,
    #[serde(default)]
    switch_pm_text: Option<String>,
    #[serde(default)]
    switch_pm_parameter: Option<String>,
    #[serde(default)]
    button: Option<Value>,
    #[serde(default)]
    results: Option<Vec<InlineBotResultItemDto>>,
    #[serde(default)]
    items: Option<Vec<InlineBotResultItemDto>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "InlineBotQueryResponseDtoWire")]
pub struct InlineBotQueryResponseDto {
    #[serde(default)]
    pub query_id: String,
    #[serde(default)]
    pub bot_username: String,
    #[serde(default)]
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_time: Option<u32>,
    #[serde(default)]
    pub is_personal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_pm_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_pm_parameter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button: Option<Value>,
    #[serde(default)]
    pub results: Vec<InlineBotResultItemDto>,
}

impl From<InlineBotQueryResponseDtoWire> for InlineBotQueryResponseDto {
    fn from(w: InlineBotQueryResponseDtoWire) -> Self {
        Self {
            query_id: w.query_id,
            bot_username: w.bot_username,
            query: w.query,
            next_offset: w.next_offset,
            cache_time: w.cache_time,
            is_personal: w.is_personal,
            switch_pm_text: w.switch_pm_text,
            switch_pm_parameter: w.switch_pm_parameter,
            button: w.button,
            results: w.results.or(w.items).unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChosenInlineResultReportRequest {
    pub bot_username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_id: Option<String>,
    pub result_id: String,
    #[serde(default)]
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChosenInlineResultAckResponse {
    #[serde(default = "default_true", alias = "ok")]
    pub success: bool,
    #[serde(default)]
    pub bot_user_id: i64,
    #[serde(default)]
    pub result_id: String,
}

// ============================================================================
// I. Additive Wire Outcome DTOs (M4: Invite 202 Pending Approval & Peer Resolve)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum JoinInviteOutcomeDto {
    Joined(gpui_telegram_proto::contracts::ChatDetailDto),
    PendingApproval {
        chat_id: i64,
        invite_id: Option<String>,
        request_id: Option<i64>,
        status: String,
    },
}

impl JoinInviteOutcomeDto {
    /// Decodes a `POST /api/v1/invites/join` response handling both `200 OK`
    /// (`ChatDetailDto`) and `202 Accepted` (`PendingApproval`).
    pub fn from_status_and_body(status_code: u16, body: &str) -> Result<Self, serde_json::Error> {
        let val: Value = serde_json::from_str(body)?;
        Self::from_status_and_value(status_code, val)
    }

    pub fn from_status_and_value(status_code: u16, val: Value) -> Result<Self, serde_json::Error> {
        let is_pending = status_code == 202
            || val.get("pending").and_then(Value::as_bool) == Some(true)
            || val.get("joined").and_then(Value::as_bool) == Some(false)
            || val
                .get("status")
                .and_then(Value::as_str)
                .map(|s| s.eq_ignore_ascii_case("pending"))
                .unwrap_or(false);
        if is_pending {
            let chat_id = val
                .get("chat_id")
                .and_then(Value::as_i64)
                .unwrap_or_default();
            let invite_id = val.get("invite_id").and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            });
            let request_id = val.get("request_id").and_then(Value::as_i64);
            let status = val
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending")
                .to_string();
            return Ok(Self::PendingApproval {
                chat_id,
                invite_id,
                request_id,
                status,
            });
        }
        let detail: gpui_telegram_proto::contracts::ChatDetailDto = serde_json::from_value(val)?;
        Ok(Self::Joined(detail))
    }
}

impl<'de> Deserialize<'de> for JoinInviteOutcomeDto {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let val = Value::deserialize(deserializer)?;
        Self::from_status_and_value(200, val).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ResolvedPeerDto {
    User(gpui_telegram_proto::contracts::UserProfileDto),
    Chat {
        chat_id: i64,
        title: String,
        username: Option<String>,
    },
    MiniApp {
        mini_app: Value,
        bot: Option<Value>,
    },
}

impl<'de> Deserialize<'de> for ResolvedPeerDto {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let val = Value::deserialize(deserializer)?;
        let kind = val
            .get("kind")
            .and_then(Value::as_str)
            .map(|s| s.to_ascii_lowercase());
        match kind.as_deref() {
            Some("user") => {
                let inner = val.get("user").cloned().unwrap_or(val);
                let profile: gpui_telegram_proto::contracts::UserProfileDto =
                    serde_json::from_value(inner).map_err(serde::de::Error::custom)?;
                Ok(Self::User(profile))
            }
            Some("chat") => {
                let chat_id = val
                    .get("chat_id")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| serde::de::Error::missing_field("chat_id"))?;
                let title = val
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let username = val
                    .get("username")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string());
                Ok(Self::Chat {
                    chat_id,
                    title,
                    username,
                })
            }
            Some("mini_app") => {
                let mini_app = val.get("mini_app").cloned().unwrap_or(Value::Null);
                let bot = val.get("bot").cloned().filter(|v| !v.is_null());
                Ok(Self::MiniApp { mini_app, bot })
            }
            _ => {
                let profile: gpui_telegram_proto::contracts::UserProfileDto =
                    serde_json::from_value(val).map_err(serde::de::Error::custom)?;
                Ok(Self::User(profile))
            }
        }
    }
}

#[cfg(test)]
mod m4_additive_wire_tests {
    use super::*;
    use crate::net::HistoricalMessage;

    #[test]
    fn test_join_invite_outcome_deserializes_joined_and_pending_202() {
        let joined_json = serde_json::json!({
            "chat_id": 701,
            "title": "Rust Engineers",
            "kind": "supergroup",
            "chat_type": 2,
            "creator_id": 10,
            "username": "rust_eng",
            "about": "Systems chat",
            "is_group": true,
            "is_channel": false,
            "is_bot": false,
            "is_forum": true,
            "is_archived": false,
            "is_pinned": false,
            "is_muted": false,
            "pts": 12,
            "last_message_id": 44,
            "last_message_date_ms": 1730000000000i64,
            "unread_count": 0,
            "read_inbox_max_id": 44,
            "read_outbox_max_id": 44,
            "member_count": 25,
            "joined": true
        })
        .to_string();
        match JoinInviteOutcomeDto::from_status_and_body(200, &joined_json)
            .expect("200 joined should parse")
        {
            JoinInviteOutcomeDto::Joined(chat) => {
                assert_eq!(chat.chat_id, 701);
                assert_eq!(chat.title, "Rust Engineers");
                assert!(chat.is_forum);
            }
            other => panic!("expected Joined, got {other:?}"),
        }

        let pending_json = serde_json::json!({
            "chat_id": 702,
            "invite_id": "inv_req_99",
            "request_id": 5001,
            "status": "pending",
            "pending": true,
            "joined": false
        })
        .to_string();
        match JoinInviteOutcomeDto::from_status_and_body(202, &pending_json)
            .expect("202 pending should parse")
        {
            JoinInviteOutcomeDto::PendingApproval {
                chat_id,
                invite_id,
                request_id,
                status,
            } => {
                assert_eq!(chat_id, 702);
                assert_eq!(invite_id.as_deref(), Some("inv_req_99"));
                assert_eq!(request_id, Some(5001));
                assert_eq!(status, "pending");
            }
            other => panic!("expected PendingApproval, got {other:?}"),
        }
    }

    #[test]
    fn test_resolve_peer_typed_deserializes_user_chat_and_mini_app() {
        let user_json = serde_json::json!({
            "kind": "user",
            "user": {
                "user_id": 88,
                "username": "alice_dev",
                "first_name": "Alice",
                "last_name": "Dev",
                "phone": null,
                "bio": "Hello",
                "is_bot": false
            }
        })
        .to_string();
        match serde_json::from_str::<ResolvedPeerDto>(&user_json).expect("user peer") {
            ResolvedPeerDto::User(u) => {
                assert_eq!(u.user_id, 88);
                assert_eq!(u.username.as_deref(), Some("alice_dev"));
                assert_eq!(u.first_name, "Alice");
            }
            other => panic!("expected User, got {other:?}"),
        }

        let chat_json = serde_json::json!({
            "kind": "chat",
            "chat_id": 9901,
            "title": "Announcements",
            "username": "announcements"
        })
        .to_string();
        match serde_json::from_str::<ResolvedPeerDto>(&chat_json).expect("chat peer") {
            ResolvedPeerDto::Chat {
                chat_id,
                title,
                username,
            } => {
                assert_eq!(chat_id, 9901);
                assert_eq!(title, "Announcements");
                assert_eq!(username.as_deref(), Some("announcements"));
            }
            other => panic!("expected Chat, got {other:?}"),
        }

        let miniapp_json = serde_json::json!({
            "kind": "mini_app",
            "mini_app": { "short_name": "shop", "title": "Shop" },
            "bot": { "bot_user_id": 77, "username": "shopbot" }
        })
        .to_string();
        match serde_json::from_str::<ResolvedPeerDto>(&miniapp_json).expect("mini_app peer") {
            ResolvedPeerDto::MiniApp { mini_app, bot } => {
                assert_eq!(mini_app["short_name"], "shop");
                assert!(bot.is_some());
            }
            other => panic!("expected MiniApp, got {other:?}"),
        }
    }

    #[test]
    fn test_historical_message_deserializes_discussion_comments_fields() {
        let json = serde_json::json!({
            "message_id": 1001,
            "sender_id": 10,
            "text": "Release v2.0",
            "discussion_chat_id": 5002,
            "comments_count": 14,
            "post_author": "Editorial"
        });
        let hm: HistoricalMessage = serde_json::from_value(json).expect("historical msg");
        assert_eq!(hm.discussion_chat_id, Some(5002));
        assert_eq!(hm.comments_count, Some(14));
        assert_eq!(hm.post_author.as_deref(), Some("Editorial"));
    }
}

