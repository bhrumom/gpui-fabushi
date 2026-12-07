//! Canonical message card data models and definitions (`SPEC-02-GPUI-COMPONENT-HIERARCHY` § 2.4).

use serde::{Deserialize, Serialize};

/// Reserved message ID base for strictly local bot-assist cards (never synced to MTProto/cloud).
pub const BOT_ASSIST_LOCAL_MSG_ID_BASE: u64 = 0x7FFF_0000_0000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageDirection {
    Outgoing,
    Incoming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeliveryStatus {
    Sending,
    Sent,
    Read,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionItem {
    pub emoji: String,
    pub count: u32,
    pub user_reacted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyReference {
    pub message_id: u64,
    pub sender_name: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaType {
    Photo,
    Video,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlbumItem {
    pub id: u64,
    pub media_type: MediaType,
    pub url: String,
    pub aspect_ratio: f32,
    pub preview_color: u32,
    pub caption: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PollType {
    Regular,
    Quiz,
    Anonymous,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PollOption {
    pub id: u32,
    pub text: String,
    pub votes: u32,
    pub percentage: f32,
    pub is_selected: bool,
    pub is_correct: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceType {
    UserJoined,
    UserLeft,
    PinnedMessage,
    SecurityKeyChanged,
    CallEnded,
    GroupCreated,
    TitleChanged,
    PhotoChanged,
    TopicCreated,
    GroupCallStarted,
    TtlChanged,
    BoostApplied,
    Custom,
    DateDivider,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallType {
    Voice,
    Video,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallDirection {
    Incoming,
    Outgoing,
    Missed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InvoiceStatus {
    Pending,
    Paid,
    Refunded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InlineButtonType {
    Callback(String),
    Url(String),
    WebApp(String),
    SwitchInline(String),
    SwitchInlineCurrentChat(String),
    CopyText(String),
    LoginUrl {
        url: String,
        forward_text: Option<String>,
        bot_username: Option<String>,
        request_write_access: bool,
    },
    Pay,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineKeyboardButton {
    pub text: String,
    pub button_type: InlineButtonType,
}

/// Status of a step inside an inline OpenBot-style task plan card (`任务 done/total`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentPlanStepStatus {
    Pending,
    InProgress,
    Completed,
}

/// Single step item inside [`AgentPlanCardModel`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPlanStepItem {
    pub id: String,
    pub text: String,
    pub status: AgentPlanStepStatus,
}

/// Inline collapsible task checklist card rendered in the conversation timeline (`任务 3/3`),
/// aligned with OpenBot's `TaskList.tsx` / `${turnId}:plan` message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPlanCardModel {
    pub plan_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub steps: Vec<AgentPlanStepItem>,
    #[serde(default)]
    pub collapsed: bool,
}

impl AgentPlanCardModel {
    pub fn completed_count(&self) -> usize {
        self.steps
            .iter()
            .filter(|s| s.status == AgentPlanStepStatus::Completed)
            .count()
    }

    pub fn progress_counts(&self) -> (usize, usize) {
        (self.completed_count(), self.steps.len())
    }

    pub fn active_step(&self) -> Option<&AgentPlanStepItem> {
        self.steps
            .iter()
            .find(|s| s.status == AgentPlanStepStatus::InProgress)
    }

    pub fn summary_text(&self, is_zh: bool) -> String {
        let label = self
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(if is_zh { "任务" } else { "Tasks" });
        format!("{} ({}/{})", label, self.completed_count(), self.steps.len())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MessageContent {
    /// 1. Canonical Text Message
    Text {
        text: String,
        is_edited: bool,
    },
    /// 2. Canonical Media Message (Photo, Video)
    Media {
        media_type: MediaType,
        url: String,
        width: u32,
        height: u32,
        duration_secs: Option<u32>,
        file_size_bytes: u64,
        caption: Option<String>,
        is_streaming: bool,
    },
    /// 3. Canonical Voice Message (with 5-bit waveform renderer)
    Voice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_id: Option<String>,
        duration_secs: u32,
        waveform_5bit: Vec<u8>,
        playback_position_secs: f32,
        is_playing: bool,
        playback_speed: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transcript: Option<String>,
    },
    /// 3b. Canonical Round Video Note Message (240px circular video)
    VideoNote {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_id: Option<String>,
        url: String,
        duration_secs: u32,
        diameter: u32,
        playback_position_secs: f32,
        is_playing: bool,
        is_muted: bool,
    },
    /// 4. Canonical Album Message (Photo/Video mosaic collage)
    Album {
        items: Vec<AlbumItem>,
        caption: Option<String>,
    },
    /// 5. Canonical Location Message
    Location {
        latitude: f64,
        longitude: f64,
        title: String,
        address: String,
    },
    /// 6. Canonical Poll Message
    Poll {
        question: String,
        poll_type: PollType,
        options: Vec<PollOption>,
        total_votes: u32,
        is_closed: bool,
        selected_option_id: Option<u32>,
    },
    /// 7. Canonical Service Message (Centered bubble)
    Service {
        text: String,
        service_type: ServiceType,
    },
    /// 8. Canonical Call Log Message
    Call {
        call_type: CallType,
        direction: CallDirection,
        duration_secs: u32,
        status_text: String,
    },
    /// 9. Canonical Story Message
    Story {
        user_name: String,
        avatar_initials: String,
        caption: String,
        preview_color: u32,
        expires_in: String,
    },
    /// 10. Canonical Invoice Message (Stars ⭐ / Payments)
    Invoice {
        title: String,
        description: String,
        amount_stars: u64,
        currency: String,
        status: InvoiceStatus,
        receipt_id: Option<String>,
    },
    /// 11. Canonical Bot Inline Keyboard Card
    BotKeyboard {
        rows: Vec<Vec<InlineKeyboardButton>>,
    },
    /// 12. Generative UI (A2UI) Dynamic Card
    GenerativeCard(gpui_telegram_proto::cards::GenerativeCard),
    /// 13. Strictly Local Bot-Browser Assist Card (never synced to cloud/MTProto)
    LocalBotAssistCard(super::bot_assist_card::BotAssistCardModel),
    /// 14. Inline OpenBot-aligned live task checklist card (`任务 done/total`)
    AgentPlanCard(AgentPlanCardModel),
    /// 15. Inline OpenBot-aligned context compaction timeline marker (`上下文已压缩`)
    ContextCompactionMarker(crate::views::openbot::ContextCompactionMarkerModel),
    /// 16. Typed Document / File Attachment Card
    Document {
        file_id: String,
        file_name: String,
        mime_type: String,
        size_bytes: u64,
        caption: Option<String>,
    },
    /// 17. Typed Audio Track Card
    Audio {
        file_id: String,
        duration_secs: u32,
        title: Option<String>,
        performer: Option<String>,
        mime_type: String,
        size_bytes: u64,
        playback_position_secs: f32,
        is_playing: bool,
        playback_speed: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
    },
    /// 18. Typed Sticker Card (borderless transparent framing)
    Sticker {
        file_id: String,
        emoji: String,
        width: u32,
        height: u32,
        is_animated: bool,
        is_video: bool,
    },
    /// 19. Typed Animation / GIF Card
    Animation {
        file_id: String,
        width: u32,
        height: u32,
        duration_secs: u32,
        mime_type: String,
        caption: Option<String>,
    },
    /// 20. Typed Contact Card
    Contact {
        phone_number: String,
        first_name: String,
        last_name: Option<String>,
        user_id: Option<u64>,
    },
    /// 21. Typed Live Location Card (pulsing LIVE badge + heading + expiry countdown)
    LiveLocation {
        latitude: f64,
        longitude: f64,
        heading: Option<u16>,
        live_period_seconds: u32,
        expires_at_ms: Option<i64>,
    },
    /// 22. Typed Venue Card (location + venue title/address/provider)
    Venue {
        latitude: f64,
        longitude: f64,
        title: String,
        address: String,
        provider: Option<String>,
        venue_id: Option<String>,
    },
    /// 23. Typed WebPage Preview Card
    WebPage {
        url: String,
        display_url: Option<String>,
        site_name: Option<String>,
        title: Option<String>,
        description: Option<String>,
        image_file_id: Option<String>,
        has_instant_view: bool,
    },
    /// 24. Typed Animated Dice / Dart / Slot Card (server-rolled value)
    Dice {
        emoji: String,
        value: u8,
    },
    /// 25. Typed Interactive Checklist / Todo Card
    Todo(gpui_telegram_proto::cards::TodoCard),
    /// 26. Typed Safe Structured HtmlWidget Card Preview
    HtmlWidget {
        html: String,
        title: Option<String>,
        height: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessageItemModel {
    pub id: u64,
    pub sender_id: u64,
    pub sender_name: String,
    pub avatar_initials: String,
    pub avatar_color: u32,
    pub direction: MessageDirection,
    pub timestamp: String,
    pub delivery_status: DeliveryStatus,
    pub reply_to: Option<ReplyReference>,
    pub reactions: Vec<ReactionItem>,
    pub content: MessageContent,
    pub bot_keyboard: Option<Vec<Vec<InlineKeyboardButton>>>,
    pub is_pinned: bool,
}

impl MessageItemModel {
    pub fn is_outgoing(&self) -> bool {
        self.direction == MessageDirection::Outgoing
    }

    pub fn is_local_only(&self) -> bool {
        matches!(
            self.content,
            MessageContent::LocalBotAssistCard(_)
                | MessageContent::AgentPlanCard(_)
                | MessageContent::ContextCompactionMarker(_)
        ) || self.id >= BOT_ASSIST_LOCAL_MSG_ID_BASE
    }

    pub fn toggle_reaction(&mut self, emoji: &str) {
        if let Some(pos) = self.reactions.iter().position(|r| r.emoji == emoji) {
            if self.reactions[pos].user_reacted {
                self.reactions[pos].user_reacted = false;
                self.reactions[pos].count = self.reactions[pos].count.saturating_sub(1);
                if self.reactions[pos].count == 0 {
                    self.reactions.remove(pos);
                }
            } else {
                self.reactions[pos].user_reacted = true;
                self.reactions[pos].count += 1;
            }
        } else {
            self.reactions.push(ReactionItem {
                emoji: emoji.to_string(),
                count: 1,
                user_reacted: true,
            });
        }
    }
}
