//! Rich structured attachment cards, semantic signal taxonomy, contextual vector icon keys,
//! validated link allowlists (`https://` + `fabushi://`), and canonical action labels for
//! Fabushi Proactive Intelligence Feed v2 (`fabushi_harness::feed`).

use std::collections::HashSet;

use chrono::{Datelike, Local, TimeZone, Timelike, Utc};
use serde::{Deserialize, Serialize};

use crate::feed::types::FeedActionKind;
use crate::security::policy::SafeHttpPolicy;

const HOUR_MS: i64 = 60 * 60 * 1000;
const DAY_MS: i64 = 24 * HOUR_MS;
const MAX_ATTACHMENT_CARDS_PER_POST: usize = 4;
const MAX_CHECKLIST_ITEMS: usize = 10;
const MAX_DEEP_LINK_SEGMENT_LEN: usize = 128;

/// High-level semantic category describing why a proactive feed item exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedSignalKind {
    Deadline,
    PolicyChange,
    ActionRequired,
    WorkflowAlert,
    ThreadFollowup,
    ConnectorHealth,
    #[default]
    DigestBriefing,
}

impl FeedSignalKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Deadline => "deadline",
            Self::PolicyChange => "policy_change",
            Self::ActionRequired => "action_required",
            Self::WorkflowAlert => "workflow_alert",
            Self::ThreadFollowup => "thread_followup",
            Self::ConnectorHealth => "connector_health",
            Self::DigestBriefing => "digest_briefing",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "deadline" | "deadline_alert" | "expiration" | "renewal" | "reminder" => Self::Deadline,
            "policy_change" | "policy" | "billing" | "security_notice" | "compliance" => {
                Self::PolicyChange
            }
            "action_required" | "action" | "approval" | "checkpoint" | "blocker" => {
                Self::ActionRequired
            }
            "workflow_alert" | "workflow" | "cron_failure" | "job_failure" | "automation" => {
                Self::WorkflowAlert
            }
            "thread_followup" | "thread" | "followup" | "follow_up" | "conversation" => {
                Self::ThreadFollowup
            }
            "connector_health" | "connector" | "oauth" | "integration" | "auth_alert" => {
                Self::ConnectorHealth
            }
            _ => Self::DigestBriefing,
        }
    }
}

/// Urgency / impact severity governing ranking priority and visual accent tone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedSeverity {
    Info,
    #[default]
    Normal,
    High,
    Urgent,
}

impl FeedSeverity {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Urgent => "urgent",
            Self::High => "high",
            Self::Normal => "normal",
            Self::Info => "info",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "urgent" | "critical" | "p0" => Self::Urgent,
            "high" | "important" | "warning" | "p1" => Self::High,
            "info" | "low" | "fyi" => Self::Info,
            _ => Self::Normal,
        }
    }
}

/// Contextual vector icon badge key rendered in the left gutter of Desktop feed items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedIconKind {
    CloudServer,
    ShieldPolicy,
    BillingCard,
    CalendarDeadline,
    WorkflowAlert,
    GitDeploy,
    MailNotice,
    BotThread,
    MarketNews,
    ChecklistTask,
    SecurityKey,
    #[default]
    SparkleInsight,
}

impl FeedIconKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::CloudServer => "cloud_server",
            Self::ShieldPolicy => "shield_policy",
            Self::BillingCard => "billing_card",
            Self::CalendarDeadline => "calendar_deadline",
            Self::WorkflowAlert => "workflow_alert",
            Self::GitDeploy => "git_deploy",
            Self::MailNotice => "mail_notice",
            Self::BotThread => "bot_thread",
            Self::MarketNews => "market_news",
            Self::ChecklistTask => "checklist_task",
            Self::SecurityKey => "security_key",
            Self::SparkleInsight => "sparkle_insight",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "cloud_server" | "cloud" | "server" | "box" | "infra" | "vm" => Self::CloudServer,
            "shield_policy" | "shield" | "policy" | "compliance" | "privacy" => Self::ShieldPolicy,
            "billing_card" | "billing" | "payment" | "invoice" | "card" | "subscription" => {
                Self::BillingCard
            }
            "calendar_deadline" | "calendar" | "deadline" | "clock" | "schedule" => {
                Self::CalendarDeadline
            }
            "workflow_alert" | "workflow" | "alert" | "cron" | "automation" => Self::WorkflowAlert,
            "git_deploy" | "git" | "github" | "deploy" | "release" | "ci" => Self::GitDeploy,
            "mail_notice" | "mail" | "email" | "inbox" | "gmail" => Self::MailNotice,
            "bot_thread" | "bot" | "thread" | "chat" | "followup" => Self::BotThread,
            "market_news" | "news" | "market" | "globe" | "research" => Self::MarketNews,
            "checklist_task" | "checklist" | "task" | "kanban" | "todo" => Self::ChecklistTask,
            "security_key" | "key" | "oauth" | "auth" | "token" | "connector" => Self::SecurityKey,
            _ => Self::SparkleInsight,
        }
    }

    /// Infers a contextual vector icon key from legacy emoji `icon` and semantic `signal_kind`.
    pub fn infer_from_legacy_icon_and_kind(icon: &str, kind: FeedSignalKind) -> Self {
        let trimmed = icon.trim();
        let parsed = Self::from_str_lossy(trimmed);
        if parsed != Self::SparkleInsight {
            return parsed;
        }
        match trimmed {
            "☁️" | "🖥️" | "💻" | "📦" | "🐳" => return Self::CloudServer,
            "🛡️" | "⚖️" | "📜" => return Self::ShieldPolicy,
            "💳" | "💰" | "🧾" => return Self::BillingCard,
            "📅" | "📆" | "⏰" | "⏳" => return Self::CalendarDeadline,
            "⚠️" | "🚨" | "⚙️" | "🔧" => return Self::WorkflowAlert,
            "🚀" | "🔀" | "🐙" | "🦀" => return Self::GitDeploy,
            "📧" | "✉️" | "📬" | "📥" => return Self::MailNotice,
            "🤖" | "💬" | "🧵" => return Self::BotThread,
            "📰" | "🌐" | "📡" | "📈" => return Self::MarketNews,
            "✅" | "📋" | "📝" | "☑️" => return Self::ChecklistTask,
            "🔑" | "🔐" | "🔒" | "🔌" => return Self::SecurityKey,
            _ => {}
        }
        match kind {
            FeedSignalKind::Deadline => Self::CalendarDeadline,
            FeedSignalKind::PolicyChange => Self::ShieldPolicy,
            FeedSignalKind::ActionRequired => Self::ChecklistTask,
            FeedSignalKind::WorkflowAlert => Self::WorkflowAlert,
            FeedSignalKind::ThreadFollowup => Self::BotThread,
            FeedSignalKind::ConnectorHealth => Self::SecurityKey,
            FeedSignalKind::DigestBriefing => Self::MarketNews,
        }
    }

    /// Representative legacy emoji matching this vector icon kind.
    pub fn default_emoji(self) -> &'static str {
        match self {
            Self::CloudServer => "🖥️",
            Self::ShieldPolicy => "🛡️",
            Self::BillingCard => "💳",
            Self::CalendarDeadline => "📅",
            Self::WorkflowAlert => "⚠️",
            Self::GitDeploy => "🚀",
            Self::MailNotice => "📬",
            Self::BotThread => "🤖",
            Self::MarketNews => "📰",
            Self::ChecklistTask => "📋",
            Self::SecurityKey => "🔑",
            Self::SparkleInsight => "✨",
        }
    }
}

/// Visual accent tone applied to embedded structured attachment cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedCardTone {
    Critical,
    Soon,
    Warning,
    #[default]
    Info,
    Success,
}

impl FeedCardTone {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::Soon => "soon",
            Self::Warning => "warning",
            Self::Info => "info",
            Self::Success => "success",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "critical" | "urgent" | "danger" | "error" | "red" => Self::Critical,
            "soon" | "upcoming" | "indigo" => Self::Soon,
            "warning" | "warn" | "amber" | "high" => Self::Warning,
            "success" | "ok" | "green" | "resolved" => Self::Success,
            _ => Self::Info,
        }
    }
}

/// Single step inside a [`FeedAttachmentCard::Checklist`] card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedChecklistItem {
    pub label: String,
    #[serde(default)]
    pub done: bool,
}

/// Rich structured attachment widget embedded beneath a feed post body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FeedAttachmentCard {
    Deadline {
        title: String,
        #[serde(default)]
        subtitle: String,
        due_at_ms: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        month_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        day_number: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        weekday_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_label: Option<String>,
        #[serde(default)]
        tone: FeedCardTone,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_url: Option<String>,
    },
    Status {
        badge_label: String,
        title: String,
        #[serde(default)]
        subtitle: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta_left: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta_right: Option<String>,
        #[serde(default)]
        tone: FeedCardTone,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_url: Option<String>,
    },
    Checklist {
        title: String,
        #[serde(default)]
        items: Vec<FeedChecklistItem>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_url: Option<String>,
    },
}

/// Validates an internal `fabushi://` deep-link against the strict allowlist of safe UI routes.
pub fn is_allowed_fabushi_deep_link(url: &str) -> bool {
    let trimmed = url.trim();
    let Some(rest) = trimmed.strip_prefix("fabushi://") else {
        return false;
    };
    if rest.is_empty()
        || rest.contains("..")
        || rest.contains('?')
        || rest.contains('#')
        || rest.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    match rest {
        "settings/providers"
        | "settings/connectors"
        | "settings/billing"
        | "workflows"
        | "feed/brief" => true,
        _ => {
            if let Some(slug) = rest.strip_prefix("chat/") {
                is_safe_route_segment(slug, true)
            } else if let Some(wf_id) = rest.strip_prefix("workflows/") {
                is_safe_route_segment(wf_id, false)
            } else {
                false
            }
        }
    }
}

fn is_safe_route_segment(segment: &str, allow_chat_chars: bool) -> bool {
    if segment.is_empty() || segment.len() > MAX_DEEP_LINK_SEGMENT_LEN || segment.contains('/') {
        return false;
    }
    segment.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '_' | '-' | '.')
            || (allow_chat_chars && matches!(c, ':' | '@'))
    })
}

/// Returns `true` if `url` is either a valid public HTTP(S) URL (passing SSRF checks)
/// OR an allowlisted internal `fabushi://` deep-link.
pub fn is_allowed_feed_link_url(url: &str) -> bool {
    validate_and_normalize_feed_link(url).is_some()
}

/// Validates and normalizes a public HTTP(S) URL or allowlisted internal `fabushi://` deep-link.
pub fn validate_and_normalize_feed_link(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_end_matches(['.', ',', ';', ')', ']', '>', '。', '，', '；', '）']);
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("fabushi://") {
        return is_allowed_fabushi_deep_link(trimmed).then(|| trimmed.to_string());
    }
    let parsed = SafeHttpPolicy::validate_url_syntax(trimmed).ok()?;
    let canonical = parsed.as_str();
    if !browser_policy::is_public_http_url(canonical) {
        return None;
    }
    Some(canonical.to_string())
}

/// Canonical primary CTA button label (prevents LLM-invented strings like "试着改写").
pub fn canonical_action_label(kind: FeedActionKind, prefers_zh: bool) -> &'static str {
    match (kind, prefers_zh) {
        (FeedActionKind::StartNow, true) => "立即开始",
        (FeedActionKind::StartNow, false) => "Start now",
        (FeedActionKind::Discuss, true) => "讨论",
        (FeedActionKind::Discuss, false) => "Discuss",
    }
}

/// Constructs a complete [`FeedAttachmentCard::Deadline`] with calendar badge labels & tone.
pub fn build_deadline_attachment_card(
    title: &str,
    subtitle: &str,
    due_at_ms: i64,
    now_ms: i64,
    action_url: Option<String>,
) -> FeedAttachmentCard {
    let (month_label, day_number, weekday_label, time_label) = format_calendar_parts(due_at_ms);
    let remaining = due_at_ms.saturating_sub(now_ms);
    let tone = if remaining <= 36 * HOUR_MS {
        FeedCardTone::Critical
    } else if remaining <= 7 * DAY_MS {
        FeedCardTone::Soon
    } else {
        FeedCardTone::Info
    };
    FeedAttachmentCard::Deadline {
        title: title.trim().to_string(),
        subtitle: subtitle.trim().to_string(),
        due_at_ms,
        month_label: Some(month_label),
        day_number: Some(day_number),
        weekday_label: Some(weekday_label),
        time_label: Some(time_label),
        tone,
        action_url: action_url.and_then(|u| validate_and_normalize_feed_link(&u)),
    }
}

fn format_calendar_parts(due_at_ms: i64) -> (String, String, String, String) {
    let local_opt = Local.timestamp_millis_opt(due_at_ms).single();
    if let Some(dt) = local_opt {
        return (
            short_month_name(dt.month()).to_string(),
            dt.day().to_string(),
            short_weekday_name(dt.weekday()).to_string(),
            format!("{:02}:{:02}", dt.hour(), dt.minute()),
        );
    }
    let dt = Utc
        .timestamp_millis_opt(due_at_ms)
        .single()
        .unwrap_or_else(Utc::now);
    (
        short_month_name(dt.month()).to_string(),
        dt.day().to_string(),
        short_weekday_name(dt.weekday()).to_string(),
        format!("{:02}:{:02}", dt.hour(), dt.minute()),
    )
}

fn short_month_name(month: u32) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    }
}

fn short_weekday_name(weekday: chrono::Weekday) -> &'static str {
    match weekday {
        chrono::Weekday::Mon => "Mon",
        chrono::Weekday::Tue => "Tue",
        chrono::Weekday::Wed => "Wed",
        chrono::Weekday::Thu => "Thu",
        chrono::Weekday::Fri => "Fri",
        chrono::Weekday::Sat => "Sat",
        chrono::Weekday::Sun => "Sun",
    }
}

/// Validates, normalizes, and bounds attachment cards against link policy and optional URL allowlist.
pub fn sanitize_attachment_cards(
    cards: Vec<FeedAttachmentCard>,
    allowed_urls: Option<&HashSet<String>>,
    now_ms: i64,
) -> Vec<FeedAttachmentCard> {
    let mut out = Vec::new();
    for card in cards {
        if out.len() >= MAX_ATTACHMENT_CARDS_PER_POST {
            break;
        }
        match card {
            FeedAttachmentCard::Deadline {
                title,
                subtitle,
                due_at_ms,
                month_label,
                day_number,
                weekday_label,
                time_label,
                tone,
                action_url,
            } => {
                let title = title.trim().to_string();
                if title.is_empty() || due_at_ms <= 0 {
                    continue;
                }
                let (def_m, def_d, def_w, def_t) = format_calendar_parts(due_at_ms);
                let resolved_tone = if tone == FeedCardTone::Info {
                    let rem = due_at_ms.saturating_sub(now_ms);
                    if rem <= 36 * HOUR_MS {
                        FeedCardTone::Critical
                    } else if rem <= 7 * DAY_MS {
                        FeedCardTone::Soon
                    } else {
                        FeedCardTone::Info
                    }
                } else {
                    tone
                };
                out.push(FeedAttachmentCard::Deadline {
                    title,
                    subtitle: subtitle.trim().to_string(),
                    due_at_ms,
                    month_label: clean_opt(month_label).or(Some(def_m)),
                    day_number: clean_opt(day_number).or(Some(def_d)),
                    weekday_label: clean_opt(weekday_label).or(Some(def_w)),
                    time_label: clean_opt(time_label).or(Some(def_t)),
                    tone: resolved_tone,
                    action_url: sanitize_card_action_url(action_url, allowed_urls),
                });
            }
            FeedAttachmentCard::Status {
                badge_label,
                title,
                subtitle,
                meta_left,
                meta_right,
                tone,
                action_url,
            } => {
                let title = title.trim().to_string();
                if title.is_empty() {
                    continue;
                }
                let badge = badge_label.trim();
                let badge_label = if badge.is_empty() {
                    "状态".to_string()
                } else {
                    badge.to_string()
                };
                out.push(FeedAttachmentCard::Status {
                    badge_label,
                    title,
                    subtitle: subtitle.trim().to_string(),
                    meta_left: clean_opt(meta_left),
                    meta_right: clean_opt(meta_right),
                    tone,
                    action_url: sanitize_card_action_url(action_url, allowed_urls),
                });
            }
            FeedAttachmentCard::Checklist {
                title,
                items,
                action_url,
            } => {
                let title = title.trim().to_string();
                let clean_items: Vec<FeedChecklistItem> = items
                    .into_iter()
                    .filter_map(|it| {
                        let label = it.label.trim().to_string();
                        (!label.is_empty()).then_some(FeedChecklistItem {
                            label,
                            done: it.done,
                        })
                    })
                    .take(MAX_CHECKLIST_ITEMS)
                    .collect();
                if title.is_empty() || clean_items.is_empty() {
                    continue;
                }
                out.push(FeedAttachmentCard::Checklist {
                    title,
                    items: clean_items,
                    action_url: sanitize_card_action_url(action_url, allowed_urls),
                });
            }
        }
    }
    out
}

fn sanitize_card_action_url(
    raw: Option<String>,
    allowed_urls: Option<&HashSet<String>>,
) -> Option<String> {
    let norm = validate_and_normalize_feed_link(raw.as_deref()?)?;
    if norm.starts_with("fabushi://") {
        return Some(norm);
    }
    if let Some(allowlist) = allowed_urls {
        allowlist.contains(&norm).then_some(norm)
    } else {
        Some(norm)
    }
}

fn clean_opt(val: Option<String>) -> Option<String> {
    val.and_then(|s| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    })
}
