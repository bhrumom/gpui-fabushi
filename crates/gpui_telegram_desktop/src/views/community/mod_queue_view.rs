//! Feature BSKY-F29 / F21-Moderation — Bluesky `ModerationScreen` (User Content Filters,
//! Under-18 Adult Lock, 20-Cap Labelers, Muted Words/Tags CRUD, Mutes/Blocks/Mod Lists),
//! 8-Category Ozone `ReportDialog` (`<= 2000` graphemes), Integrated Ozone Moderation Queue
//! Console (5 Queue Tabs, 7 Mod Events, 4-Tier RBAC, AI-Bot AutoMod Signed Audit Trail),
//! and Legacy Community Moderation Console (Mod Queue, AutoMod Rules + Dry-Run, Mod Log).

use std::collections::BTreeMap;

use atproto_core::lexicon::app_bsky::actor::{
    AdultContentPref, ContentLabelPref, MutedWord, MutedWordsPref, Preferences,
};
use atproto_core::lexicon::com_atproto::moderation::{
    CreateReportInput, ModerationReasonType, ReportSubject,
};
use atproto_core::lexicon::tools_ozone::moderation::{
    EmitEventInput, ModEvent, ModEventAcknowledge, ModEventComment, ModEventEscalate,
    ModEventLabel, ModEventReverseTakedown, ModEventTakedown, ModTool, OzoneSubject,
};
use atproto_core::richtext::grapheme_len;
use atproto_core::syntax::Did;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_community::{AutoModEngine, ModPermissionValidator};
use gpui_telegram_proto::community_contracts::{
    ActorKind, AutoModActionKind, AutoModRuleDto, CommunityActorDto, ModActionKind,
    ModActionRequest, ModLogEntryDto, ModQueueItemDto, ModQueueStatus, SubCommunityDto,
    UpdateCommunityRequest, VerifiedTier,
};

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::app_shell::modal_container::{
    macos_modal_backdrop_rgba, macos_modal_card, macos_primary_pill_btn, macos_secondary_pill_btn,
};

use super::actor_profile_view::BSKY_LABELER_SUB_CAP;
use super::shared_widgets::{
    format_relative_time, render_actor_avatar, render_actor_badge_row, render_empty_state,
    render_input_display, render_loading_skeleton, BlueskyPalette,
};
use super::state::{
    ActiveCommunityInput, AutoModRuleDraft, CommunityModal, CommunityPopover, CommunityRoute,
    CommunityWorkspaceAction, ModConsoleTab,
};
use super::workspace::{run_on_community_tokio, CommunityWorkspace};

/// Maximum subscribed ATProto moderation labelers per user (`20`, aligned with `BSKY_LABELER_SUB_CAP`).
pub const BSKY_MODERATION_LABELER_CAP: usize = BSKY_LABELER_SUB_CAP;
/// Exact 4-label adult content filter set in Bluesky `ModerationScreen` (`BSKY-F29`).
pub const BSKY_CONTENT_FILTER_LABELS: [&str; 4] = ["porn", "sexual", "graphic-media", "nudity"];
/// Exact number of report categories in Bluesky/Ozone `ReportDialog` (`BSKY-F29`).
pub const BSKY_REPORT_CATEGORIES_COUNT: usize = 8;
/// Maximum UAX #29 grapheme count for a `com.atproto.moderation.createReport` reason (`BSKY-F29`).
pub const BSKY_REPORT_MAX_REASON_G: usize = 2000;
/// Exact ordered 5-tab Ozone moderation queue status bar (`BSKY-F29`).
pub const BSKY_OZONE_QUEUE_TABS: [&str; 5] = ["Open", "Escalated", "Queued", "Assigned", "Closed"];
/// Canonical 7 Ozone moderation event slugs supported in the integrated Ozone Console (`BSKY-F29`).
pub const BSKY_OZONE_MOD_EVENTS: [&str; 7] = [
    "label",
    "negate",
    "takedown",
    "reverse_takedown",
    "escalate",
    "acknowledge",
    "comment",
];

/// Per-label visibility preference in Bluesky `ModerationScreen` (`app.bsky.actor.defs#contentLabelPref`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BskyLabelVisibilityPref {
    Hide,
    #[default]
    Warn,
    Show,
}

impl BskyLabelVisibilityPref {
    pub const ALL: [Self; 3] = [Self::Hide, Self::Warn, Self::Show];

    pub const fn as_pref_str(self) -> &'static str {
        match self {
            Self::Hide => "hide",
            Self::Warn => "warn",
            Self::Show => "show",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Hide => "Hide",
            Self::Warn => "Warn",
            Self::Show => "Show",
        }
    }
}

/// Muted word or tag rule stored in user moderation preferences (`app.bsky.actor.defs#mutedWord`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BskyMutedWordEntry {
    pub id: String,
    pub value: String,
    pub targets_tags_only: bool,
    pub duration_label: String,
    pub exclude_following: bool,
}

/// Returns `false` strictly when `user_age_years` is known and `< 18` (`BSKY-F29` under-18 adult lock).
pub fn bsky_can_toggle_adult_content(user_age_years: Option<u8>) -> bool {
    !user_age_years.is_some_and(|age| age < 18)
}

/// User-facing Bluesky `ModerationScreen` preferences state (accessible to ALL users).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BskyUserModerationPrefsState {
    pub user_age_years: Option<u8>,
    pub adult_content_enabled: bool,
    pub label_prefs: BTreeMap<String, BskyLabelVisibilityPref>,
    pub subscribed_labelers: Vec<String>,
    pub muted_words: Vec<BskyMutedWordEntry>,
    pub muted_word_draft: String,
    pub muted_word_tags_only_draft: bool,
    pub muted_word_duration_draft: String,
    pub muted_word_exclude_following_draft: bool,
    pub next_muted_word_seq: u64,
}

impl Default for BskyUserModerationPrefsState {
    fn default() -> Self {
        let mut label_prefs = BTreeMap::new();
        for lbl in BSKY_CONTENT_FILTER_LABELS {
            let default_vis = if lbl == "porn" {
                BskyLabelVisibilityPref::Hide
            } else {
                BskyLabelVisibilityPref::Warn
            };
            label_prefs.insert(lbl.to_string(), default_vis);
        }
        Self {
            user_age_years: Some(21),
            adult_content_enabled: false,
            label_prefs,
            subscribed_labelers: vec!["did:web:ozone.ombhrum.com".to_string()],
            muted_words: Vec::new(),
            muted_word_draft: String::new(),
            muted_word_tags_only_draft: false,
            muted_word_duration_draft: "Forever".to_string(),
            muted_word_exclude_following_draft: false,
            next_muted_word_seq: 0,
        }
    }
}

impl BskyUserModerationPrefsState {
    pub fn can_toggle_adult_content(&self) -> bool {
        bsky_can_toggle_adult_content(self.user_age_years)
    }

    /// Updates user age and immediately locks adult content & all 4 adult labels to `Hide` if `< 18`.
    pub fn set_user_age_years(&mut self, age: Option<u8>) {
        self.user_age_years = age;
        if !self.can_toggle_adult_content() {
            self.adult_content_enabled = false;
            for lbl in BSKY_CONTENT_FILTER_LABELS {
                self.label_prefs
                    .insert(lbl.to_string(), BskyLabelVisibilityPref::Hide);
            }
        }
    }

    /// Toggles `adult_content_enabled`; returns `false` and enforces `Hide` lock when user is under 18.
    pub fn set_adult_content_enabled(&mut self, enabled: bool) -> bool {
        if !self.can_toggle_adult_content() {
            self.adult_content_enabled = false;
            for lbl in BSKY_CONTENT_FILTER_LABELS {
                self.label_prefs
                    .insert(lbl.to_string(), BskyLabelVisibilityPref::Hide);
            }
            return false;
        }
        self.adult_content_enabled = enabled;
        if !enabled {
            for lbl in BSKY_CONTENT_FILTER_LABELS {
                self.label_prefs
                    .insert(lbl.to_string(), BskyLabelVisibilityPref::Hide);
            }
        }
        true
    }

    /// Sets visibility for one of the exact 4 `BSKY_CONTENT_FILTER_LABELS`.
    pub fn set_label_pref(&mut self, label: &str, pref: BskyLabelVisibilityPref) -> bool {
        if !BSKY_CONTENT_FILTER_LABELS.contains(&label) {
            return false;
        }
        if !self.can_toggle_adult_content() && pref != BskyLabelVisibilityPref::Hide {
            self.label_prefs
                .insert(label.to_string(), BskyLabelVisibilityPref::Hide);
            return false;
        }
        self.label_prefs.insert(label.to_string(), pref);
        true
    }

    /// Subscribes to a validated labeler DID enforcing `BSKY_MODERATION_LABELER_CAP` (`20`)
    /// with case-insensitive deduplication.
    pub fn subscribe_labeler(&mut self, did: String) -> Result<usize, String> {
        let trimmed = did.trim();
        if trimmed.is_empty() {
            return Err("Labeler DID cannot be empty".to_string());
        }
        if atproto_core::syntax::Did::parse(trimmed).is_err() {
            return Err(format!("Invalid ATProto labeler DID: '{trimmed}'"));
        }
        if self
            .subscribed_labelers
            .iter()
            .any(|d| d.eq_ignore_ascii_case(trimmed))
        {
            return Ok(self.subscribed_labelers.len());
        }
        if self.subscribed_labelers.len() >= BSKY_MODERATION_LABELER_CAP {
            return Err(format!(
                "Cannot subscribe to more than {BSKY_MODERATION_LABELER_CAP} labelers"
            ));
        }
        self.subscribed_labelers.push(trimmed.to_string());
        Ok(self.subscribed_labelers.len())
    }

    /// Removes a subscribed labeler DID.
    pub fn unsubscribe_labeler(&mut self, did: &str) -> bool {
        let before = self.subscribed_labelers.len();
        self.subscribed_labelers
            .retain(|d| !d.eq_ignore_ascii_case(did.trim()));
        self.subscribed_labelers.len() < before
    }

    /// Creates a new muted word or tag entry (CRUD Create).
    pub fn add_muted_word(
        &mut self,
        value: &str,
        targets_tags_only: bool,
        duration_label: &str,
        exclude_following: bool,
    ) -> Result<String, String> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err("Muted word or tag cannot be empty".to_string());
        }
        if grapheme_len(trimmed) > 1000 || trimmed.len() > 10_000 {
            return Err("Muted word exceeds maximum length (1000 graphemes)".to_string());
        }
        if self
            .muted_words
            .iter()
            .any(|w| w.value.eq_ignore_ascii_case(trimmed))
        {
            return Err(format!("'{trimmed}' is already muted"));
        }
        self.next_muted_word_seq = self.next_muted_word_seq.saturating_add(1);
        let id = format!("mw-{}", self.next_muted_word_seq);
        let dur = {
            let d = duration_label.trim();
            if d.is_empty() {
                "Forever".to_string()
            } else {
                d.to_string()
            }
        };
        self.muted_words.push(BskyMutedWordEntry {
            id: id.clone(),
            value: trimmed.to_string(),
            targets_tags_only,
            duration_label: dur,
            exclude_following,
        });
        Ok(id)
    }

    /// Updates an existing muted word entry by `id` (CRUD Update).
    pub fn update_muted_word(
        &mut self,
        id: &str,
        value: &str,
        targets_tags_only: bool,
        duration_label: &str,
        exclude_following: bool,
    ) -> bool {
        let trimmed = value.trim();
        if trimmed.is_empty() || grapheme_len(trimmed) > 1000 || trimmed.len() > 10_000 {
            return false;
        }
        let Some(entry) = self.muted_words.iter_mut().find(|w| w.id == id) else {
            return false;
        };
        entry.value = trimmed.to_string();
        entry.targets_tags_only = targets_tags_only;
        if !duration_label.trim().is_empty() {
            entry.duration_label = duration_label.trim().to_string();
        }
        entry.exclude_following = exclude_following;
        true
    }

    /// Removes a muted word entry by `id` (CRUD Delete).
    pub fn remove_muted_word(&mut self, id: &str) -> bool {
        let before = self.muted_words.len();
        self.muted_words.retain(|w| w.id != id);
        self.muted_words.len() < before
    }
}

/// Exact 8 Bluesky/Ozone moderation report categories (`BSKY-F29`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BskyReportCategory {
    ChildSafety,
    ViolencePhysicalHarm,
    SexualAdultContent,
    HarassmentHate,
    MisleadingImpersonation,
    FakeAccountOrBot,
    #[default]
    SpamRuleBreaking,
    SelfHarmOrOther,
}

impl BskyReportCategory {
    pub const ALL: [BskyReportCategory; BSKY_REPORT_CATEGORIES_COUNT] = [
        Self::ChildSafety,
        Self::ViolencePhysicalHarm,
        Self::SexualAdultContent,
        Self::HarassmentHate,
        Self::MisleadingImpersonation,
        Self::FakeAccountOrBot,
        Self::SpamRuleBreaking,
        Self::SelfHarmOrOther,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::ChildSafety => "Child safety",
            Self::ViolencePhysicalHarm => "Violence & physical harm",
            Self::SexualAdultContent => "Sexual & adult content",
            Self::HarassmentHate => "Harassment & hate",
            Self::MisleadingImpersonation => "Misleading & impersonation",
            Self::FakeAccountOrBot => "Fake account or bot",
            Self::SpamRuleBreaking => "Spam & rule breaking",
            Self::SelfHarmOrOther => "Self-harm or other",
        }
    }

    pub const fn lexicon_reason_type(self) -> &'static str {
        match self {
            Self::ChildSafety | Self::ViolencePhysicalHarm => {
                "com.atproto.moderation.defs#reasonViolation"
            }
            Self::SexualAdultContent => "com.atproto.moderation.defs#reasonSexual",
            Self::HarassmentHate => "com.atproto.moderation.defs#reasonRude",
            Self::MisleadingImpersonation | Self::FakeAccountOrBot => {
                "com.atproto.moderation.defs#reasonMisleading"
            }
            Self::SpamRuleBreaking => "com.atproto.moderation.defs#reasonSpam",
            Self::SelfHarmOrOther => "com.atproto.moderation.defs#reasonOther",
        }
    }

    pub fn includes_fake_bot() -> bool {
        Self::ALL.contains(&Self::FakeAccountOrBot)
    }
}

/// Validates an Ozone report details note against `BSKY_REPORT_MAX_REASON_G` (`2000` UAX #29 graphemes).
pub fn validate_bsky_report_reason(reason: &str) -> Result<(), String> {
    let g = grapheme_len(reason);
    if g > BSKY_REPORT_MAX_REASON_G || reason.len() > 20_000 {
        return Err(format!(
            "Report details exceed maximum {BSKY_REPORT_MAX_REASON_G} graphemes (got {g})"
        ));
    }
    Ok(())
}

/// Interactive state for the 8-category Bluesky/Ozone `ReportDialog` modal (`BSKY-F29`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BskyReportDialogState {
    pub subject_uri: String,
    pub subject_cid: Option<String>,
    pub category: BskyReportCategory,
    pub target_labeler_did: String,
    pub reason: String,
    pub submitting: bool,
}

impl Default for BskyReportDialogState {
    fn default() -> Self {
        Self {
            subject_uri: String::new(),
            subject_cid: None,
            category: BskyReportCategory::SpamRuleBreaking,
            target_labeler_did: "did:web:ozone.ombhrum.com".to_string(),
            reason: String::new(),
            submitting: false,
        }
    }
}

/// Exact 5 ordered Ozone moderation queue tabs (`BSKY-F29`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OzoneQueueTab {
    #[default]
    Open,
    Escalated,
    Queued,
    Assigned,
    Closed,
}

impl OzoneQueueTab {
    pub const ALL: [Self; 5] = [
        Self::Open,
        Self::Escalated,
        Self::Queued,
        Self::Assigned,
        Self::Closed,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Open => BSKY_OZONE_QUEUE_TABS[0],
            Self::Escalated => BSKY_OZONE_QUEUE_TABS[1],
            Self::Queued => BSKY_OZONE_QUEUE_TABS[2],
            Self::Assigned => BSKY_OZONE_QUEUE_TABS[3],
            Self::Closed => BSKY_OZONE_QUEUE_TABS[4],
        }
    }
}

/// All 7 moderation actions supported inside the integrated Ozone Console (`BSKY-F29`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OzoneModEventKind {
    #[default]
    Label,
    Negate,
    Takedown,
    ReverseTakedown,
    Escalate,
    Acknowledge,
    Comment,
}

impl OzoneModEventKind {
    pub const ALL: [Self; 7] = [
        Self::Label,
        Self::Negate,
        Self::Takedown,
        Self::ReverseTakedown,
        Self::Escalate,
        Self::Acknowledge,
        Self::Comment,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Label => BSKY_OZONE_MOD_EVENTS[0],
            Self::Negate => BSKY_OZONE_MOD_EVENTS[1],
            Self::Takedown => BSKY_OZONE_MOD_EVENTS[2],
            Self::ReverseTakedown => BSKY_OZONE_MOD_EVENTS[3],
            Self::Escalate => BSKY_OZONE_MOD_EVENTS[4],
            Self::Acknowledge => BSKY_OZONE_MOD_EVENTS[5],
            Self::Comment => BSKY_OZONE_MOD_EVENTS[6],
        }
    }

    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Label => "Label",
            Self::Negate => "Negate",
            Self::Takedown => "Takedown",
            Self::ReverseTakedown => "Reverse Takedown",
            Self::Escalate => "Escalate",
            Self::Acknowledge => "Acknowledge",
            Self::Comment => "Comment",
        }
    }
}

/// 4-tier Ozone Team RBAC roles (`tools.ozone.team.defs#role*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OzoneTeamRole {
    #[default]
    Admin,
    Moderator,
    Triage,
    Verifier,
}

impl OzoneTeamRole {
    pub const ALL: [Self; 4] = [Self::Admin, Self::Moderator, Self::Triage, Self::Verifier];

    pub const fn role_token(self) -> &'static str {
        match self {
            Self::Admin => "tools.ozone.team.defs#roleAdmin",
            Self::Moderator => "tools.ozone.team.defs#roleModerator",
            Self::Triage => "tools.ozone.team.defs#roleTriage",
            Self::Verifier => "tools.ozone.team.defs#roleVerifier",
        }
    }

    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Admin => "Admin",
            Self::Moderator => "Moderator",
            Self::Triage => "Triage",
            Self::Verifier => "Verifier",
        }
    }
}

/// Enforces Ozone RBAC takedown guard: strictly `false` for `Triage` and `Verifier` (`BSKY-F29`).
pub fn ozone_role_can_takedown(role: OzoneTeamRole) -> bool {
    matches!(role, OzoneTeamRole::Admin | OzoneTeamRole::Moderator)
}

/// Validates an ATProto/Ozone label value (`1..=128` lowercase ASCII `[a-z0-9-]`).
pub fn validate_ozone_label_value(val: &str) -> Result<(), String> {
    if val.is_empty() || val.len() > 128 {
        return Err(format!(
            "Ozone label value length {} must be in 1..=128 bytes",
            val.len()
        ));
    }
    if !val
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(format!(
            "Ozone label value '{val}' must contain only lowercase ASCII [a-z0-9-]"
        ));
    }
    Ok(())
}

/// Validates an Ozone moderation event against both RBAC role permissions and label syntax (`BSKY-F29`).
pub fn validate_ozone_mod_event_for_role(
    role: OzoneTeamRole,
    kind: OzoneModEventKind,
    label_val: Option<&str>,
) -> Result<(), String> {
    if matches!(
        kind,
        OzoneModEventKind::Takedown | OzoneModEventKind::ReverseTakedown
    ) && !ozone_role_can_takedown(role)
    {
        return Err(format!(
            "Ozone role {} ({}) is not permitted to emit {}",
            role.display_label(),
            role.role_token(),
            kind.slug()
        ));
    }
    if matches!(kind, OzoneModEventKind::Label | OzoneModEventKind::Negate) {
        let val = label_val
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("Label value is required for Ozone {} event", kind.slug()))?;
        validate_ozone_label_value(val)?;
    } else if let Some(val) = label_val.filter(|s| !s.is_empty()) {
        validate_ozone_label_value(val)?;
    }
    Ok(())
}

/// Single Ozone moderation audit row capturing human and AI-Bot signed labeling events (`BSKY-F29`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OzoneAuditEventRow {
    pub id: u64,
    pub subject_uri: String,
    pub event_kind: OzoneModEventKind,
    pub label_val: Option<String>,
    pub actor_did: String,
    pub actor_handle: String,
    pub is_ai_bot_labeler: bool,
    pub bot_model_or_rule: Option<String>,
    pub signature_verified: bool,
    pub comment: String,
    pub created_at_ms: i64,
}

/// Queue row for an ATProto subject under review inside the integrated Ozone Console (`BSKY-F29`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OzoneQueueSubjectRow {
    pub subject_uri: String,
    pub subject_handle: String,
    pub status_tab: OzoneQueueTab,
    pub priority_score: u8,
    pub active_labels: Vec<String>,
    pub assigned_to: Option<String>,
    pub report_count: u32,
}

/// Live client state for the integrated Ozone Moderation Queue Console (`BSKY-F29`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BskyOzoneConsoleState {
    pub active_queue_tab: OzoneQueueTab,
    pub active_role: OzoneTeamRole,
    pub selected_subject_uri: Option<String>,
    pub subjects: Vec<OzoneQueueSubjectRow>,
    pub audit_events: Vec<OzoneAuditEventRow>,
    pub label_val_draft: String,
    pub comment_draft: String,
    pub next_event_id: u64,
    pub error: Option<String>,
}

impl Default for BskyOzoneConsoleState {
    fn default() -> Self {
        let subjects = vec![
            OzoneQueueSubjectRow {
                subject_uri: "at://did:plc:suspiciousbot0000001/app.bsky.feed.post/3lk00001"
                    .to_string(),
                subject_handle: "undisclosed-promo.ombhrum.com".to_string(),
                status_tab: OzoneQueueTab::Open,
                priority_score: 88,
                active_labels: vec!["spam".to_string()],
                assigned_to: None,
                report_count: 3,
            },
            OzoneQueueSubjectRow {
                subject_uri: "at://did:plc:impersonator0000002/app.bsky.actor.profile/self"
                    .to_string(),
                subject_handle: "fake-verifier.ombhrum.com".to_string(),
                status_tab: OzoneQueueTab::Escalated,
                priority_score: 95,
                active_labels: vec!["impersonation".to_string()],
                assigned_to: Some("did:web:ozone.ombhrum.com".to_string()),
                report_count: 5,
            },
            OzoneQueueSubjectRow {
                subject_uri: "at://did:plc:creator000000000003/app.bsky.feed.post/3lk00003"
                    .to_string(),
                subject_handle: "studio-author.ombhrum.com".to_string(),
                status_tab: OzoneQueueTab::Queued,
                priority_score: 42,
                active_labels: Vec::new(),
                assigned_to: None,
                report_count: 1,
            },
            OzoneQueueSubjectRow {
                subject_uri: "at://did:plc:assigned00000000004/app.bsky.feed.post/3lk00004"
                    .to_string(),
                subject_handle: "thread-review.ombhrum.com".to_string(),
                status_tab: OzoneQueueTab::Assigned,
                priority_score: 64,
                active_labels: vec!["sexual".to_string()],
                assigned_to: Some("did:plc:leadmod000000000001".to_string()),
                report_count: 2,
            },
            OzoneQueueSubjectRow {
                subject_uri: "at://did:plc:ferrisbot0000000005/app.bsky.feed.post/3lk00005"
                    .to_string(),
                subject_handle: "ferris-bot.ombhrum.com".to_string(),
                status_tab: OzoneQueueTab::Closed,
                priority_score: 12,
                active_labels: vec!["creation-approved".to_string()],
                assigned_to: Some("did:web:ozone.ombhrum.com".to_string()),
                report_count: 0,
            },
        ];
        let audit_events = vec![
            OzoneAuditEventRow {
                id: 102,
                subject_uri: "at://did:plc:suspiciousbot0000001/app.bsky.feed.post/3lk00001"
                    .to_string(),
                event_kind: OzoneModEventKind::Label,
                label_val: Some("spam".to_string()),
                actor_did: "did:plc:automodbot0000000001".to_string(),
                actor_handle: "ozone-automod-bot.ombhrum.com".to_string(),
                is_ai_bot_labeler: true,
                bot_model_or_rule: Some(
                    "Fabushi-AutoMod-v2 · rule:undisclosed-bot-spam".to_string(),
                ),
                signature_verified: true,
                comment: "AI-Bot AutoMod signed label (Ed25519 verified)".to_string(),
                created_at_ms: 1_767_225_600_000,
            },
            OzoneAuditEventRow {
                id: 101,
                subject_uri: "at://did:plc:ferrisbot0000000005/app.bsky.feed.post/3lk00005"
                    .to_string(),
                event_kind: OzoneModEventKind::Acknowledge,
                label_val: Some("creation-approved".to_string()),
                actor_did: "did:web:ozone.ombhrum.com".to_string(),
                actor_handle: "ozone.ombhrum.com".to_string(),
                is_ai_bot_labeler: false,
                bot_model_or_rule: None,
                signature_verified: true,
                comment: "Verified AI-Bot creation publication".to_string(),
                created_at_ms: 1_767_222_000_000,
            },
        ];
        Self {
            active_queue_tab: OzoneQueueTab::Open,
            active_role: OzoneTeamRole::Admin,
            selected_subject_uri: Some(subjects[0].subject_uri.clone()),
            subjects,
            audit_events,
            label_val_draft: String::new(),
            comment_draft: String::new(),
            next_event_id: 103,
            error: None,
        }
    }
}

impl BskyOzoneConsoleState {
    /// Returns `true` when at least one verified AI-Bot labeler audit row is visible (`BSKY-F29`).
    pub fn has_ai_bot_audit_trail(&self) -> bool {
        self.audit_events
            .iter()
            .any(|ev| ev.is_ai_bot_labeler && ev.signature_verified)
    }

    /// Returns queue subjects matching the currently selected `OzoneQueueTab`.
    pub fn filtered_subjects(&self) -> Vec<&OzoneQueueSubjectRow> {
        self.subjects
            .iter()
            .filter(|s| s.status_tab == self.active_queue_tab)
            .collect()
    }

    /// Validates RBAC & label syntax, updates queue subject state, and appends a signed audit row.
    pub fn emit_event(
        &mut self,
        role: OzoneTeamRole,
        subject_uri: String,
        kind: OzoneModEventKind,
        label_val: Option<String>,
        comment: String,
    ) -> Result<&OzoneAuditEventRow, String> {
        let clean_uri = subject_uri.trim().to_string();
        if clean_uri.is_empty() {
            return Err("Ozone subject URI cannot be empty".to_string());
        }
        let clean_label = label_val
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        validate_ozone_mod_event_for_role(role, kind, clean_label.as_deref())?;

        if let Some(subj) = self
            .subjects
            .iter_mut()
            .find(|s| s.subject_uri == clean_uri)
        {
            match kind {
                OzoneModEventKind::Label => {
                    if let Some(ref lbl) = clean_label {
                        if !subj.active_labels.iter().any(|l| l == lbl) {
                            subj.active_labels.push(lbl.clone());
                        }
                    }
                }
                OzoneModEventKind::Negate => {
                    if let Some(ref lbl) = clean_label {
                        subj.active_labels.retain(|l| l != lbl);
                    }
                }
                OzoneModEventKind::Takedown => {
                    subj.status_tab = OzoneQueueTab::Closed;
                    if !subj.active_labels.iter().any(|l| l == "takedown") {
                        subj.active_labels.push("takedown".to_string());
                    }
                }
                OzoneModEventKind::ReverseTakedown => {
                    subj.status_tab = OzoneQueueTab::Open;
                    subj.active_labels.retain(|l| l != "takedown");
                }
                OzoneModEventKind::Escalate => {
                    subj.status_tab = OzoneQueueTab::Escalated;
                    subj.priority_score = subj.priority_score.max(90);
                }
                OzoneModEventKind::Acknowledge => {
                    subj.status_tab = OzoneQueueTab::Closed;
                }
                OzoneModEventKind::Comment => {}
            }
        } else {
            let mut active_labels = Vec::new();
            if kind == OzoneModEventKind::Label {
                if let Some(ref lbl) = clean_label {
                    active_labels.push(lbl.clone());
                }
            }
            let status_tab = match kind {
                OzoneModEventKind::Escalate => OzoneQueueTab::Escalated,
                OzoneModEventKind::Takedown | OzoneModEventKind::Acknowledge => {
                    OzoneQueueTab::Closed
                }
                _ => OzoneQueueTab::Open,
            };
            self.subjects.insert(
                0,
                OzoneQueueSubjectRow {
                    subject_uri: clean_uri.clone(),
                    subject_handle: clean_uri.clone(),
                    status_tab,
                    priority_score: 70,
                    active_labels,
                    assigned_to: None,
                    report_count: 1,
                },
            );
        }

        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(1_767_225_600_000);
        let id = self.next_event_id;
        self.next_event_id = self.next_event_id.saturating_add(1);
        let row = OzoneAuditEventRow {
            id,
            subject_uri: clean_uri,
            event_kind: kind,
            label_val: clean_label,
            actor_did: "did:web:ozone.ombhrum.com".to_string(),
            actor_handle: format!("ozone-{}", role.display_label().to_ascii_lowercase()),
            is_ai_bot_labeler: false,
            bot_model_or_rule: None,
            signature_verified: true,
            comment: if comment.trim().is_empty() {
                format!("Ozone {} emitted by {}", kind.slug(), role.display_label())
            } else {
                comment.trim().to_string()
            },
            created_at_ms: now_ms,
        };
        self.error = None;
        self.audit_events.insert(0, row);
        Ok(&self.audit_events[0])
    }
}

/// Validates an AutoMod regex pattern directly via [`AutoModEngine::validate_regex`],
/// sharing the exact `regex::RegexBuilder` 64 KiB NFA/DFA limits used during evaluation.
pub fn validate_automod_regex_syntax(pattern: &str) -> Result<(), String> {
    AutoModEngine::validate_regex(pattern)
}

fn automod_action_label(action: AutoModActionKind, lang: &str) -> &'static str {
    match action {
        AutoModActionKind::FlagForReview => tr_str(lang, "送审队列 (Queue)", "Queue / Flag"),
        AutoModActionKind::Remove => tr_str(lang, "自动移除 (Remove)", "Remove"),
        AutoModActionKind::AssignFlair => tr_str(lang, "自动标签 (Flair)", "Assign Flair"),
        AutoModActionKind::AutoReply => tr_str(lang, "自动回复 (Reply)", "Auto Reply"),
        AutoModActionKind::Approve => tr_str(lang, "自动通过 (Approve)", "Approve"),
    }
}

fn mod_action_badge_color(action: ModActionKind, pal: &TdesktopThemePalette) -> u32 {
    match action {
        ModActionKind::Approve | ModActionKind::UnbanActor | ModActionKind::UnmuteActor => 0x10B981,
        ModActionKind::Remove | ModActionKind::BanActor => pal.danger,
        ModActionKind::Lock | ModActionKind::MuteActor => 0xF59E0B,
        ModActionKind::Pin | ModActionKind::Distinguish | ModActionKind::PromoteMod => pal.accent,
        _ => pal.text_secondary,
    }
}

impl CommunityWorkspace {
    /// Returns all communities where the active Human or Bot identity holds moderator rights.
    pub fn moderated_communities(&self) -> Vec<SubCommunityDto> {
        let mut out: Vec<SubCommunityDto> = self
            .state
            .communities
            .iter()
            .filter(|c| ModPermissionValidator::can_moderate(c.viewer_role))
            .cloned()
            .collect();
        if let Some(ref mc) = self.state.mod_community {
            if ModPermissionValidator::can_moderate(mc.viewer_role)
                && !out.iter().any(|c| c.slug.eq_ignore_ascii_case(&mc.slug))
            {
                out.insert(0, mc.clone());
            }
        }
        out
    }

    /// Returns `true` if the active identity holds moderator permissions for the specific `slug`.
    pub fn can_moderate_community_slug(&self, slug: &str) -> bool {
        let target = slug.trim();
        if target.is_empty() {
            return false;
        }
        if let Some(ref mc) = self.state.mod_community {
            if mc.slug.eq_ignore_ascii_case(target) {
                return ModPermissionValidator::can_moderate(mc.viewer_role);
            }
        }
        if let Some(ref det) = self.state.community_detail {
            if det.community.slug.eq_ignore_ascii_case(target) {
                return ModPermissionValidator::can_moderate(det.community.viewer_role);
            }
        }
        if let Some(c) = self
            .state
            .communities
            .iter()
            .find(|c| c.slug.eq_ignore_ascii_case(target))
        {
            return ModPermissionValidator::can_moderate(c.viewer_role);
        }
        false
    }

    /// Returns `true` if the active identity can moderate the currently selected `mod_slug`.
    pub fn can_moderate_active_mod_community(&self) -> bool {
        if let Some(ref slug) = self.state.mod_slug {
            return self.can_moderate_community_slug(slug);
        }
        if let Some(ref mc) = self.state.mod_community {
            return ModPermissionValidator::can_moderate(mc.viewer_role);
        }
        false
    }

    pub fn set_mod_tab(&mut self, tab: ModConsoleTab, cx: &mut Context<Self>) {
        if self.state.mod_tab != tab {
            self.state.mod_tab = tab;
            cx.notify();
        }
    }

    pub fn set_mod_status_filter(
        &mut self,
        status: Option<ModQueueStatus>,
        cx: &mut Context<Self>,
    ) {
        if self.state.mod_status_filter != status {
            self.state.mod_status_filter = status;
            if let Some(slug) = self.state.mod_slug.clone() {
                self.load_mod_queue(slug, cx);
            } else {
                cx.notify();
            }
        }
    }

    /// Executes a typed moderation action with strict `target_kind` enforcement and
    /// refreshes both Mod Queue and Mod Logs on completion.
    pub fn execute_mod_console_action(
        &mut self,
        slug: String,
        action: ModActionKind,
        target_kind: String,
        target_id: String,
        queue_item_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.language_id.clone();
        if !self.can_moderate_community_slug(&slug) {
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: tr_str(
                        &lang,
                        "你当前身份没有该社区的版主权限",
                        "Active identity does not have moderator permissions for this community",
                    )
                    .to_string(),
                    is_error: true,
                },
                cx,
            );
            return;
        }
        let reason = {
            let r = self.state.mod_reason_draft.trim().to_string();
            if r.is_empty() {
                Some(format!("Moderation action: {}", action.as_str()))
            } else {
                Some(r)
            }
        };
        let flair = if matches!(action, ModActionKind::SetPostFlair | ModActionKind::SetUserFlair) {
            let f = self.state.mod_flair_draft.trim().to_string();
            if f.is_empty() {
                self.emit_action(
                    CommunityWorkspaceAction::ShowToast {
                        text: tr_str(&lang, "请先填写目标 Flair 文本", "Enter flair text first")
                            .to_string(),
                        is_error: true,
                    },
                    cx,
                );
                return;
            }
            Some(f)
        } else {
            None
        };
        let target_kind_cb = target_kind.clone();
        let target_id_cb = target_id.clone();
        let flair_cb = flair.clone();
        let queue_item_id_cb = queue_item_id.clone();
        let req = ModActionRequest {
            action,
            target_kind,
            target_id,
            reason,
            flair,
            queue_item_id,
        };
        let my_actor_gen = self.state.actor_switch_gen;
        let submitter_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let reload_slug = slug.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.execute_mod_action(&slug, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != submitter_actor_id
                {
                    if res.as_ref().is_ok_and(Result::is_ok) {
                        let on_mod_queue = matches!(this.state.route, CommunityRoute::ModQueue(_));
                        this.reconcile_mod_action_caches_and_routes(
                            &reload_slug,
                            action,
                            &target_kind_cb,
                            &target_id_cb,
                            flair_cb.as_deref(),
                            queue_item_id_cb.as_deref(),
                            on_mod_queue,
                            cx,
                        );
                    }
                    return;
                }
                let lang = this.language_id.clone();
                match res {
                    Ok(Ok(_)) => {
                        this.state.mod_reason_draft.clear();
                        this.state.mod_flair_draft.clear();
                        this.reconcile_mod_action_caches_and_routes(
                            &reload_slug,
                            action,
                            &target_kind_cb,
                            &target_id_cb,
                            flair_cb.as_deref(),
                            queue_item_id_cb.as_deref(),
                            true,
                            cx,
                        );
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: tr_str(&lang, "审核操作已执行", "Moderation action applied")
                                    .to_string(),
                                is_error: false,
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: e.to_string(),
                                is_error: true,
                            },
                            cx,
                        );
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl CommunityWorkspace {
    /// Validates and appends a new declarative [`AutoModRuleDto`] to the active moderated community.
    pub fn submit_add_automod_rule(&mut self, cx: &mut Context<Self>) {
        if self.state.automod_draft.saving {
            return;
        }
        let lang = self.language_id.as_str();
        if !self.can_moderate_active_mod_community() {
            self.state.automod_draft.error = Some(
                tr_str(lang, "无版主权限，无法编辑 AutoMod 规则", "Moderator permissions required")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let Some(comm) = self.state.mod_community.clone() else {
            self.state.automod_draft.error = Some(
                tr_str(lang, "请先选择要管理的社区", "Select a community first").to_string(),
            );
            cx.notify();
            return;
        };
        let draft = &self.state.automod_draft;
        let name = draft.name.trim().to_string();
        if name.is_empty() {
            self.state.automod_draft.error = Some(
                tr_str(lang, "规则名称不能为空", "Rule name cannot be empty").to_string(),
            );
            cx.notify();
            return;
        }
        let regex_pattern = {
            let pat = draft.regex_pattern.trim().to_string();
            if pat.is_empty() {
                None
            } else {
                if let Err(err) = validate_automod_regex_syntax(&pat) {
                    self.state.automod_draft.error = Some(err);
                    cx.notify();
                    return;
                }
                Some(pat)
            }
        };
        let keywords: Vec<String> = draft
            .keywords
            .split([',', '，', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        let min_author_karma = {
            let raw = draft.min_karma.trim();
            if raw.is_empty() {
                None
            } else {
                match raw.parse::<i64>() {
                    Ok(v) => Some(v),
                    Err(_) => {
                        self.state.automod_draft.error = Some(
                            tr_str(
                                lang,
                                "最低 Karma 必须是有效整数",
                                "Min karma must be a valid integer",
                            )
                            .to_string(),
                        );
                        cx.notify();
                        return;
                    }
                }
            }
        };
        let max_links = {
            let raw = draft.max_links.trim();
            if raw.is_empty() {
                None
            } else {
                match raw.parse::<usize>() {
                    Ok(v) => Some(v),
                    Err(_) => {
                        self.state.automod_draft.error = Some(
                            tr_str(
                                lang,
                                "最大链接数必须是非负整数",
                                "Max links must be a non-negative integer",
                            )
                            .to_string(),
                        );
                        cx.notify();
                        return;
                    }
                }
            }
        };
        if keywords.is_empty()
            && regex_pattern.is_none()
            && min_author_karma.is_none()
            && max_links.is_none()
        {
            self.state.automod_draft.error = Some(
                tr_str(
                    lang,
                    "请至少设置一个触发条件（关键词、正则、最低 Karma 或最大链接数）",
                    "Specify at least one trigger (keywords, regex, min karma, or max links)",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let next_priority = (comm.automod_rules.len() as i32 + 1) * 10;
        let assign_flair = Some(draft.assign_flair.trim().to_string()).filter(|s| !s.is_empty());
        let auto_reply_template =
            Some(draft.auto_reply_template.trim().to_string()).filter(|s| !s.is_empty());
        let new_rule = AutoModRuleDto {
            rule_id: format!("am_{}_{}", comm.slug, now_ms),
            community_id: comm.community_id.clone(),
            name,
            enabled: true,
            priority: next_priority,
            keywords,
            regex_pattern,
            min_author_karma,
            min_account_age_secs: None,
            max_links,
            block_duplicate_spam: false,
            apply_to_bots: draft.apply_to_bots,
            apply_to_humans: draft.apply_to_humans,
            action: draft.action,
            assign_flair,
            auto_reply_template,
            created_at_ms: now_ms,
        };
        let slug = comm.slug.clone();
        let slug_key = slug.to_ascii_lowercase();
        let mut next_rules = comm.automod_rules.clone();
        next_rules.push(new_rule);
        self.state
            .automod_last_synced
            .entry(slug_key)
            .or_insert_with(|| comm.automod_rules.clone());
        self.state.patch_community_automod_rules(&slug, &next_rules);
        self.persist_automod_rules(slug, true, cx);
    }

    pub fn toggle_automod_rule_enabled(&mut self, rule_id: String, cx: &mut Context<Self>) {
        if !self.can_moderate_active_mod_community() {
            return;
        }
        let Some((slug, prev_rules)) = self
            .state
            .mod_community
            .as_ref()
            .map(|c| (c.slug.clone(), c.automod_rules.clone()))
        else {
            return;
        };
        let slug_key = slug.to_ascii_lowercase();
        let mut next_rules = prev_rules.clone();
        for r in &mut next_rules {
            if r.rule_id == rule_id {
                r.enabled = !r.enabled;
            }
        }
        self.state
            .automod_last_synced
            .entry(slug_key)
            .or_insert(prev_rules);
        self.state.patch_community_automod_rules(&slug, &next_rules);
        self.persist_automod_rules(slug, false, cx);
    }

    pub fn delete_automod_rule(&mut self, rule_id: String, cx: &mut Context<Self>) {
        if !self.can_moderate_active_mod_community() {
            return;
        }
        let Some((slug, prev_rules)) = self
            .state
            .mod_community
            .as_ref()
            .map(|c| (c.slug.clone(), c.automod_rules.clone()))
        else {
            return;
        };
        let slug_key = slug.to_ascii_lowercase();
        let mut next_rules = prev_rules.clone();
        next_rules.retain(|r| r.rule_id != rule_id);
        self.state
            .automod_last_synced
            .entry(slug_key)
            .or_insert(prev_rules);
        self.state.patch_community_automod_rules(&slug, &next_rules);
        self.persist_automod_rules(slug, false, cx);
    }

    fn persist_automod_rules(&mut self, slug: String, reset_draft: bool, cx: &mut Context<Self>) {
        let slug_key = slug.to_ascii_lowercase();
        if reset_draft {
            self.state.automod_reset_draft_pending.insert(slug_key.clone());
        }
        if self.state.automod_in_flight.contains_key(&slug_key) {
            self.state.automod_dirty.insert(slug_key);
            if self
                .state
                .mod_slug
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(&slug))
            {
                self.state.automod_draft.saving = true;
            }
            cx.notify();
            return;
        }
        self.flush_automod_rules_sync(slug, cx);
    }

    fn flush_automod_rules_sync(&mut self, slug: String, cx: &mut Context<Self>) {
        let slug_key = slug.to_ascii_lowercase();
        let Some(rules) = self
            .state
            .mod_community
            .as_ref()
            .filter(|c| c.slug.eq_ignore_ascii_case(&slug))
            .map(|c| c.automod_rules.clone())
            .or_else(|| {
                self.state
                    .find_community(&slug)
                    .map(|c| c.automod_rules.clone())
            })
        else {
            self.state.automod_dirty.remove(&slug_key);
            self.state.automod_reset_draft_pending.remove(&slug_key);
            self.state.automod_last_synced.remove(&slug_key);
            self.state.automod_draft.saving = self
                .state
                .mod_slug
                .as_deref()
                .is_some_and(|s| self.state.automod_in_flight.contains_key(&s.to_ascii_lowercase()));
            cx.notify();
            return;
        };

        self.state.automod_dirty.remove(&slug_key);
        self.state.automod_flight_seq = self.state.automod_flight_seq.wrapping_add(1);
        let my_flight_seq = self.state.automod_flight_seq;
        let entity_entry = self
            .state
            .automod_entity_save_seq
            .entry(slug_key.clone())
            .or_insert(0);
        *entity_entry = entity_entry.wrapping_add(1);
        let my_entity_seq = *entity_entry;
        let my_actor_gen = self.state.actor_switch_gen;
        let submitter_actor_id = self.state.active_actor_id.clone();
        self.state
            .automod_in_flight
            .insert(slug_key.clone(), my_flight_seq);
        if self
            .state
            .mod_slug
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(&slug))
        {
            self.state.automod_draft.saving = true;
            self.state.automod_draft.error = None;
        }

        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let req_slug = slug.clone();
        let req = UpdateCommunityRequest {
            automod_rules: Some(rules),
            ..Default::default()
        };
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.update_community(&req_slug, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                // Fence 1: Actor switch occurred (ABA-proof via actor_switch_gen + actor_id).
                // Never clear another actor's saving state or write submitter's `viewer_role`
                // into `mod_community`, `communities`, or `community_detail`. Gate public
                // `automod_rules` patching on `is_latest_entity_save` + no active in-flight/dirty
                // save for this slug (preventing cross-actor AutoMod ABA & server data loss), while
                // still running Case B reloads whenever loading flags are active.
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != submitter_actor_id
                {
                    if let Ok(Ok(updated)) = res {
                        let is_latest_entity_save = this
                            .state
                            .automod_entity_save_seq
                            .get(&slug_key)
                            .copied()
                            == Some(my_entity_seq);
                        if is_latest_entity_save
                            && !this.state.automod_in_flight.contains_key(&slug_key)
                            && !this.state.automod_dirty.contains(&slug_key)
                        {
                            this.state.automod_rules_gen =
                                this.state.automod_rules_gen.wrapping_add(1);
                            let slug_gen = this
                                .state
                                .automod_rules_gen_by_slug
                                .entry(slug_key.clone())
                                .or_insert(0);
                            *slug_gen = slug_gen.wrapping_add(1);
                            this.state
                                .patch_community_automod_rules(&updated.slug, &updated.automod_rules);
                        }
                        if this.state.communities_loading {
                            this.reload_communities_list(cx);
                        }
                        if this.state.community_loading
                            && matches!(
                                &this.state.route,
                                CommunityRoute::CommunityPage(s) if s.eq_ignore_ascii_case(&slug)
                            )
                        {
                            this.load_community_page(slug.clone(), cx);
                        }
                        if this.state.mod_loading
                            && this
                                .state
                                .mod_slug
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(&slug))
                        {
                            this.load_mod_queue(slug, cx);
                        }
                        if this.state.search_loading
                            && matches!(this.state.route, CommunityRoute::Explore { .. })
                        {
                            let q = this.state.explore_search_draft.trim().to_string();
                            this.execute_search(q, this.state.search_tab, cx);
                        }
                        cx.notify();
                    }
                    return;
                }
                // Fence 2: Flight token ownership.
                if this.state.automod_in_flight.get(&slug_key).copied() != Some(my_flight_seq) {
                    return;
                }
                this.state.automod_in_flight.remove(&slug_key);

                let still_same_slug = this
                    .state
                    .mod_slug
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&slug));
                let is_dirty = this.state.automod_dirty.remove(&slug_key);
                let lang = this.language_id.clone();

                match res {
                    Ok(Ok(updated)) => {
                        this.state.automod_rules_gen =
                            this.state.automod_rules_gen.wrapping_add(1);
                        let slug_gen = this
                            .state
                            .automod_rules_gen_by_slug
                            .entry(slug_key.clone())
                            .or_insert(0);
                        *slug_gen = slug_gen.wrapping_add(1);
                        this.state
                            .automod_last_synced
                            .insert(slug_key.clone(), updated.automod_rules.clone());
                        let effective_rules = if is_dirty {
                            this.state
                                .mod_community
                                .as_ref()
                                .filter(|mc| mc.slug.eq_ignore_ascii_case(&updated.slug))
                                .map(|mc| mc.automod_rules.clone())
                                .or_else(|| {
                                    this.state
                                        .find_community(&updated.slug)
                                        .map(|c| c.automod_rules.clone())
                                })
                                .unwrap_or_else(|| updated.automod_rules.clone())
                        } else {
                            updated.automod_rules.clone()
                        };
                        this.state
                            .patch_community_automod_rules(&updated.slug, &effective_rules);
                        if this.state.automod_reset_draft_pending.remove(&slug_key)
                            && still_same_slug
                        {
                            this.state.automod_draft = AutoModRuleDraft::default();
                            if this.state.active_input.is_automod_input() {
                                this.state.blur_input();
                            }
                        }
                        if is_dirty {
                            // Newer optimistic rule toggles arrived mid-flight: preserve optimistic
                            // `automod_rules` and flush latest snapshot strictly next (even across slug switches).
                            this.flush_automod_rules_sync(slug, cx);
                            return;
                        }
                        this.state.automod_draft.saving = this
                            .state
                            .mod_slug
                            .as_deref()
                            .is_some_and(|s| {
                                this.state
                                    .automod_in_flight
                                    .contains_key(&s.to_ascii_lowercase())
                            });
                        this.state.automod_last_synced.remove(&slug_key);
                        if still_same_slug {
                            let need_seed_mod_comm = this
                                .state
                                .mod_community
                                .as_ref()
                                .is_none_or(|mc| !mc.slug.eq_ignore_ascii_case(&updated.slug));
                            if need_seed_mod_comm {
                                let mut fallback = this
                                    .state
                                    .find_community(&updated.slug)
                                    .cloned()
                                    .unwrap_or(updated);
                                fallback.automod_rules = effective_rules;
                                this.state
                                    .overlay_in_flight_community_mutations(&mut fallback);
                                this.state.mod_community = Some(fallback);
                            }
                            if this.state.mod_loading {
                                this.load_mod_queue(slug.clone(), cx);
                            }
                        }
                        if this.state.communities_loading {
                            this.reload_communities_list(cx);
                        }
                        if this.state.community_loading
                            && matches!(
                                &this.state.route,
                                CommunityRoute::CommunityPage(s) if s.eq_ignore_ascii_case(&slug)
                            )
                        {
                            this.load_community_page(slug, cx);
                        }
                        if this.state.search_loading
                            && matches!(this.state.route, CommunityRoute::Explore { .. })
                        {
                            let q = this.state.explore_search_draft.trim().to_string();
                            this.execute_search(q, this.state.search_tab, cx);
                        }
                        if still_same_slug {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: tr_str(&lang, "AutoMod 规则已更新", "AutoMod rules saved")
                                        .to_string(),
                                    is_error: false,
                                },
                                cx,
                            );
                        }
                    }
                    Ok(Err(e)) => {
                        this.state.automod_dirty.remove(&slug_key);
                        this.state.automod_reset_draft_pending.remove(&slug_key);
                        this.state.automod_draft.saving = this
                            .state
                            .mod_slug
                            .as_deref()
                            .is_some_and(|s| {
                                this.state
                                    .automod_in_flight
                                    .contains_key(&s.to_ascii_lowercase())
                            });
                        if let Some(prev_rules) = this.state.automod_last_synced.remove(&slug_key) {
                            this.state.patch_community_automod_rules(&slug, &prev_rules);
                        }
                        if this.state.mod_loading && still_same_slug {
                            this.load_mod_queue(slug.clone(), cx);
                        }
                        if this.state.communities_loading {
                            this.reload_communities_list(cx);
                        }
                        if this.state.community_loading
                            && matches!(
                                &this.state.route,
                                CommunityRoute::CommunityPage(s) if s.eq_ignore_ascii_case(&slug)
                            )
                        {
                            this.load_community_page(slug, cx);
                        }
                        if this.state.search_loading
                            && matches!(this.state.route, CommunityRoute::Explore { .. })
                        {
                            let q = this.state.explore_search_draft.trim().to_string();
                            this.execute_search(q, this.state.search_tab, cx);
                        }
                        if still_same_slug {
                            this.state.automod_draft.error = Some(e.to_string());
                        }
                    }
                    Err(e) => {
                        this.state.automod_dirty.remove(&slug_key);
                        this.state.automod_reset_draft_pending.remove(&slug_key);
                        this.state.automod_draft.saving = this
                            .state
                            .mod_slug
                            .as_deref()
                            .is_some_and(|s| {
                                this.state
                                    .automod_in_flight
                                    .contains_key(&s.to_ascii_lowercase())
                            });
                        if let Some(prev_rules) = this.state.automod_last_synced.remove(&slug_key) {
                            this.state.patch_community_automod_rules(&slug, &prev_rules);
                        }
                        if this.state.mod_loading && still_same_slug {
                            this.load_mod_queue(slug.clone(), cx);
                        }
                        if this.state.communities_loading {
                            this.reload_communities_list(cx);
                        }
                        if this.state.community_loading
                            && matches!(
                                &this.state.route,
                                CommunityRoute::CommunityPage(s) if s.eq_ignore_ascii_case(&slug)
                            )
                        {
                            this.load_community_page(slug, cx);
                        }
                        if this.state.search_loading
                            && matches!(this.state.route, CommunityRoute::Explore { .. })
                        {
                            let q = this.state.explore_search_draft.trim().to_string();
                            this.execute_search(q, this.state.search_tab, cx);
                        }
                        if still_same_slug {
                            this.state.automod_draft.error = Some(e);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Evaluates the active community's AutoMod rules locally in pure Rust via `AutoModEngine::evaluate`.
    pub fn run_automod_dry_run(&mut self, cx: &mut Context<Self>) {
        let rules = self
            .state
            .mod_community
            .as_ref()
            .map(|c| c.automod_rules.clone())
            .unwrap_or_default();
        let mut sample_actor = self
            .state
            .active_actor()
            .cloned()
            .unwrap_or_else(|| CommunityActorDto {
                actor_id: "u:sample".to_string(),
                linked_user_id: Some(1),
                owner_user_id: None,
                actor_kind: ActorKind::Human,
                handle: "sample_citizen".to_string(),
                display_name: "Sample Citizen".to_string(),
                bio: String::new(),
                location: None,
                website: None,
                avatar_media_id: None,
                banner_media_id: None,
                avatar_shape: "classic".to_string(),
                avatar_color: "blue".to_string(),
                verified_tier: VerifiedTier::None,
                bot_badge: None,
                bot_model: None,
                bot_capabilities: Vec::new(),
                bot_autonomy_mode: Default::default(),
                bot_persona: None,
                post_karma: 10,
                comment_karma: 5,
                awardee_karma: 0,
                followers_count: 1,
                following_count: 1,
                posts_count: 1,
                trust_score: 0.6,
                is_following: false,
                is_muted: false,
                is_blocked: false,
                created_at_ms: 0,
            });
        if self.state.automod_dry_run_is_bot {
            sample_actor.actor_kind = ActorKind::Bot;
            sample_actor.handle = "sample_test_bot".to_string();
        } else {
            sample_actor.actor_kind = ActorKind::Human;
        }
        let title_opt = {
            let t = self.state.automod_dry_run_title.trim();
            if t.is_empty() { None } else { Some(t) }
        };
        let decision = AutoModEngine::evaluate(
            &rules,
            &sample_actor,
            title_opt,
            &self.state.automod_dry_run_body,
        );
        self.state.automod_dry_run_result = Some(decision);
        cx.notify();
    }

    /// Toggles user adult-content preference with strict under-18 lock and optional XRPC sync.
    pub fn set_bsky_adult_content_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let lang = self.language_id.clone();
        if !self
            .state
            .bsky_user_mod_prefs
            .set_adult_content_enabled(enabled)
        {
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: tr_str(
                        &lang,
                        "未满 18 岁账户已锁定关闭成人内容开关",
                        "Adult content toggle is locked off for users under 18",
                    )
                    .to_string(),
                    is_error: true,
                },
                cx,
            );
            cx.notify();
            return;
        }
        if self.facade.atproto_session().is_some() {
            let facade = self.facade.clone();
            let handle = facade.runtime_handle().clone();
            let pref = Preferences::AdultContentPref(AdultContentPref { enabled });
            cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
                let _ = run_on_community_tokio(&handle, async move {
                    let _ = facade.bsky_upsert_preference_entry(pref).await;
                })
                .await;
            })
            .detach();
        }
        cx.notify();
    }

    /// Updates a user content-filter label visibility (`porn`, `sexual`, `graphic-media`, `nudity`).
    pub fn set_bsky_content_label_pref(
        &mut self,
        label: String,
        vis: BskyLabelVisibilityPref,
        cx: &mut Context<Self>,
    ) {
        if !self.state.bsky_user_mod_prefs.set_label_pref(&label, vis) {
            cx.notify();
            return;
        }
        self.state
            .bsky_label_prefs
            .insert(label.clone(), vis.as_pref_str().to_string());
        if self.facade.atproto_session().is_some() {
            let facade = self.facade.clone();
            let handle = facade.runtime_handle().clone();
            let pref = Preferences::ContentLabelPref(ContentLabelPref {
                labeler_did: None,
                label,
                visibility: vis.as_pref_str().to_string(),
            });
            cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
                let _ = run_on_community_tokio(&handle, async move {
                    let _ = facade.bsky_upsert_preference_entry(pref).await;
                })
                .await;
            })
            .detach();
        }
        cx.notify();
    }

    /// Adds a muted word/tag from `bsky_user_mod_prefs.muted_word_draft` with optional XRPC sync.
    pub fn add_bsky_muted_word_from_draft(&mut self, cx: &mut Context<Self>) {
        let lang = self.language_id.clone();
        let val = self.state.bsky_user_mod_prefs.muted_word_draft.clone();
        let tags_only = self.state.bsky_user_mod_prefs.muted_word_tags_only_draft;
        let dur = self
            .state
            .bsky_user_mod_prefs
            .muted_word_duration_draft
            .clone();
        let excl = self
            .state
            .bsky_user_mod_prefs
            .muted_word_exclude_following_draft;
        match self
            .state
            .bsky_user_mod_prefs
            .add_muted_word(&val, tags_only, &dur, excl)
        {
            Ok(_) => {
                self.state.bsky_user_mod_prefs.muted_word_draft.clear();
                self.sync_bsky_muted_words_pref_if_online(cx);
                self.emit_action(
                    CommunityWorkspaceAction::ShowToast {
                        text: tr_str(&lang, "已添加静音词", "Muted word added").to_string(),
                        is_error: false,
                    },
                    cx,
                );
            }
            Err(err) => {
                self.emit_action(
                    CommunityWorkspaceAction::ShowToast {
                        text: err,
                        is_error: true,
                    },
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// Removes a muted word/tag entry by `id` with optional XRPC sync.
    pub fn remove_bsky_muted_word_action(&mut self, id: String, cx: &mut Context<Self>) {
        if self.state.bsky_user_mod_prefs.remove_muted_word(&id) {
            self.sync_bsky_muted_words_pref_if_online(cx);
        }
        cx.notify();
    }

    fn sync_bsky_muted_words_pref_if_online(&self, cx: &mut Context<Self>) {
        if self.facade.atproto_session().is_none() {
            return;
        }
        let items: Vec<MutedWord> = self
            .state
            .bsky_user_mod_prefs
            .muted_words
            .iter()
            .map(|m| MutedWord {
                id: Some(m.id.clone()),
                value: m.value.clone(),
                targets: if m.targets_tags_only {
                    vec!["tag".to_string()]
                } else {
                    vec!["content".to_string(), "tag".to_string()]
                },
                actor_target: Some(if m.exclude_following {
                    "exclude-following".to_string()
                } else {
                    "all".to_string()
                }),
                expires_at: None,
            })
            .collect();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
            let _ = run_on_community_tokio(&handle, async move {
                let _ = facade
                    .bsky_upsert_preference_entry(Preferences::MutedWordsPref(MutedWordsPref {
                        items,
                    }))
                    .await;
            })
            .await;
        })
        .detach();
    }

    /// Opens the 8-category Bluesky/Ozone `ReportDialog` modal for an AT-URI or DID subject.
    pub fn open_bsky_report_dialog(
        &mut self,
        subject_uri: String,
        subject_cid: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let default_labeler = self
            .state
            .bsky_user_mod_prefs
            .subscribed_labelers
            .first()
            .cloned()
            .unwrap_or_else(|| "did:web:ozone.ombhrum.com".to_string());
        self.state.bsky_report_dialog = BskyReportDialogState {
            subject_uri,
            subject_cid,
            category: BskyReportCategory::SpamRuleBreaking,
            target_labeler_did: default_labeler,
            reason: String::new(),
            submitting: false,
        };
        self.state.bsky_report_dialog_error = None;
        self.state.active_popover = None;
        self.state.active_modal = Some(CommunityModal::ReportDialog);
        self.state.focus_input(ActiveCommunityInput::ReportReason);
        cx.notify();
    }

    /// Closes the Bluesky/Ozone `ReportDialog` modal and blurs its input.
    pub fn close_bsky_report_dialog(&mut self, cx: &mut Context<Self>) {
        if self.state.active_modal == Some(CommunityModal::ReportDialog) {
            self.state.active_modal = None;
        }
        if self.state.active_input.is_report_dialog_input() {
            self.state.blur_input();
        }
        self.state.bsky_report_dialog_error = None;
        cx.notify();
    }

    /// Validates and submits the 8-category `ReportDialog` into Ozone queue + optional XRPC `createReport`.
    pub fn submit_bsky_report_dialog(&mut self, cx: &mut Context<Self>) {
        if self.state.bsky_report_dialog.submitting {
            return;
        }
        let reason = self.state.bsky_report_dialog.reason.clone();
        if let Err(err) = validate_bsky_report_reason(&reason) {
            self.state.bsky_report_dialog_error = Some(err);
            cx.notify();
            return;
        }
        let subject_uri = {
            let s = self.state.bsky_report_dialog.subject_uri.trim().to_string();
            if s.is_empty() {
                "at://did:plc:reported000000000001/app.bsky.feed.post/3lkreport1".to_string()
            } else {
                s
            }
        };
        let cat = self.state.bsky_report_dialog.category;
        let reason_type_str = cat.lexicon_reason_type();
        let comment = if reason.trim().is_empty() {
            format!("Reported as {}", cat.title())
        } else {
            format!("[{}] {}", cat.title(), reason.trim())
        };
        let _ = self.state.bsky_ozone_console.emit_event(
            OzoneTeamRole::Triage,
            subject_uri.clone(),
            OzoneModEventKind::Comment,
            None,
            comment,
        );
        if self.facade.atproto_session().is_some() {
            let repo_did = Did::parse(
                subject_uri
                    .strip_prefix("at://")
                    .and_then(|rest| rest.split('/').next())
                    .unwrap_or("did:plc:reported000000000001"),
            )
            .unwrap_or_else(|_| {
                Did::parse("did:plc:reported000000000001").expect("static valid did")
            });
            let input = CreateReportInput {
                reason_type: ModerationReasonType::from_token(reason_type_str),
                reason: Some(reason.trim().to_string()).filter(|s| !s.is_empty()),
                subject: ReportSubject::RepoRef { did: repo_did },
                mod_tool: Some(serde_json::json!({
                    "name": "gpui-telegram-bluesky-report-dialog",
                    "category": cat.title(),
                    "targetLabeler": self.state.bsky_report_dialog.target_labeler_did,
                })),
            };
            let facade = self.facade.clone();
            let handle = facade.runtime_handle().clone();
            cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
                let _ = run_on_community_tokio(&handle, async move {
                    let _ = facade.bsky_create_report(&input).await;
                })
                .await;
            })
            .detach();
        }
        let lang = self.language_id.clone();
        self.close_bsky_report_dialog(cx);
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: tr_str(
                    &lang,
                    "已提交 Ozone 审核举报",
                    "Report submitted to Ozone moderation queue",
                )
                .to_string(),
                is_error: false,
            },
            cx,
        );
    }

    /// Emits an Ozone moderation event from the integrated Ozone Console with RBAC + label validation.
    pub fn submit_ozone_console_event(
        &mut self,
        subject_uri: String,
        kind: OzoneModEventKind,
        cx: &mut Context<Self>,
    ) {
        let role = self.state.bsky_ozone_console.active_role;
        let label_draft = self.state.bsky_ozone_console.label_val_draft.clone();
        let comment_draft = self.state.bsky_ozone_console.comment_draft.clone();
        let label_opt = Some(label_draft.trim().to_string()).filter(|s| !s.is_empty());
        match self.state.bsky_ozone_console.emit_event(
            role,
            subject_uri.clone(),
            kind,
            label_opt.clone(),
            comment_draft.clone(),
        ) {
            Ok(_) => {
                self.state.bsky_ozone_console.label_val_draft.clear();
                self.state.bsky_ozone_console.comment_draft.clear();
                if self.facade.atproto_session().is_some() {
                    let created_by = self
                        .facade
                        .atproto_session()
                        .map(|s| s.did)
                        .unwrap_or_else(|| {
                            Did::parse("did:web:ozone.ombhrum.com").expect("static valid did")
                        });
                    let target_did = Did::parse(
                        subject_uri
                            .strip_prefix("at://")
                            .and_then(|rest| rest.split('/').next())
                            .unwrap_or("did:plc:suspiciousbot0000001"),
                    )
                    .unwrap_or_else(|_| {
                        Did::parse("did:plc:suspiciousbot0000001").expect("static valid did")
                    });
                    let comment_opt =
                        Some(comment_draft.trim().to_string()).filter(|s| !s.is_empty());
                    let event = match kind {
                        OzoneModEventKind::Label => ModEvent::Label(ModEventLabel {
                            comment: comment_opt,
                            create_label_vals: label_opt.into_iter().collect(),
                            negate_label_vals: Vec::new(),
                            duration_in_hours: None,
                        }),
                        OzoneModEventKind::Negate => ModEvent::Label(ModEventLabel {
                            comment: comment_opt,
                            create_label_vals: Vec::new(),
                            negate_label_vals: label_opt.into_iter().collect(),
                            duration_in_hours: None,
                        }),
                        OzoneModEventKind::Takedown => ModEvent::Takedown(ModEventTakedown {
                            comment: comment_opt,
                            ..Default::default()
                        }),
                        OzoneModEventKind::ReverseTakedown => {
                            ModEvent::ReverseTakedown(ModEventReverseTakedown {
                                comment: comment_opt,
                                ..Default::default()
                            })
                        }
                        OzoneModEventKind::Escalate => ModEvent::Escalate(ModEventEscalate {
                            comment: comment_opt,
                        }),
                        OzoneModEventKind::Acknowledge => {
                            ModEvent::Acknowledge(ModEventAcknowledge {
                                comment: comment_opt,
                                acknowledge_account_subjects: Some(false),
                            })
                        }
                        OzoneModEventKind::Comment => ModEvent::Comment(ModEventComment {
                            comment: comment_opt,
                            sticky: Some(false),
                        }),
                    };
                    let input = EmitEventInput {
                        event,
                        subject: OzoneSubject::RepoRef { did: target_did },
                        subject_blob_cids: None,
                        created_by,
                        mod_tool: Some(ModTool {
                            name: "gpui-telegram-ozone-console".to_string(),
                            meta: None,
                        }),
                        external_id: None,
                    };
                    let facade = self.facade.clone();
                    let handle = facade.runtime_handle().clone();
                    cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
                        let _ = run_on_community_tokio(&handle, async move {
                            let _ = facade.bsky_ozone_emit_event(&input, None).await;
                        })
                        .await;
                    })
                    .detach();
                }
                self.emit_action(
                    CommunityWorkspaceAction::ShowToast {
                        text: format!("Ozone {} applied", kind.display_label()),
                        is_error: false,
                    },
                    cx,
                );
            }
            Err(err) => {
                self.state.bsky_ozone_console.error = Some(err.clone());
                self.emit_action(
                    CommunityWorkspaceAction::ShowToast {
                        text: err,
                        is_error: true,
                    },
                    cx,
                );
            }
        }
        cx.notify();
    }
}

pub fn render_mod_queue_view(
    ws: &CommunityWorkspace,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-mod-queue")
        .flex_1()
        .p(px(20.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(tr_str(&ws.language_id, "社区审核与内容安全", "Moderation & Content Safety")),
        )
        .into_any_element()
}

pub fn render_bsky_report_dialog_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-report-modal")
        .p(px(18.0))
        .rounded(px(12.0))
        .bg(rgb(pal.modal_bg))
        .border_1()
        .border_color(rgb(pal.border_fg))
        .child(
            div()
                .id("community-report-close")
                .cursor_pointer()
                .text_color(rgb(pal.text_primary))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.active_modal = None;
                    cx.notify();
                }))
                .child(tr_str(&ws.language_id, "举报内容", "Report Content")),
        )
        .into_any_element()
}
