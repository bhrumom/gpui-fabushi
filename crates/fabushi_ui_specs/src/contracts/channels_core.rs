//! Multi-Bot Shared Channel contracts (`Channel`, `ChannelDraft`, `ChannelTask`, `ChannelAssignment`,
//! `ChannelMessage`, `ChannelCommand`), asymmetric normalization/validation, Lead-Agent `ChannelRoutingDecision`,
//! 15 in-channel + 4 external channel tools, and `check_channel_reply` / failed-reply deadlock guards.
//! Mirrors `packages/contracts/src/ipc-chat-channels.ts` and `src/backend/channel-{replies,tools,agent-tools,store,service}.ts`.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use super::avatar::AvatarHue;
use super::conversation::{ConversationMessage, ConversationMessageStatus};
use super::limits::{
    ContractError, INPUT_LIMITS, double_option, is_bounded_string, is_identifier, non_null_option,
    utf16_len,
};
pub use super::mentions::{
    CONTINUE_STOPPED_RE, FOLLOW_UP_PREFIX_RE, MentionableAgent, MentionableAgentInfo,
    NamedChannelAgent, agent_mention_rank, fold_mention_text, is_continue_stopped_message,
    is_follow_up_message, mid_text_typed_addresses, rank_agent_mentions,
    resolve_channel_recipients, typed_address, without_own_name_label,
};
use super::routines::{RoutineLimitPolicy, RoutineMissedPolicy, RoutineSchedule};
pub use super::tags::{
    ChatTagKind, ChatTagReference, EVERYONE_MENTION, FileQuoteLines, FileQuoteTarget,
    LeadingAddress, chat_tag_references, decode_chat_tag_component, encode_chat_tag_component,
    expand_chat_tag_references, file_quote_id, file_quote_target, leading_address,
    limited_quote_text, reference_name, serialize_chat_tag_reference,
};

pub const CHANNEL_CHATS_CAPABILITY: &str = "channel-chats-v1";
pub const CHANNEL_DELETE_CAPABILITY: &str = "channel-delete-v1";
pub const CHANNEL_TASK_CANCEL_CAPABILITY: &str = "channel-task-cancel-v1";
pub const SIGNED_OUT_CHANNEL_MEMBER_ID: &str = "local";
pub const CHANNEL_PARALLEL_LIMIT: usize = 2;
pub const CHANNEL_ASSIGNMENT_LIMIT: u64 = 8;
pub const CHANNEL_ASSIGNMENT_LIMIT_ERROR: &str =
    "The automatic assignment limit was reached. Continue or reassign this task.";
pub const CHANNEL_PREVIEW_LIMIT: usize = 160;
pub const CHANNEL_FOLDER_LIMIT: usize = 8;
pub const CHANNEL_REPLY_ID_PREFIX: &str = "channel-reply-";
pub const CHANNEL_REPLY_LIMIT: usize = 2;
pub const CHANNEL_REPLY_CHARACTERS: usize = 2_000;
pub const CHANNEL_HANDOFF_AUTHOR_PREFIX: &str = "agent:";
pub const CHANNEL_ROUTINE_AUTHOR_PREFIX: &str = "routine:";
pub const TASK_EXPECTED_RESULT: &str = "Complete the requested work and report the result.";
pub const ROUTING_RECENT_MESSAGES: usize = 5;
pub const ROUTING_TEXT_CHARACTERS: usize = 600;
pub const ROUTING_REQUEST_BYTES: usize = 20_000;
pub const ROUTING_PROMPT_CHARACTERS: usize = 120_000;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelMember {
    pub agent_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelIconName {
    Megaphone,
    Chart,
    Lifebuoy,
    Search,
    Briefcase,
    Code,
    Globe,
    Mail,
    Calendar,
    Gift,
    Palette,
    Brain,
    Book,
    Sparkles,
    Star,
    Zap,
    Shield,
    Store,
    Workflow,
    Card,
}

impl ChannelIconName {
    pub const ALL: [Self; 20] = [
        Self::Megaphone,
        Self::Chart,
        Self::Lifebuoy,
        Self::Search,
        Self::Briefcase,
        Self::Code,
        Self::Globe,
        Self::Mail,
        Self::Calendar,
        Self::Gift,
        Self::Palette,
        Self::Brain,
        Self::Book,
        Self::Sparkles,
        Self::Star,
        Self::Zap,
        Self::Shield,
        Self::Store,
        Self::Workflow,
        Self::Card,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Megaphone => "megaphone",
            Self::Chart => "chart",
            Self::Lifebuoy => "lifebuoy",
            Self::Search => "search",
            Self::Briefcase => "briefcase",
            Self::Code => "code",
            Self::Globe => "globe",
            Self::Mail => "mail",
            Self::Calendar => "calendar",
            Self::Gift => "gift",
            Self::Palette => "palette",
            Self::Brain => "brain",
            Self::Book => "book",
            Self::Sparkles => "sparkles",
            Self::Star => "star",
            Self::Zap => "zap",
            Self::Shield => "shield",
            Self::Store => "store",
            Self::Workflow => "workflow",
            Self::Card => "card",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|i| i.as_str() == raw)
    }
}

pub const CHANNEL_ICON_NAMES: [&str; 20] = [
    "megaphone",
    "chart",
    "lifebuoy",
    "search",
    "briefcase",
    "code",
    "globe",
    "mail",
    "calendar",
    "gift",
    "palette",
    "brain",
    "book",
    "sparkles",
    "star",
    "zap",
    "shield",
    "store",
    "workflow",
    "card",
];

static CHANNEL_ICON_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9-]{0,39}$").expect("valid channel icon regex"));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelIcon {
    pub name: String,
    pub hue: u16,
}

impl ChannelIcon {
    pub fn is_valid(&self) -> bool {
        CHANNEL_ICON_NAME_RE.is_match(&self.name) && self.hue < 360
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ChannelBrowser {
    #[default]
    Members,
    None,
    Member {
        agent_id: String,
    },
}

impl Serialize for ChannelBrowser {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Members => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("kind", "members")?;
                map.end()
            }
            Self::None => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("kind", "none")?;
                map.end()
            }
            Self::Member { agent_id } => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("kind", "member")?;
                map.serialize_entry("agentId", agent_id)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for ChannelBrowser {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let val = serde_json::Value::deserialize(deserializer)?;
        let Some(obj) = val.as_object() else {
            return Err(serde::de::Error::custom("ChannelBrowser must be an object"));
        };
        match obj.get("kind").and_then(serde_json::Value::as_str) {
            Some("members") if obj.len() == 1 => Ok(Self::Members),
            Some("none") if obj.len() == 1 => Ok(Self::None),
            Some("member") if obj.len() == 2 => {
                let Some(agent_id) = obj.get("agentId").and_then(serde_json::Value::as_str) else {
                    return Err(serde::de::Error::custom(
                        "ChannelBrowser.agentId must be a string",
                    ));
                };
                if !is_identifier(agent_id) {
                    return Err(serde::de::Error::custom(
                        "ChannelBrowser.agentId must be a valid identifier",
                    ));
                }
                Ok(Self::Member {
                    agent_id: agent_id.to_string(),
                })
            }
            _ => Err(serde::de::Error::custom("Invalid ChannelBrowser object")),
        }
    }
}

pub fn channel_allows_browser(browser: Option<&ChannelBrowser>, agent_id: &str) -> bool {
    match browser.unwrap_or(&ChannelBrowser::Members) {
        ChannelBrowser::Members => true,
        ChannelBrowser::None => false,
        ChannelBrowser::Member { agent_id: allowed } => allowed == agent_id,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelDraft {
    pub name: String,
    pub title: String,
    pub instructions: String,
    pub members: Vec<ChannelMember>,
    #[serde(deserialize_with = "Option::deserialize")]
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
    pub browser: Option<ChannelBrowser>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    pub icon: Option<Option<ChannelIcon>>,
}

pub fn with_browser_member(draft: &mut ChannelDraft) {
    if let Some(ChannelBrowser::Member { agent_id }) = &draft.browser
        && !draft.members.iter().any(|m| m.agent_id == *agent_id)
    {
        draft.browser = Some(ChannelBrowser::None);
    }
}

impl ChannelDraft {
    pub fn validate_with_limit(&self, instructions_limit: usize) -> Result<(), ContractError> {
        if self.name.trim().is_empty() || !is_bounded_string(&self.name, INPUT_LIMITS.agent_name) {
            return Err(ContractError::InvalidValue(
                "Invalid channel name.".to_string(),
            ));
        }
        if !is_bounded_string(&self.title, INPUT_LIMITS.agent_title) {
            return Err(ContractError::InvalidValue(
                "Invalid channel title.".to_string(),
            ));
        }
        if !is_bounded_string(&self.instructions, instructions_limit) {
            return Err(ContractError::InvalidValue(
                "Channel instructions exceed limit.".to_string(),
            ));
        }
        if self.members.len() > INPUT_LIMITS.agents {
            return Err(ContractError::InvalidValue(
                "Too many channel members.".to_string(),
            ));
        }
        let mut member_ids = HashSet::new();
        for m in &self.members {
            if !is_identifier(&m.agent_id) || !member_ids.insert(m.agent_id.as_str()) {
                return Err(ContractError::InvalidValue(
                    "Invalid or duplicate channel member.".to_string(),
                ));
            }
        }
        if let Some(lead) = &self.lead_agent_id
            && (!is_identifier(lead) || !member_ids.contains(lead.as_str()))
        {
            return Err(ContractError::InvalidValue(
                "Channel leadAgentId must be a channel member.".to_string(),
            ));
        }
        if let Some(ChannelBrowser::Member { agent_id }) = &self.browser
            && (!is_identifier(agent_id) || !member_ids.contains(agent_id.as_str()))
        {
            return Err(ContractError::InvalidValue(
                "Channel browser member must be a channel member.".to_string(),
            ));
        }
        if let Some(Some(icon)) = &self.icon
            && !icon.is_valid()
        {
            return Err(ContractError::InvalidValue(
                "Invalid channel icon.".to_string(),
            ));
        }
        Ok(())
    }

    /// Strict write-side validator: enforces `agent_description = 2_000` on modified instructions,
    /// while allowing `stored_channel_instructions = 32_000` when instructions are unchanged (`channel-service.ts:L660-L664`).
    pub fn validate_strict(
        &self,
        existing_instructions: Option<&str>,
    ) -> Result<(), ContractError> {
        let limit = if existing_instructions == Some(self.instructions.as_str()) {
            INPUT_LIMITS.stored_channel_instructions
        } else {
            INPUT_LIMITS.agent_description
        };
        self.validate_with_limit(limit)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    pub id: String,
    #[serde(flatten)]
    pub draft: ChannelDraft,
    pub archived: bool,
    pub revision: u64,
    pub created_at: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    pub image_url: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub folders: Option<Vec<String>>,
}

impl Channel {
    pub fn is_valid_stored(&self) -> bool {
        is_identifier(&self.id)
            && self
                .draft
                .validate_with_limit(INPUT_LIMITS.stored_channel_instructions)
                .is_ok()
            && is_bounded_string(&self.created_at, 80)
            && self
                .image_url
                .as_ref()
                .is_none_or(|opt| opt.as_deref().is_none_or(|u| is_bounded_string(u, 2_048)))
            && self.folders.as_ref().is_none_or(|f| {
                f.len() <= CHANNEL_FOLDER_LIMIT
                    && f.iter()
                        .all(|p| !p.is_empty() && is_bounded_string(p, INPUT_LIMITS.path))
            })
    }

    /// Lenient read-side decoder (`ipc-chat-channels.ts:decodeChannel` / `normalizeSavedChannel`, `L222-L248`).
    pub fn decode_normalized(raw: &serde_json::Value) -> Result<Self, ContractError> {
        let serde_json::Value::Object(mut map) = raw.clone() else {
            return Err(ContractError::InvalidValue(
                "Invalid channel response.".to_string(),
            ));
        };
        if let Some(purpose_val) = map.remove("purpose") {
            let purpose_str = purpose_val.as_str().unwrap_or("").to_string();
            map.entry("title".to_string())
                .or_insert_with(|| serde_json::Value::String(String::new()));
            map.entry("instructions".to_string())
                .or_insert_with(|| serde_json::Value::String(purpose_str));
        }
        let valid_member_ids: Vec<String> = map
            .get("members")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m.get("agentId")?.as_str())
                    .filter(|id| is_identifier(id))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if let Some(serde_json::Value::String(lead)) = map.get("leadAgentId")
            && is_identifier(lead)
            && !valid_member_ids.iter().any(|id| id == lead)
        {
            let replacement = valid_member_ids
                .first()
                .cloned()
                .map_or(serde_json::Value::Null, serde_json::Value::String);
            map.insert("leadAgentId".to_string(), replacement);
        }
        if let Some(browser_val) = map.get("browser") {
            let valid_browser = serde_json::from_value::<ChannelBrowser>(browser_val.clone())
                .ok()
                .is_some_and(|b| match b {
                    ChannelBrowser::Members | ChannelBrowser::None => {
                        browser_val.as_object().is_some_and(|o| o.len() == 1)
                    }
                    ChannelBrowser::Member { agent_id } => {
                        browser_val.as_object().is_some_and(|o| o.len() == 2)
                            && valid_member_ids.contains(&agent_id)
                    }
                });
            if !valid_browser {
                map.insert("browser".to_string(), serde_json::json!({ "kind": "none" }));
            }
        }
        if let Some(icon_val) = map.get("icon")
            && !icon_val.is_null()
        {
            let icon_ok = serde_json::from_value::<ChannelIcon>(icon_val.clone())
                .ok()
                .is_some_and(|ic| ic.is_valid());
            if !icon_ok {
                map.remove("icon");
            }
        }
        let channel: Self = serde_json::from_value(serde_json::Value::Object(map))
            .map_err(|e| ContractError::Json(e.to_string()))?;
        if !channel.is_valid_stored() {
            return Err(ContractError::InvalidValue(
                "Invalid channel response.".to_string(),
            ));
        }
        Ok(channel)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelTaskState {
    Queued,
    Running,
    Waiting,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl ChannelTaskState {
    pub const ALL: [Self; 7] = [
        Self::Queued,
        Self::Running,
        Self::Waiting,
        Self::Paused,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelTask {
    pub id: String,
    pub channel_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub parent_task_id: Option<String>,
    pub root_task_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub owner_agent_id: Option<String>,
    pub request_message_id: String,
    pub instruction: String,
    pub attachment_draft_ids: Vec<String>,
    pub expected_result: String,
    pub source_message_ids: Vec<String>,
    pub dependencies: Vec<String>,
    pub resources: Vec<String>,
    pub state: ChannelTaskState,
    pub revision: u64,
    pub assignment_count: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub error: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub seen_dependencies: Option<Vec<String>>,
}

pub fn is_reply_task(task: &ChannelTask) -> bool {
    task.parent_task_id.is_some()
        && task.request_message_id.starts_with(CHANNEL_REPLY_ID_PREFIX)
        && task.source_message_ids.first() == Some(&task.request_message_id)
}

/// Failed reply subtask deadlock guard (`channel-service.ts:settled`, `L4038-L4040`).
pub fn is_task_settled(task: &ChannelTask, state: ChannelTaskState) -> bool {
    state == ChannelTaskState::Completed
        || (state == ChannelTaskState::Failed && is_reply_task(task))
}

pub fn released_parent_task(
    tasks: &[ChannelTask],
    task: &ChannelTask,
    next_state: ChannelTaskState,
) -> Option<ChannelTask> {
    let parent_id = task.parent_task_id.as_deref()?;
    let parent = tasks.iter().find(|t| t.id == parent_id)?;
    if parent.state != ChannelTaskState::Waiting {
        return None;
    }
    let all_settled = tasks
        .iter()
        .filter(|t| parent.dependencies.contains(&t.id))
        .all(|item| {
            if item.id == task.id {
                is_task_settled(task, next_state)
            } else {
                is_task_settled(item, item.state)
            }
        });
    all_settled.then(|| {
        let mut resumed = parent.clone();
        resumed.state = ChannelTaskState::Queued;
        resumed.revision += 1;
        resumed
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelAssignmentState {
    Queued,
    Starting,
    Running,
    Completed,
    Failed,
    Interrupted,
}

pub const ACTIVE_ASSIGNMENT_STATES: [ChannelAssignmentState; 3] = [
    ChannelAssignmentState::Starting,
    ChannelAssignmentState::Running,
    ChannelAssignmentState::Queued,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelAssignment {
    pub id: String,
    pub channel_id: String,
    pub task_id: String,
    pub agent_id: String,
    pub task_revision: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub request_message_id: Option<String>,
    pub resources: Vec<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub delivery_id: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub turn_id: Option<String>,
    pub state: ChannelAssignmentState,
    pub through_sequence: u64,
    pub summary_version: u64,
    pub awaited_task_ids: Vec<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub pending_revision: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub pending_outcome: Option<String>,
}

impl ChannelAssignment {
    pub fn is_active(&self) -> bool {
        ACTIVE_ASSIGNMENT_STATES.contains(&self.state)
    }

    pub fn result_message_id(&self) -> String {
        channel_result_id(self)
    }
}

pub fn channel_result_id(assignment: &ChannelAssignment) -> String {
    format!(
        "channel-result-{}-revision-{}",
        assignment.id, assignment.task_revision
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelContext {
    pub thread_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub session_id: Option<String>,
    pub through_sequence: u64,
    pub summary_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelHistorySummary {
    pub version: u64,
    pub through_sequence: u64,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelMessageAuthorKind {
    Member,
    Agent,
    Coordinator,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelMessageAuthor {
    pub kind: ChannelMessageAuthorKind,
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelMessage {
    pub id: String,
    pub channel_id: String,
    pub sequence: u64,
    pub author: ChannelMessageAuthor,
    #[serde(deserialize_with = "Option::deserialize")]
    pub task_id: Option<String>,
    pub superseded: bool,
    pub message: ConversationMessage,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub deleted: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub sender_task_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelPreviewAuthor {
    pub kind: ChannelMessageAuthorKind,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelPreview {
    pub author_name: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub author: Option<ChannelPreviewAuthor>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub status: Option<ConversationMessageStatus>,
    pub text: String,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelThread {
    pub agent_id: String,
    pub thread_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelSummary {
    #[serde(flatten)]
    pub channel: Channel,
    pub unread_count: u64,
    pub active_tasks: u64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub open_tasks: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub last_message: Option<ChannelPreview>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub threads: Option<Vec<ChannelThread>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "kebab-case")]
pub enum ChannelTaskWait {
    AgentBusy {
        #[serde(rename = "taskId")]
        task_id: String,
        #[serde(rename = "agentId")]
        agent_id: String,
        #[serde(rename = "channelId")]
        channel_id: String,
        #[serde(rename = "channelName")]
        channel_name: String,
    },
    ChannelFull {
        #[serde(rename = "taskId")]
        task_id: String,
        #[serde(rename = "agentId")]
        agent_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelPage {
    pub channel: Channel,
    pub messages: Vec<ChannelMessage>,
    pub tasks: Vec<ChannelTask>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub older_cursor: Option<u64>,
    pub through_sequence: u64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub older_count: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub oldest_at: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub waits: Option<Vec<ChannelTaskWait>>,
}

pub(crate) fn finished_channel_task(task: &ChannelTask) -> bool {
    matches!(
        task.state,
        ChannelTaskState::Completed | ChannelTaskState::Cancelled
    )
}
