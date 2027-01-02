use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;
use thiserror::Error;
use tokio::runtime::{Handle, Runtime};

pub(crate) fn ensure_runtime_handle(explicit: Option<Handle>) -> Handle {
    if let Some(h) = explicit {
        return h;
    }
    if let Ok(h) = Handle::try_current() {
        return h;
    }
    static FALLBACK_RT: OnceLock<Runtime> = OnceLock::new();
    FALLBACK_RT
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("gpui-tokio-fallback")
                .enable_all()
                .build()
                .expect("Failed to initialize fallback Tokio runtime")
        })
        .handle()
        .clone()
}

#[derive(Error, Debug)]
pub enum HttpClientError {
    #[error("Network connection error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("API error ({status}): {message}")]
    Api { status: u16, message: String },
    #[error("Unauthorized: {0}")]
    Unauthorized(String),
    #[error("Conflict (409): {0}")]
    Conflict(String),
    #[error("Proxy error: {0}")]
    Proxy(String),
    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

impl From<HttpClientError> for fabushi_core::error::TelegramError {
    fn from(err: HttpClientError) -> Self {
        use fabushi_core::error::TelegramError;
        match err {
            HttpClientError::Unauthorized(msg) => TelegramError::Auth(msg),
            HttpClientError::Conflict(msg) => TelegramError::Validation(msg),
            HttpClientError::Proxy(msg) => TelegramError::Network(format!("Proxy error: {msg}")),
            HttpClientError::Serialization(e) => TelegramError::Serialization(e.to_string()),
            HttpClientError::Network(e) => TelegramError::Network(e.to_string()),
            HttpClientError::Api { status, message } => match status {
                401 => TelegramError::Auth(message),
                403 => TelegramError::PermissionDenied(message),
                404 => TelegramError::NotFound(message),
                400 | 422 => TelegramError::Validation(message),
                _ => TelegramError::Network(format!("HTTP {}: {}", status, message)),
            },
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServerStatusResponse {
    pub server: String,
    pub status: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_api_base: Option<String>,
    #[serde(default)]
    pub turn_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_upload_bytes: Option<u64>,
    #[serde(default)]
    pub auth_methods: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// Standardized User Data Transfer Object across auth and profile responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDto {
    pub user_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    pub first_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo_url: Option<String>,
}

/// Response returned by POST /api/v1/auth/alipay/start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlipayStartResponse {
    pub attempt_id: String,
    #[serde(alias = "auth_url")]
    pub login_url: String,
    pub expires_at_ms: i64,
}

impl AlipayStartResponse {
    pub fn auth_url(&self) -> &str {
        &self.login_url
    }
}

/// Response returned by GET /api/v1/auth/alipay/poll/{attempt_id}.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlipayPollResponse {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<UserDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<AuthResponse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl AlipayPollResponse {
    pub fn is_completed(&self) -> bool {
        self.status == "complete" || self.status == "completed"
    }

    pub fn is_pending(&self) -> bool {
        self.status == "pending"
    }

    pub fn is_expired(&self) -> bool {
        self.status == "expired"
    }

    pub fn is_failed(&self) -> bool {
        self.status == "failed"
    }

    pub fn is_cancelled(&self) -> bool {
        self.status == "cancelled" || self.status == "canceled"
    }

    pub fn is_terminal_failure(&self) -> bool {
        self.is_expired() || self.is_failed() || self.is_cancelled()
    }
}

/// Request sent to POST /api/v1/auth/alipay/simulate-scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlipaySimulateScanRequest {
    pub attempt_id: String,
}

/// Request sent to POST /api/v1/auth/email/send-code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailSendCodeRequest {
    pub email: String,
}

fn default_cooldown_seconds() -> u32 {
    60
}

fn default_expires_in_seconds() -> u32 {
    600
}

/// Response returned by POST /api/v1/auth/email/send-code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailSendCodeResponse {
    #[serde(default, alias = "ok")]
    pub sent: bool,
    #[serde(default = "default_cooldown_seconds")]
    pub cooldown_seconds: u32,
    #[serde(default = "default_expires_in_seconds")]
    pub expires_in_seconds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_code: Option<String>,
}

/// Request sent to POST /api/v1/auth/email/register.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailRegisterRequest {
    pub email: String,
    pub code: String,
    pub username: String,
    pub password: String,
    pub first_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    pub password: String,
    pub first_name: String,
    pub device_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    pub device_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthResponse {
    pub user_id: u64,
    pub username: String,
    pub session_id: String,
    pub token: String,
    pub first_name: Option<String>,
    pub created_at: Option<String>,
    pub expires_at: Option<String>,
}

impl From<fabushi_proto::contracts::AuthResponse> for AuthResponse {
    fn from(p: fabushi_proto::contracts::AuthResponse) -> Self {
        Self {
            user_id: p.user_id,
            username: p.username,
            session_id: p.session_id,
            token: p.token,
            first_name: p.first_name,
            created_at: p.created_at,
            expires_at: p.expires_at,
        }
    }
}

/// Information returned when an authentication step requires a 2FA cloud password challenge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwoFactorChallengeInfo {
    pub challenge_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<u64>,
}

/// Outcome of an authentication step that may either succeed immediately or require 2FA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthStepOutcome {
    Authenticated(AuthResponse),
    TwoFactorRequired(TwoFactorChallengeInfo),
}

pub(crate) fn decode_auth_or_2fa_response(
    status: StatusCode,
    body: String,
) -> Result<AuthStepOutcome, HttpClientError> {
    if !status.is_success() {
        return Err(crate::net::http_helpers::extract_api_error(status, &body));
    }
    let val: serde_json::Value = serde_json::from_str(&body)?;
    if val
        .get("requires_2fa")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        let challenge_token = val
            .get("challenge_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if challenge_token.is_empty() {
            return Err(HttpClientError::Api {
                status: status.as_u16(),
                message: "Server requested 2FA without a challenge_token".to_string(),
            });
        }
        let hint = val
            .get("hint")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let user_id = val.get("user_id").and_then(|v| v.as_u64());
        return Ok(AuthStepOutcome::TwoFactorRequired(TwoFactorChallengeInfo {
            challenge_token,
            hint,
            user_id,
        }));
    }
    let proto: fabushi_proto::contracts::AuthResponse = serde_json::from_value(val)?;
    Ok(AuthStepOutcome::Authenticated(AuthResponse::from(proto)))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserMeResponse {
    pub user_id: u64,
    pub username: Option<String>,
    pub first_name: Option<String>,
    pub session_id: String,
    pub device_name: Option<String>,
    pub account_generation: Option<u64>,
    pub created_at: Option<String>,
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRunRequest {
    pub prompt: String,
    pub session_id: String,
    pub model_id: Option<String>,
    pub thinking_budget_tokens: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRunResponse {
    pub run_id: Option<String>,
    pub session_id: String,
    pub user_id: Option<u64>,
    pub status: String,
    pub prompt: String,
    pub response: String,
    #[serde(default)]
    pub outputs: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendMessageHttpRequest {
    pub chat_id: u64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendMessageHttpResponse {
    pub message_id: u64,
    #[serde(default)]
    pub pts: u64,
    #[serde(default)]
    pub sender_id: Option<u64>,
    #[serde(default)]
    pub chat_id: Option<serde_json::Value>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_flexible_date")]
    pub date: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSummary {
    pub chat_id: u64,
    pub title: String,
    #[serde(default)]
    pub chat_type: u8,
    #[serde(default)]
    pub unread_count: u32,
    #[serde(default)]
    pub last_message: Option<String>,
    #[serde(default)]
    pub is_group: Option<bool>,
    #[serde(default)]
    pub is_bot: Option<bool>,
    #[serde(default)]
    pub avatar_color: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_flexible_date")]
    pub updated_at: Option<i64>,
}

pub type AlipayUserDto = UserDto;
pub type SendMessageResponse = SendMessageHttpResponse;
pub type HistoricalMessageItem = HistoricalMessage;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateChatPayload {
    pub title: String,
    #[serde(default)]
    pub chat_type: u8,
    #[serde(default)]
    pub member_ids: Vec<u64>,
    #[serde(default)]
    pub member_usernames: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_user_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_nonce: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddContactHttpRequest {
    pub first_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_system_prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddContactHttpResponse {
    pub user_id: u64,
    pub chat_id: u64,
    pub title: String,
    pub username: String,
    pub is_bot: bool,
    #[serde(default)]
    pub avatar_color: Option<u32>,
    #[serde(default)]
    pub avatar_shape: Option<String>,
    #[serde(default)]
    pub avatar_color_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResultItemDto {
    #[serde(default, alias = "id")]
    pub chat_id: u64,
    #[serde(default)]
    pub message_id: u64,
    #[serde(default, alias = "peer_name")]
    pub title: String,
    #[serde(
        default,
        alias = "text",
        alias = "subtitle",
        alias = "preview",
        alias = "description"
    )]
    pub snippet: String,
    #[serde(default)]
    pub category: String,
    #[serde(
        default,
        alias = "timestamp",
        alias = "date_ms",
        deserialize_with = "deserialize_flexible_date"
    )]
    pub date: Option<i64>,
    #[serde(default)]
    pub avatar_color: Option<u32>,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub bot_user_id: Option<i64>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub bot_username: Option<String>,
    #[serde(default)]
    pub short_name: Option<String>,
    #[serde(default)]
    pub web_url: Option<String>,
    #[serde(default)]
    pub icon_emoji: Option<String>,
    #[serde(default)]
    pub is_installed: Option<bool>,
    #[serde(default)]
    pub install_count: Option<i64>,
}

/// Percent-encodes a query component strictly according to RFC 3986 unreserved characters (`A-Z`, `a-z`, `0-9`, `-`, `_`, `.`, `~`).
pub fn percent_encode_rfc3986(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{:02X}", byte));
            }
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ChatsListResponse {
    Wrapped {
        chats: Vec<ChatSummary>,
        total: Option<usize>,
    },
    List(Vec<ChatSummary>),
}

impl ChatsListResponse {
}

fn deserialize_flexible_date<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Number(n)) => Ok(n.as_i64()),
        Some(serde_json::Value::String(s)) => {
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&s) {
                Ok(Some(dt.timestamp_millis()))
            } else {
                Ok(s.parse::<i64>().ok())
            }
        }
        _ => Ok(None),
    }
}

fn deserialize_flexible_reply_to<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Number(n)) => Ok(n.as_u64()),
        Some(serde_json::Value::Object(map)) => Ok(map
            .get("reply_to_msg_id")
            .or_else(|| map.get("message_id"))
            .and_then(|v| v.as_u64())),
        _ => Ok(None),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoricalReplyToInfo {
    #[serde(default)]
    pub reply_to_msg_id: Option<u64>,
    #[serde(default)]
    pub message_id: Option<u64>,
    #[serde(default)]
    pub reply_to_peer_id: Option<serde_json::Value>,
    #[serde(default)]
    pub quote_text: Option<String>,
    #[serde(default)]
    pub snippet: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub sender_id: Option<u64>,
    #[serde(default)]
    pub sender_name: Option<String>,
}

impl HistoricalReplyToInfo {
    pub fn resolved_message_id(&self) -> Option<u64> {
        self.reply_to_msg_id.or(self.message_id)
    }

    pub fn resolved_snippet(&self) -> Option<&str> {
        self.quote_text
            .as_deref()
            .or(self.snippet.as_deref())
            .or(self.text.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoricalReaction {
    pub emoji: String,
    #[serde(default)]
    pub count: u32,
    #[serde(default, alias = "is_chosen_by_me", alias = "user_reacted")]
    pub chosen: bool,
    #[serde(default)]
    pub user_ids: Vec<u64>,
}

fn is_false_flag(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Deserialize)]
struct HistoricalMessageWire {
    message_id: u64,
    #[serde(default)]
    sender_id: u64,
    #[serde(default)]
    text: String,
    #[serde(default)]
    content: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "deserialize_flexible_date")]
    date: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_flexible_reply_to")]
    reply_to: Option<u64>,
    #[serde(default)]
    is_outgoing: Option<bool>,
    #[serde(default)]
    reply_to_info: Option<HistoricalReplyToInfo>,
    #[serde(default)]
    reactions: Option<Vec<HistoricalReaction>>,
    #[serde(default)]
    ttl_seconds: Option<u32>,
    #[serde(default)]
    expires_at_ms: Option<i64>,
    #[serde(default)]
    send_as_peer_id: Option<u64>,
    #[serde(default)]
    grouped_id: Option<i64>,
    #[serde(default)]
    media_spoiler: bool,
    #[serde(default)]
    invert_caption: bool,
    #[serde(default)]
    reply_markup: Option<fabushi_proto::message::ReplyMarkup>,
    #[serde(default)]
    inline_keyboard: Option<Vec<Vec<fabushi_proto::message::InlineKeyboardButton>>>,
    #[serde(default)]
    entities: Vec<fabushi_proto::message::MessageEntity>,
    #[serde(default)]
    topic_id: Option<i64>,
    #[serde(default)]
    edit_date_ms: Option<i64>,
    #[serde(default)]
    forward_from_chat_id: Option<i64>,
    #[serde(default)]
    forward_from_msg_id: Option<i64>,
    #[serde(default)]
    via_bot_id: Option<i64>,
    #[serde(default)]
    views: Option<u64>,
    #[serde(default)]
    post_author: Option<String>,
    #[serde(default)]
    discussion_chat_id: Option<i64>,
    #[serde(default)]
    comments_count: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(from = "HistoricalMessageWire")]
pub struct HistoricalMessage {
    pub message_id: u64,
    #[serde(default)]
    pub sender_id: u64,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<serde_json::Value>,
    pub date: Option<i64>,
    pub reply_to: Option<u64>,
    #[serde(default)]
    pub is_outgoing: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_info: Option<HistoricalReplyToInfo>,
    #[serde(default)]
    pub reactions: Vec<HistoricalReaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_as_peer_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grouped_id: Option<i64>,
    #[serde(default, skip_serializing_if = "is_false_flag")]
    pub media_spoiler: bool,
    #[serde(default, skip_serializing_if = "is_false_flag")]
    pub invert_caption: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_markup: Option<fabushi_proto::message::ReplyMarkup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_keyboard: Option<Vec<Vec<fabushi_proto::message::InlineKeyboardButton>>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<fabushi_proto::message::MessageEntity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit_date_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_from_chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_from_msg_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub views: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discussion_chat_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments_count: Option<u32>,
    #[serde(skip)]
    pub reactions_authoritative: bool,
}

impl HistoricalMessage {
    pub fn has_authoritative_reactions(&self) -> bool {
        self.reactions_authoritative || !self.reactions.is_empty()
    }
}

impl From<HistoricalMessageWire> for HistoricalMessage {
    fn from(wire: HistoricalMessageWire) -> Self {
        let (reactions, reactions_authoritative) = match wire.reactions {
            Some(rx) => (rx, true),
            None => (Vec::new(), false),
        };
        Self {
            message_id: wire.message_id,
            sender_id: wire.sender_id,
            text: wire.text,
            content: wire.content,
            date: wire.date,
            reply_to: wire.reply_to,
            is_outgoing: wire.is_outgoing,
            reply_to_info: wire.reply_to_info,
            reactions,
            ttl_seconds: wire.ttl_seconds,
            expires_at_ms: wire.expires_at_ms,
            send_as_peer_id: wire.send_as_peer_id,
            grouped_id: wire.grouped_id,
            media_spoiler: wire.media_spoiler,
            invert_caption: wire.invert_caption,
            reply_markup: wire.reply_markup,
            inline_keyboard: wire.inline_keyboard,
            entities: wire.entities,
            topic_id: wire.topic_id,
            edit_date_ms: wire.edit_date_ms,
            forward_from_chat_id: wire.forward_from_chat_id,
            forward_from_msg_id: wire.forward_from_msg_id,
            via_bot_id: wire.via_bot_id,
            views: wire.views,
            post_author: wire.post_author,
            discussion_chat_id: wire.discussion_chat_id,
            comments_count: wire.comments_count,
            reactions_authoritative,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MessagesHistoryResponse {
    Wrapped {
        messages: Vec<HistoricalMessage>,
        has_more: Option<bool>,
        current_pts: Option<u64>,
    },
    List(Vec<HistoricalMessage>),
}

impl MessagesHistoryResponse {
    pub fn into_messages(self) -> Vec<HistoricalMessage> {
        let list = match self {
            MessagesHistoryResponse::Wrapped { messages, .. } => messages,
            MessagesHistoryResponse::List(messages) => messages,
        };
        list.into_iter()
            .map(|mut m| {
                if m.text.is_empty() {
                    if let Some(c) = &m.content {
                        let extracted = c
                            .get("text")
                            .or_else(|| c.get("caption"))
                            .or_else(|| {
                                c.get("data")
                                    .and_then(|d| d.get("text").or_else(|| d.get("caption")))
                            })
                            .and_then(|v| v.as_str());
                        if let Some(t) = extracted {
                            m.text = t.to_string();
                        }
                    }
                }
                m
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
struct FabushiCompletedIdentity {
    alipay_uid: String,
    nickname: String,
    access_token: Option<String>,
    user_id: Option<u64>,
}

fn build_fallback_poll_response(
    attempt_id: &str,
    identity: &FabushiCompletedIdentity,
) -> AlipayPollResponse {
    let uid = identity.user_id.unwrap_or(100003);
    let uname_suffix: String = identity
        .alipay_uid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let username = if uname_suffix.is_empty() {
        "alipay_user".to_string()
    } else {
        format!("alipay_{}", uname_suffix.to_lowercase())
    };
    let token = identity
        .access_token
        .clone()
        .unwrap_or_else(|| format!("sess_token_alipay_{}", attempt_id));
    let session = AuthResponse {
        user_id: uid,
        username: username.clone(),
        session_id: format!("sess_alipay_{}", attempt_id),
        token: token.clone(),
        first_name: Some(identity.nickname.clone()),
        created_at: None,
        expires_at: None,
    };
    let user = UserDto {
        user_id: uid,
        username: Some(username.clone()),
        first_name: identity.nickname.clone(),
        last_name: None,
        phone: None,
        photo_url: None,
    };
    AlipayPollResponse {
        status: "completed".to_string(),
        token: Some(token),
        user: Some(user),
        session: Some(session),
        user_id: Some(uid),
        username: Some(username),
        message: None,
        error: None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpdateProfileRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_photo_file_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateAlipayOrderResponse {
    pub success: bool,
    #[serde(alias = "orderId")]
    pub order_id: String,
    pub amount: String,
    pub plan: String,
    #[serde(alias = "productType")]
    pub product_type: Option<String>,
    #[serde(alias = "orderString")]
    pub order_string: Option<String>,
    #[serde(alias = "paymentUrl")]
    pub payment_url: Option<String>,
    #[serde(default)]
    pub sign: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryAlipayOrderResponse {
    pub success: bool,
    #[serde(alias = "orderId")]
    pub order_id: String,
    pub plan: String,
    pub amount: String,
    pub status: String,
    #[serde(alias = "createdAt")]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UseRedeemCodeResponse {
    pub success: bool,
    pub plan: String,
    pub duration_days: u32,
    pub expires_at: i64,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckMembershipResponse {
    pub success: bool,
    pub is_premium: bool,
    pub plan: String,
    pub days_left: u32,
    pub expires_at_ms: Option<i64>,
    pub username: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatDetails {
    pub chat_id: i64,
    pub title: String,
    #[serde(default)]
    pub about: Option<String>,
    pub chat_type: u8,
    pub creator_id: u64,
    pub is_forum: bool,
    #[serde(default)]
    pub photo_file_id: Option<String>,
    #[serde(default)]
    pub members_count: usize,
    #[serde(default)]
    pub pts: u64,
    #[serde(default)]
    pub slowmode_seconds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_chat_id: Option<i64>,
    #[serde(default)]
    pub no_forwards: bool,
    #[serde(default)]
    pub default_banned_rights: u32,
    #[serde(default)]
    pub join_to_send: bool,
    #[serde(default)]
    pub join_by_request: bool,
    #[serde(default)]
    pub boost_level: u32,
    #[serde(default)]
    pub boost_count: u32,
    #[serde(default)]
    pub marked_unread: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatMemberItem {
    pub user_id: u64,
    pub role: String,
    #[serde(default)]
    pub admin_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_title: Option<String>,
    #[serde(default)]
    pub admin_rights: u32,
    #[serde(default)]
    pub banned_rights: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_date_ms: Option<i64>,
    #[serde(default)]
    pub permissions_bitmask: u32,
    #[serde(default)]
    pub joined_at_ms: i64,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub first_name: Option<String>,
    #[serde(default)]
    pub last_name: Option<String>,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub avatar_shape: Option<String>,
    #[serde(default)]
    pub avatar_color: Option<String>,
    #[serde(default)]
    pub profile_photo_file_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForumTopicItem {
    pub topic_id: i64,
    pub title: String,
    #[serde(default)]
    pub icon_color: u32,
    #[serde(default)]
    pub icon_emoji_id: Option<u64>,
    #[serde(default)]
    pub creator_id: u64,
    #[serde(default)]
    pub is_pinned: bool,
    #[serde(default)]
    pub is_closed: bool,
    #[serde(default)]
    pub is_hidden: bool,
    #[serde(default)]
    pub unread_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateChatResponse {
    #[serde(alias = "id")]
    pub chat_id: i64,
    pub title: String,
    pub creator_id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncDifferenceResponse {
    pub chat_id: i64,
    #[serde(alias = "pts")]
    pub new_pts: u64,
    pub has_more: bool,
    pub messages: Vec<fabushi_proto::message::MessageItem>,
    #[serde(default)]
    pub other_updates: Vec<fabushi_proto::sync::UpdateEvent>,
    #[serde(default)]
    pub snapshot_required: bool,
}

static DEVICE_ID_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn generate_default_device_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    let seq = DEVICE_ID_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("dev-{:x}-{:x}-{:x}", nanos, std::process::id(), seq)
}

#[derive(Clone)]
pub(crate) struct DeviceHttpClient {
    inner: std::sync::Arc<parking_lot::RwLock<Client>>,
    device_id: std::sync::Arc<parking_lot::RwLock<String>>,
}

impl DeviceHttpClient {
    pub(crate) fn new(
        inner: Client,
        device_id: std::sync::Arc<parking_lot::RwLock<String>>,
    ) -> Self {
        Self {
            inner: std::sync::Arc::new(parking_lot::RwLock::new(inner)),
            device_id,
        }
    }

    pub(crate) fn replace_client(&self, next: Client) {
        *self.inner.write() = next;
    }

    pub(crate) fn request<U: reqwest::IntoUrl>(
        &self,
        method: reqwest::Method,
        url: U,
    ) -> reqwest::RequestBuilder {
        let did = self.device_id.read().clone();
        let client = self.inner.read().clone();
        client.request(method, url).header("X-Device-Id", did)
    }

    pub(crate) fn get<U: reqwest::IntoUrl>(&self, url: U) -> reqwest::RequestBuilder {
        self.request(reqwest::Method::GET, url)
    }

    pub(crate) fn post<U: reqwest::IntoUrl>(&self, url: U) -> reqwest::RequestBuilder {
        self.request(reqwest::Method::POST, url)
    }

    pub(crate) fn put<U: reqwest::IntoUrl>(&self, url: U) -> reqwest::RequestBuilder {
        self.request(reqwest::Method::PUT, url)
    }

    pub(crate) fn delete<U: reqwest::IntoUrl>(&self, url: U) -> reqwest::RequestBuilder {
        self.request(reqwest::Method::DELETE, url)
    }
}

fn build_reqwest_client(
    timeout: Duration,
    proxy: Option<&crate::net::proxy::ClientProxyConfig>,
) -> Result<Client, HttpClientError> {
    let mut builder = Client::builder().timeout(timeout);
    match proxy {
        Some(cfg) if cfg.is_direct() => {
            builder = builder.no_proxy();
        }
        Some(cfg) => {
            if let Some(p) = cfg.to_reqwest_proxy()? {
                builder = builder.no_proxy().proxy(p);
            } else {
                builder = builder.no_proxy();
            }
        }
        None => {
            // Default layer: honor standard HTTPS_PROXY / HTTP_PROXY / ALL_PROXY / NO_PROXY
            // environment variables and OS system proxy settings.
        }
    }
    if let Some(ca_path) = crate::net::proxy::resolve_custom_ca_cert_path() {
        if let Ok(pem_bytes) = std::fs::read(&ca_path) {
            if let Ok(certs) = reqwest::Certificate::from_pem_bundle(&pem_bytes) {
                for cert in certs {
                    builder = builder.add_root_certificate(cert);
                }
            } else if let Ok(cert) = reqwest::Certificate::from_pem(&pem_bytes) {
                builder = builder.add_root_certificate(cert);
            }
        }
    }
    builder
        .build()
        .map_err(|e| HttpClientError::Proxy(format!("Failed to build HTTP client: {e}")))
}

#[derive(Clone)]
pub struct HttpClient {
    pub base_url: String,
    pub(crate) client: DeviceHttpClient,
    device_id: std::sync::Arc<parking_lot::RwLock<String>>,
    timeout: Duration,
    base_proxy: std::sync::Arc<parking_lot::RwLock<Option<crate::net::proxy::ClientProxyConfig>>>,
    effective_proxy:
        std::sync::Arc<parking_lot::RwLock<Option<crate::net::proxy::ClientProxyConfig>>>,
    proxy_error: std::sync::Arc<parking_lot::RwLock<Option<String>>>,
    egress_guard: std::sync::Arc<crate::net::egress_guard::EgressGuardRuntime>,
    runtime_handle: Handle,
    fabushi_alipay_states:
        std::sync::Arc<parking_lot::Mutex<std::collections::HashMap<String, String>>>,
    fabushi_completed_identities: std::sync::Arc<
        parking_lot::Mutex<std::collections::HashMap<String, FabushiCompletedIdentity>>,
    >,
}

impl HttpClient {
    pub fn new(base_url: String) -> Self {
        Self::new_with_timeout(base_url, Duration::from_secs(15))
    }

    pub fn new_with_timeout(base_url: String, timeout: Duration) -> Self {
        Self::new_with_runtime(base_url, timeout, None)
    }

    pub fn new_with_runtime(
        base_url: String,
        timeout: Duration,
        runtime_handle: Option<Handle>,
    ) -> Self {
        Self::new_with_proxy(base_url, timeout, runtime_handle, None)
    }

    pub fn new_with_proxy(
        base_url: String,
        timeout: Duration,
        runtime_handle: Option<Handle>,
        proxy: Option<crate::net::proxy::ClientProxyConfig>,
    ) -> Self {
        Self::new_with_egress(
            base_url,
            timeout,
            runtime_handle,
            proxy,
            None,
            None,
            crate::net::egress_guard::EgressGuardConfig::default(),
        )
    }

    pub fn new_with_egress(
        base_url: String,
        timeout: Duration,
        runtime_handle: Option<Handle>,
        base_proxy: Option<crate::net::proxy::ClientProxyConfig>,
        residential_proxy: Option<crate::net::egress_guard::ResidentialProxyConfig>,
        residential_proxy_error: Option<String>,
        egress_guard_cfg: crate::net::egress_guard::EgressGuardConfig,
    ) -> Self {
        let handle = ensure_runtime_handle(runtime_handle);
        let _guard = handle.enter();
        let egress_guard = std::sync::Arc::new(crate::net::egress_guard::EgressGuardRuntime::new(
            egress_guard_cfg,
            residential_proxy.clone(),
        ));

        let build_dead_client = || {
            Client::builder()
                .timeout(timeout)
                .no_proxy()
                .build()
                .unwrap_or_else(|_| Client::new())
        };

        let (raw_client, effective_proxy, proxy_err) = if let Some(err_msg) = residential_proxy_error
        {
            let blackhole = crate::net::proxy::ClientProxyConfig::fail_closed_blackhole();
            crate::net::proxy::sync_runtime_browser_egress_proxy(Some(&blackhole));
            (build_dead_client(), Some(blackhole), Some(err_msg))
        } else {
            let has_residential = residential_proxy.is_some();
            match egress_guard.rebuild_bridge(&handle, residential_proxy, base_proxy.as_ref()) {
                Ok(resolved_proxy) => {
                    let fallback_allowed = !has_residential
                        && resolved_proxy
                            .as_ref()
                            .is_some_and(|cfg| !cfg.is_direct() && cfg.fallback_to_direct);
                    match build_reqwest_client(timeout, resolved_proxy.as_ref()) {
                        Ok(c) => {
                            if let Some(ref cfg) = resolved_proxy {
                                crate::net::proxy::sync_runtime_browser_egress_proxy(Some(cfg));
                            }
                            (c, resolved_proxy, None)
                        }
                        Err(_) if fallback_allowed => {
                            let direct = crate::net::proxy::ClientProxyConfig::direct();
                            let c = build_reqwest_client(timeout, Some(&direct))
                                .unwrap_or_else(|_| Client::new());
                            (c, Some(direct), None)
                        }
                        Err(err) => {
                            let blackhole =
                                crate::net::proxy::ClientProxyConfig::fail_closed_blackhole();
                            if has_residential {
                                crate::net::proxy::sync_runtime_browser_egress_proxy(Some(
                                    &blackhole,
                                ));
                            }
                            (build_dead_client(), Some(blackhole), Some(err.to_string()))
                        }
                    }
                }
                Err(err) => {
                    let blackhole = crate::net::proxy::ClientProxyConfig::fail_closed_blackhole();
                    crate::net::proxy::sync_runtime_browser_egress_proxy(Some(&blackhole));
                    (build_dead_client(), Some(blackhole), Some(err.to_string()))
                }
            }
        };

        egress_guard.persist_state_best_effort(base_proxy.as_ref(), proxy_err.clone());

        let device_id = std::sync::Arc::new(parking_lot::RwLock::new(generate_default_device_id()));
        let client = DeviceHttpClient::new(raw_client, device_id.clone());

        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            client,
            device_id,
            timeout,
            base_proxy: std::sync::Arc::new(parking_lot::RwLock::new(base_proxy)),
            effective_proxy: std::sync::Arc::new(parking_lot::RwLock::new(effective_proxy)),
            proxy_error: std::sync::Arc::new(parking_lot::RwLock::new(proxy_err)),
            egress_guard,
            runtime_handle: handle,
            fabushi_alipay_states: std::sync::Arc::new(parking_lot::Mutex::new(
                std::collections::HashMap::new(),
            )),
            fabushi_completed_identities: std::sync::Arc::new(parking_lot::Mutex::new(
                std::collections::HashMap::new(),
            )),
        }
    }

    pub fn set_proxy(
        &self,
        proxy: Option<crate::net::proxy::ClientProxyConfig>,
    ) -> Result<(), HttpClientError> {
        let _guard = self.runtime_handle.enter();
        if self.egress_guard.residential_proxy().is_some() {
            // Keep base_proxy updated, while preserving sole-egress residential proxy precedence.
            if let Some(ref p) = proxy {
                p.validate()?;
            }
            *self.base_proxy.write() = proxy;
            self.egress_guard
                .persist_state_best_effort(self.base_proxy.read().as_ref(), self.proxy_error());
            return Ok(());
        }
        let next = build_reqwest_client(self.timeout, proxy.as_ref())?;
        self.client.replace_client(next);
        crate::net::proxy::sync_runtime_browser_egress_proxy(proxy.as_ref());
        *self.base_proxy.write() = proxy.clone();
        *self.effective_proxy.write() = proxy;
        *self.proxy_error.write() = None;
        self.egress_guard.invalidate_probe_cache();
        self.egress_guard
            .persist_state_best_effort(self.base_proxy.read().as_ref(), None);
        Ok(())
    }

    /// Configures or clears the sole-egress external residential proxy (`HTTP`/`SOCKS5`).
    /// When `Some`, traffic never falls back to `base_proxy` or direct even if validation fails.
    pub fn set_residential_proxy(
        &self,
        residential_proxy: Option<crate::net::egress_guard::ResidentialProxyConfig>,
    ) -> Result<(), HttpClientError> {
        let _guard = self.runtime_handle.enter();
        let base_snapshot = self.base_proxy.read().clone();
        let is_some = residential_proxy.is_some();
        match self.egress_guard.rebuild_bridge(
            &self.runtime_handle,
            residential_proxy,
            base_snapshot.as_ref(),
        ) {
            Ok(resolved) => match build_reqwest_client(self.timeout, resolved.as_ref()) {
                Ok(next) => {
                    self.client.replace_client(next);
                    crate::net::proxy::sync_runtime_browser_egress_proxy(resolved.as_ref());
                    *self.effective_proxy.write() = resolved;
                    *self.proxy_error.write() = None;
                    self.egress_guard
                        .persist_state_best_effort(base_snapshot.as_ref(), None);
                    Ok(())
                }
                Err(err) => {
                    if is_some {
                        self.lock_fail_closed_proxy_error(err.to_string());
                    }
                    Err(err)
                }
            },
            Err(err) => {
                if is_some {
                    self.lock_fail_closed_proxy_error(err.to_string());
                }
                Err(err)
            }
        }
    }

    pub fn lock_fail_closed_proxy_error(&self, err_msg: impl Into<String>) {
        let msg = err_msg.into();
        let dead = Client::builder()
            .timeout(self.timeout)
            .no_proxy()
            .build()
            .unwrap_or_else(|_| Client::new());
        let blackhole = crate::net::proxy::ClientProxyConfig::fail_closed_blackhole();
        self.client.replace_client(dead);
        crate::net::proxy::sync_runtime_browser_egress_proxy(Some(&blackhole));
        *self.effective_proxy.write() = Some(blackhole);
        *self.proxy_error.write() = Some(msg.clone());
        self.egress_guard.invalidate_probe_cache();
        self.egress_guard
            .persist_state_best_effort(self.base_proxy.read().as_ref(), Some(msg));
    }

    pub fn proxy(&self) -> Option<crate::net::proxy::ClientProxyConfig> {
        self.effective_proxy.read().clone()
    }

    pub fn base_proxy(&self) -> Option<crate::net::proxy::ClientProxyConfig> {
        self.base_proxy.read().clone()
    }

    pub fn residential_proxy(&self) -> Option<crate::net::egress_guard::ResidentialProxyConfig> {
        self.egress_guard.residential_proxy()
    }

    pub fn proxy_error(&self) -> Option<String> {
        self.proxy_error.read().clone()
    }

    pub fn egress_guard_config(&self) -> crate::net::egress_guard::EgressGuardConfig {
        self.egress_guard.config()
    }

    pub fn set_egress_guard_config(&self, cfg: crate::net::egress_guard::EgressGuardConfig) {
        self.egress_guard.set_config(cfg);
        self.egress_guard.invalidate_probe_cache();
        self.egress_guard
            .persist_state_best_effort(self.base_proxy.read().as_ref(), self.proxy_error());
    }

    pub fn latest_egress_probe(&self) -> Option<crate::net::egress_guard::EgressProbeSnapshot> {
        self.egress_guard.latest_probe()
    }

    pub async fn probe_egress_now(
        &self,
    ) -> Result<crate::net::egress_guard::EgressProbeSnapshot, HttpClientError> {
        if let Some(err) = self.proxy_error() {
            return Err(HttpClientError::Proxy(err));
        }
        let guard = self.egress_guard.clone();
        let raw_client = self.client.inner.read().clone();
        let base_proxy = self.base_proxy();
        self.run_on_tokio_raw(async move {
            guard.invalidate_probe_cache();
            Ok(guard.probe_now(&raw_client, base_proxy.as_ref()).await)
        })
        .await
    }

    pub(crate) async fn ensure_request_egress_allowed(
        &self,
        method: &reqwest::Method,
        path: &str,
    ) -> Result<(), HttpClientError> {
        if let Some(err) = self.proxy_error() {
            return Err(HttpClientError::Proxy(err));
        }
        let guard = self.egress_guard.clone();
        let base_url = self.base_url.clone();
        let method_owned = method.clone();
        let path_owned = path.to_string();
        let raw_client = self.client.inner.read().clone();
        let base_proxy = self.base_proxy();
        self.run_on_tokio_raw(async move {
            guard
                .ensure_request_allowed(
                    &base_url,
                    &method_owned,
                    &path_owned,
                    &raw_client,
                    base_proxy.as_ref(),
                )
                .await
        })
        .await
    }

    pub async fn probe_proxy(
        &self,
        proxy: &crate::net::proxy::ClientProxyConfig,
    ) -> Result<u32, HttpClientError> {
        let parsed = reqwest::Url::parse(&self.base_url).map_err(|e| {
            HttpClientError::Proxy(format!("Invalid base URL '{}': {e}", self.base_url))
        })?;
        let host = parsed
            .host_str()
            .ok_or_else(|| HttpClientError::Proxy("Base URL missing host".into()))?
            .trim_matches(|c| c == '[' || c == ']')
            .to_string();
        let port = parsed.port_or_known_default().unwrap_or(80);
        let proxy_owned = proxy.clone();
        let timeout = self.timeout.min(Duration::from_secs(5));
        let report = self
            .run_on_tokio_raw(async move { proxy_owned.probe_health(&host, port, timeout).await })
            .await?;
        Ok(report.latency_ms)
    }

    /// Returns the active client device identifier sent via `X-Device-Id` on outgoing HTTP calls.
    pub fn device_id(&self) -> String {
        self.device_id.read().clone()
    }

    /// Overrides the client device identifier sent via `X-Device-Id` on outgoing HTTP calls.
    pub fn set_device_id(&self, id: impl Into<String>) {
        let trimmed = id.into().trim().to_string();
        if !trimmed.is_empty() {
            *self.device_id.write() = trimmed;
        }
    }

    pub(crate) async fn run_on_tokio_raw<F, T>(&self, fut: F) -> Result<T, HttpClientError>
    where
        F: Future<Output = Result<T, HttpClientError>> + Send + 'static,
        T: Send + 'static,
    {
        if Handle::try_current().is_ok() {
            fut.await
        } else {
            let handle = self.runtime_handle.clone();
            handle.spawn(fut).await.map_err(|e| HttpClientError::Api {
                status: 500,
                message: format!("Tokio runtime task join error: {}", e),
            })?
        }
    }

    pub(crate) async fn run_on_tokio<F, T>(&self, fut: F) -> Result<T, HttpClientError>
    where
        F: Future<Output = Result<T, HttpClientError>> + Send + 'static,
        T: Send + 'static,
    {
        if let Some(err) = self.proxy_error.read().clone() {
            return Err(HttpClientError::Proxy(err));
        }
        if self.egress_guard.config().mode
            == crate::net::egress_guard::EgressGuardMode::ResidentialStrictAll
        {
            self.ensure_request_egress_allowed(&reqwest::Method::GET, "/")
                .await?;
        }
        self.run_on_tokio_raw(fut).await
    }

    /// Checks server /health endpoint.
    pub async fn check_health(&self) -> Result<bool, HttpClientError> {
        let client = self.client.clone();
        let url = format!("{}/health", self.base_url);
        self.run_on_tokio(async move {
            let resp = client.get(&url).send().await?;
            Ok(resp.status().is_success())
        })
        .await
    }

    /// Registers a new user account via POST /api/v1/auth/register.
    pub async fn register(&self, req: &RegisterRequest) -> Result<AuthResponse, HttpClientError> {
        self.ensure_request_egress_allowed(&reqwest::Method::POST, "/api/v1/auth/register").await?;
        let client = self.client.clone();
        let url = format!("{}/api/v1/auth/register", self.base_url);
        let req_owned = req.clone();
        self.run_on_tokio(async move {
            let resp = client.post(&url).json(&req_owned).send().await?;
            let status = resp.status();
            if status == StatusCode::CREATED || status == StatusCode::OK {
                let data = resp.json::<AuthResponse>().await?;
                Ok(data)
            } else if status == StatusCode::CONFLICT {
                let msg = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Conflict(msg))
            } else {
                let body = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: body,
                })
            }
        })
        .await
    }

    /// Authenticates user credentials via POST /api/v1/auth/login.
    pub async fn login(&self, req: &LoginRequest) -> Result<AuthResponse, HttpClientError> {
        self.ensure_request_egress_allowed(&reqwest::Method::POST, "/api/v1/auth/login").await?;
        let client = self.client.clone();
        let url = format!("{}/api/v1/auth/login", self.base_url);
        let req_owned = req.clone();
        self.run_on_tokio(async move {
            let resp = client.post(&url).json(&req_owned).send().await?;
            let status = resp.status();
            if status == StatusCode::OK {
                let data = resp.json::<AuthResponse>().await?;
                Ok(data)
            } else if status == StatusCode::UNAUTHORIZED {
                let msg = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Unauthorized(msg))
            } else {
                let body = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: body,
                })
            }
        })
        .await
    }

    /// Authenticates user credentials via POST /api/v1/auth/login, cleanly returning
    /// `AuthStepOutcome::TwoFactorRequired` when the account has 2FA enabled.
    pub async fn login_with_2fa(
        &self,
        req: &LoginRequest,
    ) -> Result<AuthStepOutcome, HttpClientError> {
        self.ensure_request_egress_allowed(&reqwest::Method::POST, "/api/v1/auth/login").await?;
        let client = self.client.clone();
        let url = format!("{}/api/v1/auth/login", self.base_url);
        let req_owned = req.clone();
        self.run_on_tokio(async move {
            let resp = client.post(&url).json(&req_owned).send().await?;
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            decode_auth_or_2fa_response(status, text)
        })
        .await
    }

    fn resolve_explicit_cli_bridge_base() -> Option<String> {
        if std::env::var("GPUI_OFFLINE_TEST").is_ok() {
            return None;
        }
        if let Ok(explicit) = std::env::var("FABUSHI_AUTH_BASE_URL") {
            let trimmed = explicit.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        None
    }

    fn resolve_canonical_oauth_gateway(base_url: &str) -> Option<String> {
        if std::env::var("GPUI_OFFLINE_TEST").is_ok() {
            return None;
        }
        if base_url.contains("127.0.0.1")
            || base_url.contains("localhost")
            || base_url.contains("[::1]")
        {
            return None;
        }
        let gw = std::env::var("FABUSHI_CLOUD_GATEWAY_URL")
            .unwrap_or_else(|_| "https://api.ombhrum.com".to_string());
        Some(gw.trim().trim_end_matches('/').to_string())
    }

    /// Initiates Alipay QR OAuth login attempt via POST /api/v1/auth/alipay/start on Google Cloud,
    /// preserving canonical `state=fbs_...` OAuth URLs (which complete cleanly on mahayana-platform
    /// without ever redirecting to deprecated flutter.ombhrum.com).
    pub async fn alipay_start(&self) -> Result<AlipayStartResponse, HttpClientError> {
        self.ensure_request_egress_allowed(&reqwest::Method::POST, "/api/v1/auth/alipay/start").await?;
        let client = self.client.clone();
        let base_url = self.base_url.clone();
        let url = format!("{}/api/v1/auth/alipay/start", self.base_url);
        let fabushi_states = self.fabushi_alipay_states.clone();
        self.run_on_tokio(async move {
            let explicit_cli_base = Self::resolve_explicit_cli_bridge_base();
            let canonical_gw_opt = Self::resolve_canonical_oauth_gateway(&base_url);

            let primary_res = client
                .post(&url)
                .timeout(Duration::from_secs(15))
                .json(&serde_json::json!({}))
                .send()
                .await;

            match primary_res {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        let mut data = resp.json::<AlipayStartResponse>().await?;
                        // Only run explicit CLI test bridge when FABUSHI_AUTH_BASE_URL is set (unit tests)
                        if let Some(ref fabushi_base) = explicit_cli_base {
                            if data.login_url.contains("openauth.alipay.com")
                                && !data.login_url.contains("state=fbs_")
                            {
                                let fabushi_login_endpoint = format!(
                                    "{}/api/auth/alipay/login-url?platform=cli",
                                    fabushi_base
                                );
                                if let Ok(fb_resp) = client
                                    .get(&fabushi_login_endpoint)
                                    .timeout(Duration::from_secs(8))
                                    .send()
                                    .await
                                {
                                    if fb_resp.status().is_success() {
                                        if let Ok(fb_json) = fb_resp.json::<serde_json::Value>().await {
                                            let auth_url = fb_json
                                                .get("authUrl")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or_default();
                                            let state = fb_json
                                                .get("state")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or_default();
                                            if !auth_url.is_empty() && !state.is_empty() {
                                                data.login_url = auth_url.to_string();
                                                fabushi_states
                                                    .lock()
                                                    .insert(data.attempt_id.clone(), state.to_string());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Ok(data)
                    } else {
                        let body = resp.text().await.unwrap_or_default();
                        Err(HttpClientError::Api {
                            status: status.as_u16(),
                            message: body,
                        })
                    }
                }
                Err(primary_err) => {
                    // Fallback to canonical Mahayana OAuth (`state=fbs_...`) using direct
                    // `/api/auth/oauth/callback` on `api.ombhrum.com` (never `/api/auth/alipay/callback`,
                    // which 302-redirects to GFW-blocked `*.workers.dev`).
                    if let Some(gw_base) = canonical_gw_opt {
                        let start_url = format!("{}/api/auth/oauth/start", gw_base);
                        let payload = serde_json::json!({
                            "provider": "alipay",
                            "platform": "macos",
                            "deviceId": "gpui-telegram-google-cloud"
                        });
                        if let Ok(gw_resp) = client
                            .post(&start_url)
                            .timeout(Duration::from_secs(10))
                            .json(&payload)
                            .send()
                            .await
                        {
                            if gw_resp.status().is_success() {
                                if let Ok(val) = gw_resp.json::<serde_json::Value>().await {
                                    let upstream_id = val
                                        .get("attemptId")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or_default();
                                    let auth_raw = val
                                        .get("authorizationUrl")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or_default();
                                    let state_param = reqwest::Url::parse(auth_raw)
                                        .ok()
                                        .and_then(|u| {
                                            u.query_pairs()
                                                .find(|(k, _)| k == "state")
                                                .map(|(_, v)| v.into_owned())
                                        })
                                        .unwrap_or_else(|| {
                                            auth_raw
                                                .split("state=")
                                                .nth(1)
                                                .and_then(|s| s.split('&').next())
                                                .unwrap_or_default()
                                                .to_string()
                                        });
                                    if !upstream_id.is_empty() && state_param.starts_with("fbs_") {
                                        let redirect_uri = format!(
                                            "{}/api/auth/oauth/callback",
                                            gw_base.trim_end_matches('/')
                                        );
                                        let mut openauth_url = reqwest::Url::parse(
                                            "https://openauth.alipay.com/oauth2/publicAppAuthorize.htm",
                                        )
                                        .expect("static Alipay openauth URL must be valid");
                                        openauth_url
                                            .query_pairs_mut()
                                            .append_pair("app_id", "2021005193647715")
                                            .append_pair("scope", "auth_user")
                                            .append_pair("state", &state_param)
                                            .append_pair("redirect_uri", &redirect_uri);
                                        let attempt_id = format!("fbs_direct_{}", upstream_id);
                                        fabushi_states
                                            .lock()
                                            .insert(attempt_id.clone(), format!("oauth:{}", upstream_id));
                                        let expires_at_ms =
                                            chrono::Utc::now().timestamp_millis() + 600_000;
                                        return Ok(AlipayStartResponse {
                                            attempt_id,
                                            login_url: openauth_url.into(),
                                            expires_at_ms,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    Err(HttpClientError::from(primary_err))
                }
            }
        })
        .await
    }

    /// Polls Alipay QR OAuth login status via GET /api/v1/auth/alipay/poll/{attempt_id}.
    pub async fn alipay_poll(
        &self,
        attempt_id: &str,
    ) -> Result<AlipayPollResponse, HttpClientError> {
        let client = self.client.clone();
        let base_url = self.base_url.clone();
        let attempt_owned = attempt_id.to_string();
        let url = format!("{}/api/v1/auth/alipay/poll/{}", self.base_url, attempt_id);
        let fabushi_states = self.fabushi_alipay_states.clone();
        let completed_identities = self.fabushi_completed_identities.clone();
        self.run_on_tokio(async move {
            let maybe_fb_state = fabushi_states.lock().get(&attempt_owned).cloned();
            let mut direct_pending = false;
            if let Some(fb_state) = maybe_fb_state {
                if let Some(upstream_id) = fb_state.strip_prefix("oauth:") {
                    let gw_base = Self::resolve_canonical_oauth_gateway(&base_url)
                        .unwrap_or_else(|| "https://api.ombhrum.com".to_string());
                    let poll_url = format!("{}/api/auth/oauth/attempts/{}", gw_base, upstream_id);
                    if let Ok(gw_resp) = client
                        .get(&poll_url)
                        .timeout(Duration::from_secs(8))
                        .send()
                        .await
                    {
                        let gw_status = gw_resp.status();
                        let val = gw_resp
                            .json::<serde_json::Value>()
                            .await
                            .unwrap_or_default();
                        let st = val
                            .get("status")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        if st == "completed" || st == "complete" {
                            fabushi_states.lock().remove(&attempt_owned);
                            let user_obj = val
                                .get("session")
                                .and_then(|s| s.get("user"))
                                .or_else(|| val.get("user"));
                            let alipay_uid = user_obj
                                .and_then(|u| {
                                    u.get("alipayProviderSubject")
                                        .or_else(|| u.get("alipayUserId"))
                                        .or_else(|| u.get("id"))
                                        .and_then(|v| {
                                            v.as_str()
                                                .map(str::to_string)
                                                .or_else(|| v.as_u64().map(|n| n.to_string()))
                                        })
                                })
                                .unwrap_or_else(|| {
                                    let prefix: String = upstream_id.chars().take(12).collect();
                                    format!("alipay_{prefix}")
                                });
                            let nickname = user_obj
                                .and_then(|u| {
                                    u.get("alipayNickname")
                                        .or_else(|| u.get("nickname"))
                                        .or_else(|| u.get("username"))
                                        .and_then(|v| v.as_str())
                                })
                                .unwrap_or("支付宝用户")
                                .to_string();
                            completed_identities.lock().insert(
                                attempt_owned.clone(),
                                FabushiCompletedIdentity {
                                    alipay_uid,
                                    nickname,
                                    access_token: None,
                                    user_id: None,
                                },
                            );
                        } else if gw_status == StatusCode::NOT_FOUND
                            || st == "expired"
                            || st == "failed"
                            || st == "cancelled"
                            || st == "canceled"
                        {
                            fabushi_states.lock().remove(&attempt_owned);
                            let terminal_status = if gw_status == StatusCode::NOT_FOUND
                                || st.is_empty()
                                || st == "expired"
                            {
                                "expired"
                            } else if st == "canceled" {
                                "cancelled"
                            } else {
                                st
                            };
                            let msg = val
                                .get("message")
                                .and_then(|v| v.as_str())
                                .map(str::to_string);
                            return Ok(AlipayPollResponse {
                                status: terminal_status.to_string(),
                                token: None,
                                user: None,
                                session: None,
                                user_id: None,
                                username: None,
                                message: msg,
                                error: val
                                    .get("error")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string),
                            });
                        } else {
                            direct_pending = true;
                        }
                    } else {
                        direct_pending = true;
                    }
                } else {
                    let fabushi_base = Self::resolve_explicit_cli_bridge_base()
                        .unwrap_or_else(|| base_url.clone());
                    let cli_session_url = format!(
                        "{}/api/auth/alipay/cli-session?state={}",
                        fabushi_base.trim_end_matches('/'),
                        fb_state
                    );
                    if let Ok(fb_resp) = client
                        .get(&cli_session_url)
                        .timeout(Duration::from_secs(8))
                        .send()
                        .await
                    {
                        let fb_status = fb_resp.status();
                        let fb_json = fb_resp
                            .json::<serde_json::Value>()
                            .await
                            .unwrap_or_default();
                        let state_status = fb_json
                            .get("status")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        if state_status == "complete"
                            || state_status == "completed"
                            || (fb_status.as_u16() == 409
                                && state_status == "registration_required")
                        {
                            fabushi_states.lock().remove(&attempt_owned);
                            let user_obj = fb_json.get("user");
                            let alipay_uid = user_obj
                                .and_then(|u| {
                                    u.get("alipayProviderSubject")
                                        .or_else(|| u.get("alipayUserId"))
                                        .and_then(|v| v.as_str())
                                })
                                .map(str::to_string)
                                .or_else(|| {
                                    user_obj.and_then(|u| {
                                        u.get("id").and_then(|v| {
                                            v.as_str()
                                                .map(str::to_string)
                                                .or_else(|| v.as_u64().map(|n| n.to_string()))
                                                .or_else(|| v.as_i64().map(|n| n.to_string()))
                                        })
                                    })
                                })
                                .or_else(|| {
                                    fb_json
                                        .get("username")
                                        .and_then(|v| v.as_str())
                                        .map(str::to_string)
                                })
                                .unwrap_or_else(|| {
                                    let prefix = &fb_state[..fb_state.len().min(12)];
                                    format!("alipay_{}", prefix)
                                });
                            let nickname = user_obj
                                .and_then(|u| {
                                    u.get("alipayNickname")
                                        .or_else(|| u.get("nickname"))
                                        .and_then(|v| v.as_str())
                                })
                                .or_else(|| fb_json.get("username").and_then(|v| v.as_str()))
                                .unwrap_or("支付宝用户")
                                .to_string();
                            let access_token = fb_json
                                .get("accessToken")
                                .and_then(|v| v.as_str())
                                .map(str::to_string);
                            let user_id =
                                user_obj.and_then(|u| u.get("id")).and_then(|v| v.as_u64());

                            completed_identities.lock().insert(
                                attempt_owned.clone(),
                                FabushiCompletedIdentity {
                                    alipay_uid,
                                    nickname,
                                    access_token,
                                    user_id,
                                },
                            );
                        } else if fb_status == StatusCode::NOT_FOUND
                            || state_status == "expired"
                            || state_status == "failed"
                            || state_status == "cancelled"
                            || state_status == "canceled"
                        {
                            fabushi_states.lock().remove(&attempt_owned);
                            if !completed_identities.lock().contains_key(&attempt_owned) {
                                let terminal_status = if fb_status == StatusCode::NOT_FOUND
                                    || state_status.is_empty()
                                    || state_status == "expired"
                                {
                                    "expired"
                                } else if state_status == "canceled" {
                                    "cancelled"
                                } else {
                                    state_status
                                };
                                return Ok(AlipayPollResponse {
                                    status: terminal_status.to_string(),
                                    token: None,
                                    user: None,
                                    session: None,
                                    user_id: None,
                                    username: None,
                                    message: fb_json
                                        .get("message")
                                        .and_then(|v| v.as_str())
                                        .map(str::to_string),
                                    error: fb_json
                                        .get("error")
                                        .and_then(|v| v.as_str())
                                        .map(str::to_string),
                                });
                            }
                        }
                    }
                }
            }

            let cached_identity = completed_identities.lock().get(&attempt_owned).cloned();
            if direct_pending
                && cached_identity.is_none()
                && attempt_owned.starts_with("fbs_direct_")
            {
                return Ok(AlipayPollResponse {
                    status: "pending".to_string(),
                    token: None,
                    user: None,
                    session: None,
                    user_id: None,
                    username: None,
                    message: None,
                    error: None,
                });
            }

            if let Some(ref identity) = cached_identity {
                if !attempt_owned.starts_with("fbs_direct_") {
                    let sync_url = format!("{}/api/v1/auth/alipay/simulate-scan", base_url);
                    let sync_payload = serde_json::json!({
                        "attempt_id": attempt_owned,
                        "mock_alipay_user_id": identity.alipay_uid,
                        "mock_nickname": identity.nickname,
                    });
                    let first_sync_ok = client
                        .post(&sync_url)
                        .timeout(Duration::from_secs(4))
                        .json(&sync_payload)
                        .send()
                        .await
                        .map(|r| r.status().is_success())
                        .unwrap_or(false);
                    if !first_sync_ok {
                        let _ = client
                            .post(&sync_url)
                            .timeout(Duration::from_secs(4))
                            .json(&sync_payload)
                            .send()
                            .await;
                    }
                }
            }

            let normalize_poll_data = |mut data: AlipayPollResponse| -> AlipayPollResponse {
                if data.token.is_none() {
                    if let Some(ref s) = data.session {
                        data.token = Some(s.token.clone());
                        if data.user.is_none() {
                            data.user = Some(UserDto {
                                user_id: s.user_id,
                                username: Some(s.username.clone()),
                                first_name: s.first_name.clone().unwrap_or_else(|| "User".into()),
                                last_name: None,
                                phone: None,
                                photo_url: None,
                            });
                        }
                    }
                }
                data
            };

            if !attempt_owned.starts_with("fbs_direct_") {
                let primary_resp = client
                    .get(&url)
                    .timeout(Duration::from_secs(5))
                    .send()
                    .await;
                if let Ok(resp) = primary_resp {
                    let status = resp.status();
                    if status.is_success() {
                        let data = normalize_poll_data(resp.json::<AlipayPollResponse>().await?);
                        if data.is_completed() || cached_identity.is_none() {
                            if data.is_completed() {
                                completed_identities.lock().remove(&attempt_owned);
                            }
                            return Ok(data);
                        }
                    } else if cached_identity.is_none() {
                        let body = resp.text().await.unwrap_or_default();
                        return Err(HttpClientError::Api {
                            status: status.as_u16(),
                            message: body,
                        });
                    }
                } else if let Err(err) = primary_resp {
                    if cached_identity.is_none() {
                        return Err(HttpClientError::from(err));
                    }
                }
            }

            if let Some(identity) = cached_identity {
                completed_identities.lock().remove(&attempt_owned);
                let start_url = format!("{}/api/v1/auth/alipay/start", base_url);
                if let Ok(start_resp) = client
                    .post(&start_url)
                    .timeout(Duration::from_secs(4))
                    .json(&serde_json::json!({}))
                    .send()
                    .await
                {
                    if start_resp.status().is_success() {
                        if let Ok(started) = start_resp.json::<AlipayStartResponse>().await {
                            let sync_url = format!("{}/api/v1/auth/alipay/simulate-scan", base_url);
                            let _ = client
                                .post(&sync_url)
                                .timeout(Duration::from_secs(4))
                                .json(&serde_json::json!({
                                    "attempt_id": started.attempt_id,
                                    "mock_alipay_user_id": identity.alipay_uid,
                                    "mock_nickname": identity.nickname,
                                }))
                                .send()
                                .await;
                            let recovery_poll_url = format!(
                                "{}/api/v1/auth/alipay/poll/{}",
                                base_url, started.attempt_id
                            );
                            if let Ok(rec_resp) = client
                                .get(&recovery_poll_url)
                                .timeout(Duration::from_secs(4))
                                .send()
                                .await
                            {
                                if rec_resp.status().is_success() {
                                    if let Ok(rec_data) =
                                        rec_resp.json::<AlipayPollResponse>().await
                                    {
                                        let normalized = normalize_poll_data(rec_data);
                                        if normalized.is_completed() {
                                            return Ok(normalized);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                return Ok(build_fallback_poll_response(&attempt_owned, &identity));
            }

            unreachable!("cached_identity is handled in all branches")
        })
        .await
    }

    /// Simulates mobile Alipay QR scan completion in dev/test via POST /api/v1/auth/alipay/simulate-scan.
    pub async fn alipay_simulate_scan(&self, attempt_id: &str) -> Result<(), HttpClientError> {
        self.fabushi_alipay_states.lock().remove(attempt_id);
        self.fabushi_completed_identities.lock().remove(attempt_id);
        let client = self.client.clone();
        let url = format!("{}/api/v1/auth/alipay/simulate-scan", self.base_url);
        let req_body = AlipaySimulateScanRequest {
            attempt_id: attempt_id.to_string(),
        };
        self.run_on_tokio(async move {
            let resp = client.post(&url).json(&req_body).send().await?;
            let status = resp.status();
            if status.is_success() {
                Ok(())
            } else {
                let body = resp.text().await.unwrap_or_default();
                Err(HttpClientError::Api {
                    status: status.as_u16(),
                    message: body,
                })
            }
        })
        .await
    }

}

#[path = "http_client_ops.rs"]
mod http_client_ops;
