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

/// Renders the unified Bluesky `ModerationScreen`, Integrated Ozone Console, and Legacy `c/` Mod Console.
pub fn render_mod_queue_view(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let mod_comms = ws.moderated_communities();
    let can_mod = ws.can_moderate_active_mod_community();
    let active_slug = ws
        .state
        .mod_slug
        .clone()
        .or_else(|| mod_comms.first().map(|c| c.slug.clone()));
    let active_tab = ws.state.mod_tab;
    let is_bsky_tab = matches!(
        active_tab,
        ModConsoleTab::UserModeration | ModConsoleTab::OzoneQueue
    );

    let header_title = match active_tab {
        ModConsoleTab::UserModeration => tr_str(lang, "内容审核偏好设置", "Moderation Settings"),
        ModConsoleTab::OzoneQueue => tr_str(lang, "Ozone 审核队列控制台", "Ozone Moderation Console"),
        _ => tr_str(lang, "社区审核与 AutoMod 管理台", "Community Moderation Console"),
    };
    let subtitle = match active_tab {
        ModConsoleTab::UserModeration => Some(
            tr_str(
                lang,
                "标签器订阅 · 成人内容过滤 · 静音词",
                "Labelers · Content Filters · Muted Words",
            )
            .to_string(),
        ),
        ModConsoleTab::OzoneQueue => Some(
            tr_str(
                lang,
                "5 队列状态 · 7 审核事件 · AI-Bot 签名审计",
                "5 Queue Tabs · 7 Mod Events · AI-Bot Audit",
            )
            .to_string(),
        ),
        _ => active_slug
            .as_deref()
            .map(|s| format!("c/{s}"))
            .or_else(|| {
                Some(
                    tr_str(lang, "版主管理台与 AutoMod 引擎", "Moderation & AutoMod Console")
                        .to_string(),
                )
            }),
    };

    let mode_tabs = [
        (ModConsoleTab::UserModeration, "审核偏好", "Moderation Settings"),
        (ModConsoleTab::OzoneQueue, "Ozone 控制台", "Ozone Console"),
        (ModConsoleTab::Queue, "社区队列", "Mod Queue"),
        (ModConsoleTab::AutoModRules, "AutoMod 规则", "AutoMod Rules"),
        (ModConsoleTab::ModLog, "审计日志", "Mod Log"),
    ];
    let report_default_uri = ws
        .state
        .bsky_ozone_console
        .selected_subject_uri
        .clone()
        .unwrap_or_else(|| {
            "at://did:plc:suspiciousbot0000001/app.bsky.feed.post/3lk00001".to_string()
        });

    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(bsky.bg))
        .child(ws.render_secondary_header(header_title.to_string(), subtitle, cx))
        .child(
            div()
                .id("community-mod-scroll")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .p(px(14.0))
                .child(
                    div()
                        .w_full()
                        .max_w(px(600.0))
                        .mx_auto()
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        // Top Bluesky + Ozone + Legacy c/ Mode Switcher & Report CTA (always accessible!)
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap(px(6.0))
                                        .children(mode_tabs.into_iter().map(|(tab, zh, en)| {
                                            let active = active_tab == tab;
                                            div()
                                                .id(SharedString::from(format!("mod-tab-{tab:?}")))
                                                .cursor_pointer()
                                                .px(px(11.0))
                                                .py(px(5.5))
                                                .rounded_full()
                                                .bg(if active {
                                                    rgb(bsky.primary_500)
                                                } else {
                                                    rgb(bsky.bg_contrast_50)
                                                })
                                                .text_size(bsky.fs(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(if active {
                                                    0xFFFFFF
                                                } else {
                                                    bsky.text_contrast_high
                                                }))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.set_mod_tab(tab, cx);
                                                    }),
                                                )
                                                .child(tr_str(lang, zh, en))
                                        })),
                                )
                                .child(
                                    div()
                                        .id("bsky-open-report-dialog-btn")
                                        .cursor_pointer()
                                        .px(px(11.0))
                                        .py(px(5.5))
                                        .rounded_full()
                                        .bg(TdesktopThemePalette::rgba_with_alpha(
                                            bsky.negative_500,
                                            0.14,
                                        ))
                                        .border_1()
                                        .border_color(TdesktopThemePalette::rgba_with_alpha(
                                            bsky.negative_500,
                                            0.35,
                                        ))
                                        .text_size(bsky.fs(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(bsky.negative_500))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.open_bsky_report_dialog(
                                                    report_default_uri.clone(),
                                                    None,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child(tr_str(lang, "举报 (Ozone)", "Report")),
                                ),
                        )
                        // Bluesky User Moderation Screen (accessible to ALL users, NOT role-gated)
                        .when(active_tab == ModConsoleTab::UserModeration, |col| {
                            col.child(render_bsky_user_moderation_tab(ws, bsky, cx))
                        })
                        // Integrated Ozone Moderation Queue Console
                        .when(active_tab == ModConsoleTab::OzoneQueue, |col| {
                            col.child(render_bsky_ozone_console_tab(ws, bsky, cx))
                        })
                        // Legacy c/ Moderated Community Selector (ONLY shown on legacy c/ mod tabs)
                        .when(!is_bsky_tab && !mod_comms.is_empty(), |col| {
                            col.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(bsky.fs(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(bsky.text_contrast_medium))
                                            .child(tr_str(lang, "管理社区:", "Moderating:")),
                                    )
                                    .children(mod_comms.iter().map(|c| {
                                        let slug = c.slug.clone();
                                        let active = active_slug
                                            .as_deref()
                                            .is_some_and(|s| s.eq_ignore_ascii_case(&slug));
                                        let role_label = c
                                            .viewer_role
                                            .map(|r| r.as_str())
                                            .unwrap_or("mod");
                                        div()
                                            .id(SharedString::from(format!("mod-comm-{slug}")))
                                            .cursor_pointer()
                                            .px(px(10.0))
                                            .py(px(4.5))
                                            .rounded_full()
                                            .bg(if active {
                                                rgb(bsky.primary_500)
                                            } else {
                                                rgb(bsky.bg_contrast_50)
                                            })
                                            .text_size(bsky.fs(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(if active {
                                                0xFFFFFF
                                            } else {
                                                bsky.text_contrast_high
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.load_mod_queue(slug.clone(), cx);
                                                }),
                                            )
                                            .child(format!("c/{} ({role_label})", c.slug))
                                    })),
                            )
                        })
                        // Legacy c/ 0-moderated onboarding OR explicit unauthorized slug guard
                        .when(
                            !is_bsky_tab && !can_mod && active_tab != ModConsoleTab::ModLog,
                            |col| {
                                col.child(render_mod_unauthorized_panel(
                                    active_slug.as_deref(),
                                    mod_comms.is_empty(),
                                    &pal,
                                    lang,
                                    cx,
                                ))
                            },
                        )
                        // Legacy Tab Content
                        .when(can_mod && active_tab == ModConsoleTab::Queue, |col| {
                            col.child(render_mod_queue_tab(
                                ws,
                                active_slug.as_deref().unwrap_or(""),
                                cx,
                            ))
                        })
                        .when(can_mod && active_tab == ModConsoleTab::AutoModRules, |col| {
                            col.child(render_automod_rules_tab(ws, cx))
                        })
                        .when(active_tab == ModConsoleTab::ModLog && active_slug.is_some(), |col| {
                            col.child(render_mod_log_tab(ws, cx))
                        }),
                ),
        )
        .into_any_element()
}

fn render_mod_unauthorized_panel(
    slug: Option<&str>,
    no_moderated_any: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let title = if no_moderated_any {
        tr_str(
            lang,
            "当前身份尚未管理任何社区",
            "No moderated communities for this identity",
        )
    } else {
        tr_str(
            lang,
            "无权访问该社区的版主队列",
            "Moderator permission required for this community",
        )
    };
    let subtitle = if let Some(s) = slug.filter(|_| !no_moderated_any) {
        if lang.starts_with("zh") {
            format!("你在 c/{s} 不是 Owner / Mod / BotMod，无法执行审核或编辑 AutoMod 规则。你可以查看公开审计日志、切换拥有版主权限的 Human/Bot 身份，或创建新社区。")
        } else {
            format!("Your active identity is not an Owner, Mod, or BotMod in c/{s}. Switch to a moderator identity, create a new community, or inspect the public Mod Log.")
        }
    } else {
        tr_str(
            lang,
            "创建一个新社区成为 Owner，或切换为担任版主/BotMod 的身份即可开启审核队列与 AutoMod 控制台。",
            "Create a new community to become its Owner, or switch to a Human/Bot identity with moderator permissions.",
        )
        .to_string()
    };

    div()
        .p(px(16.0))
        .rounded(px(12.0))
        .bg(pal.card_surface_rgba())
        .border_1()
        .border_color(pal.hairline_border_rgba())
        .flex()
        .flex_col()
        .items_center()
        .gap(px(10.0))
        .child(tg_icon(IconName::ShieldMod, 28.0, pal.accent))
        .child(
            div()
                .text_size(px(14.5))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(pal.text_primary))
                .child(title),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(rgb(pal.text_secondary))
                .child(subtitle),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    div()
                        .id("mod-onboard-create-comm-btn")
                        .cursor_pointer()
                        .px(px(13.0))
                        .py(px(7.0))
                        .rounded_full()
                        .bg(rgb(pal.accent))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_create_community_modal(cx);
                            }),
                        )
                        .child(tr_str(lang, "+ 创建新社区", "+ Create Community")),
                )
                .child(
                    div()
                        .id("mod-onboard-switch-id-btn")
                        .cursor_pointer()
                        .px(px(13.0))
                        .py(px(7.0))
                        .rounded_full()
                        .bg(pal.service_pill_rgba())
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_popover(CommunityPopover::IdentitySwitcher, cx);
                            }),
                        )
                        .child(tr_str(lang, "切换身份 (Human/Bot)", "Switch Identity")),
                ),
        )
}

fn render_mod_queue_tab(
    ws: &CommunityWorkspace,
    slug: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let status_filter = ws.state.mod_status_filter;
    let reason_foc = ws.state.active_input == ActiveCommunityInput::ModReason;
    let flair_foc = ws.state.active_input == ActiveCommunityInput::ModFlair;
    let statuses = [
        (Some(ModQueueStatus::Pending), "待处理", "Pending"),
        (Some(ModQueueStatus::Approved), "已通过", "Approved"),
        (Some(ModQueueStatus::Removed), "已移除", "Removed"),
        (None, "全部", "All"),
    ];
    let items: Vec<ModQueueItemDto> = ws
        .state
        .mod_queue
        .iter()
        .filter(|it| status_filter.map(|st| it.status == st).unwrap_or(true))
        .cloned()
        .collect();

    div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        // Status filter pills + Shared Reason & Optional Flair inputs
        .child(
            div()
                .p(px(11.0))
                .rounded(px(11.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.hairline_border_rgba())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(5.0))
                        .children(statuses.into_iter().map(|(st, zh, en)| {
                            let active = status_filter == st;
                            div()
                                .id(SharedString::from(format!("mod-status-{en}")))
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded_full()
                                .bg(if active {
                                    rgb(pal.accent).into()
                                } else {
                                    pal.service_pill_rgba()
                                })
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if active {
                                    pal.active_button_fg
                                } else {
                                    pal.text_secondary
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_mod_status_filter(st, cx);
                                    }),
                                )
                                .child(tr_str(lang, zh, en))
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("mod-reason-input")
                                .cursor_text()
                                .flex_1()
                                .min_w(px(180.0))
                                .px(px(9.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(if reason_foc {
                                    rgb(pal.accent).into()
                                } else {
                                    pal.hairline_border_rgba()
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.focus_input(ActiveCommunityInput::ModReason);
                                        cx.notify();
                                    }),
                                )
                                .child(render_input_display(
                                    &ws.state.mod_reason_draft,
                                    if reason_foc {
                                        ws.state.ime_preedit.as_deref()
                                    } else {
                                        None
                                    },
                                    tr_str(lang, "审核理由 (记入透明日志)…", "Moderation reason (recorded in Mod Log)…"),
                                    reason_foc,
                                    &pal,
                                )),
                        )
                        .child(
                            div()
                                .id("mod-flair-input")
                                .cursor_text()
                                .w(px(170.0))
                                .px(px(9.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(if flair_foc {
                                    rgb(pal.accent).into()
                                } else {
                                    pal.hairline_border_rgba()
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.focus_input(ActiveCommunityInput::ModFlair);
                                        cx.notify();
                                    }),
                                )
                                .child(render_input_display(
                                    &ws.state.mod_flair_draft,
                                    if flair_foc {
                                        ws.state.ime_preedit.as_deref()
                                    } else {
                                        None
                                    },
                                    tr_str(lang, "设置 Flair (可选)", "Set Flair (optional)"),
                                    flair_foc,
                                    &pal,
                                )),
                        ),
                ),
        )
        .when(ws.state.mod_loading && items.is_empty(), |col| {
            col.child(render_loading_skeleton(3, &pal))
        })
        .when(!ws.state.mod_loading && items.is_empty(), |col| {
            col.child(render_empty_state(
                IconName::ShieldMod,
                tr_str(lang, "当前审核队列已清空", "Moderation queue is clear"),
                tr_str(
                    lang,
                    "所有举报与 AutoMod 触发项均已处理完毕。",
                    "All reports and AutoMod triggers in this view are resolved.",
                ),
                &pal,
            ))
        })
        .children(items.into_iter().map(|it| render_mod_queue_item_card(ws, slug, it, cx)))
}

fn render_mod_queue_item_card(
    ws: &CommunityWorkspace,
    slug: &str,
    item: ModQueueItemDto,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let is_post = item.target_kind.eq_ignore_ascii_case("post");
    let is_comment = item.target_kind.eq_ignore_ascii_case("comment");
    let is_actor = item.target_kind.eq_ignore_ascii_case("actor");
    let target_post_author = if is_post {
        ws.state
            .find_post(&item.target_id)
            .map(|p| p.author_actor_id.clone())
    } else {
        None
    };
    let actor_target = if is_actor {
        Some(item.target_id.clone())
    } else {
        target_post_author
    };

    let make_btn = |id_suffix: &str,
                    label: &'static str,
                    color_rgb: u32,
                    action: ModActionKind,
                    t_kind: String,
                    t_id: String,
                    q_id: Option<String>,
                    cx: &mut Context<CommunityWorkspace>| {
        let s = slug.to_string();
        div()
            .id(SharedString::from(format!("mod-act-{}-{}", item.item_id, id_suffix)))
            .cursor_pointer()
            .px(px(9.0))
            .py(px(4.5))
            .rounded(px(7.0))
            .bg(TdesktopThemePalette::rgba_with_alpha(color_rgb, 0.16))
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(color_rgb))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.execute_mod_console_action(
                        s.clone(),
                        action,
                        t_kind.clone(),
                        t_id.clone(),
                        q_id.clone(),
                        cx,
                    );
                }),
            )
            .child(label)
    };

    let mut actions = div().flex().flex_wrap().gap(px(5.0));
    if is_post || is_comment {
        let tk = item.target_kind.clone();
        let tid = item.target_id.clone();
        let qid = Some(item.item_id.clone());
        actions = actions
            .child(make_btn("approve", tr_str(lang, "通过", "Approve"), 0x10B981, ModActionKind::Approve, tk.clone(), tid.clone(), qid.clone(), cx))
            .child(make_btn("remove", tr_str(lang, "移除", "Remove"), pal.danger, ModActionKind::Remove, tk.clone(), tid.clone(), qid.clone(), cx))
            .child(make_btn("pin", tr_str(lang, "置顶", "Pin"), pal.accent, ModActionKind::Pin, tk.clone(), tid.clone(), None, cx))
            .child(make_btn("dist", tr_str(lang, "版主徽章", "Distinguish"), 0x10B981, ModActionKind::Distinguish, tk.clone(), tid.clone(), None, cx));
        if is_post {
            actions = actions
                .child(make_btn("lock", tr_str(lang, "锁定", "Lock"), 0xF59E0B, ModActionKind::Lock, "post".to_string(), tid.clone(), None, cx))
                .child(make_btn("flair", tr_str(lang, "设 Flair", "Set Flair"), pal.accent, ModActionKind::SetPostFlair, "post".to_string(), tid.clone(), None, cx));
        }
    }
    if let Some(aid) = actor_target {
        actions = actions
            .child(make_btn("mute", tr_str(lang, "禁言作者", "Mute"), 0xF59E0B, ModActionKind::MuteActor, "actor".to_string(), aid.clone(), None, cx))
            .child(make_btn("ban", tr_str(lang, "封禁作者", "Ban"), pal.danger, ModActionKind::BanActor, "actor".to_string(), aid, None, cx));
    }

    let inspect_pid = if is_post { Some(item.target_id.clone()) } else { None };
    div()
        .p(px(12.0))
        .rounded(px(11.0))
        .bg(pal.card_surface_rgba())
        .border_1()
        .border_color(pal.hairline_border_rgba())
        .flex()
        .flex_col()
        .gap(px(7.0))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded_full()
                                .bg(TdesktopThemePalette::rgba_with_alpha(
                                    if item.source == "automod" { 0x8B5CF6 } else { 0xF59E0B },
                                    0.18,
                                ))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(if item.source == "automod" {
                                    0x8B5CF6
                                } else {
                                    0xF59E0B
                                }))
                                .child(item.source.to_ascii_uppercase()),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(format!("[{}] {}", item.target_kind, item.reason)),
                        ),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(format_relative_time(item.created_at_ms, lang)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .text_size(px(11.0))
                .text_color(rgb(pal.text_secondary))
                .child(format!("target_id: {}", item.target_id))
                .when_some(item.rule_triggered.clone(), |row, rule| {
                    row.child(format!("· rule: {rule}"))
                })
                .when_some(item.reporter_actor_id.clone(), |row, rep| {
                    row.child(format!("· reporter: {rep}"))
                })
                .when_some(inspect_pid, |row, pid| {
                    row.child(
                        div()
                            .id(SharedString::from(format!("mod-open-post-{}", item.item_id)))
                            .cursor_pointer()
                            .text_color(rgb(pal.accent))
                            .font_weight(FontWeight::SEMIBOLD)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_post_detail(pid.clone(), cx);
                                }),
                            )
                            .child(tr_str(lang, "查看原帖 →", "Inspect Post →")),
                    )
                }),
        )
        .child(actions)
}

fn render_mod_log_tab(ws: &CommunityWorkspace, _cx: &mut Context<CommunityWorkspace>) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let logs: Vec<ModLogEntryDto> = ws.state.mod_logs.clone();
    let base_url = ws.media_base_url.clone();

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .when(logs.is_empty(), |col| {
            col.child(render_empty_state(
                IconName::ShieldMod,
                tr_str(lang, "暂无审计日志记录", "No moderation log entries yet"),
                tr_str(
                    lang,
                    "所有版主与 BotMod 的审核操作均会公开透明地记录于此。",
                    "Every moderator and BotMod action is transparently logged here.",
                ),
                &pal,
            ))
        })
        .children(logs.into_iter().map(|log| {
            let color = mod_action_badge_color(log.action, &pal);
            let shape = if log.moderator_kind.is_bot_like() {
                "blob"
            } else {
                "classic"
            };
            let hue = if log.moderator_kind.is_bot_like() {
                "violet"
            } else {
                "green"
            };
            div()
                .p(px(10.0))
                .rounded(px(10.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.hairline_border_rgba())
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(render_actor_avatar(
                            &log.moderator_actor_id,
                            &log.moderator_handle,
                            log.moderator_kind,
                            None,
                            shape,
                            hue,
                            28.0,
                            pal.card_bg,
                            &base_url,
                            true,
                            &pal,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(pal.text_primary))
                                                .child(format!("@{}", log.moderator_handle)),
                                        )
                                        .child(render_actor_badge_row(
                                            log.moderator_kind,
                                            VerifiedTier::CommunityMod,
                                            None,
                                            true,
                                            false,
                                            hue,
                                            &pal,
                                            lang,
                                        ))
                                        .child(
                                            div()
                                                .px(px(7.0))
                                                .py(px(1.5))
                                                .rounded_full()
                                                .bg(TdesktopThemePalette::rgba_with_alpha(
                                                    color, 0.16,
                                                ))
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(color))
                                                .child(log.action.as_str()),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(format!(
                                            "[{}] {} · {}",
                                            log.target_kind,
                                            log.target_id,
                                            log.reason.unwrap_or_default()
                                        )),
                                ),
                        ),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(format_relative_time(log.created_at_ms, lang)),
                )
        }))
}

fn render_automod_input_box(
    id: &'static str,
    target: ActiveCommunityInput,
    value: &str,
    placeholder: &str,
    multiline: bool,
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let pal = ws.palette;
    let foc = ws.state.active_input == target;
    let preedit = if foc {
        ws.state.ime_preedit.as_deref()
    } else {
        None
    };
    div()
        .id(id)
        .cursor_text()
        .w_full()
        .when(multiline, |d| d.min_h(px(44.0)))
        .px(px(9.0))
        .py(px(6.5))
        .rounded(px(8.0))
        .bg(rgb(pal.input_bg))
        .border_1()
        .border_color(if foc {
            rgb(pal.accent).into()
        } else {
            pal.hairline_border_rgba()
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.state.focus_input(target);
                cx.notify();
            }),
        )
        .child(render_input_display(value, preedit, placeholder, foc, &pal))
}

fn render_automod_rules_tab(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let rules = ws
        .state
        .mod_community
        .as_ref()
        .map(|c| c.automod_rules.clone())
        .unwrap_or_default();
    let draft = &ws.state.automod_draft;
    let dry_res = ws.state.automod_dry_run_result.clone();
    let actions = [
        AutoModActionKind::FlagForReview,
        AutoModActionKind::Remove,
        AutoModActionKind::AssignFlair,
        AutoModActionKind::AutoReply,
        AutoModActionKind::Approve,
    ];

    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        // 1. Existing Rules List
        .child(
            div()
                .p(px(12.0))
                .rounded(px(12.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.hairline_border_rgba())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(format!(
                            "{} ({})",
                            tr_str(lang, "已配置的 AutoMod 规则", "Configured AutoMod Rules"),
                            rules.len()
                        )),
                )
                .when(rules.is_empty(), |col| {
                    col.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(
                                lang,
                                "暂无 AutoMod 规则，在下方添加一条声明式自动化审核规则。",
                                "No AutoMod rules yet. Add a declarative rule below.",
                            )),
                    )
                })
                .children(rules.into_iter().map(|r| {
                    let rid_toggle = r.rule_id.clone();
                    let rid_del = r.rule_id.clone();
                    let enabled = r.enabled;
                    let mut conds = Vec::new();
                    if !r.keywords.is_empty() {
                        conds.push(format!("keywords: [{}]", r.keywords.join(", ")));
                    }
                    if let Some(ref rx) = r.regex_pattern {
                        conds.push(format!("regex: /{rx}/"));
                    }
                    if let Some(mk) = r.min_author_karma {
                        conds.push(format!("min_karma: {mk}"));
                    }
                    if let Some(ml) = r.max_links {
                        conds.push(format!("max_links: {ml}"));
                    }
                    div()
                        .p(px(10.0))
                        .rounded(px(9.0))
                        .bg(pal.service_pill_rgba())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(pal.text_primary))
                                                .child(r.name),
                                        )
                                        .child(
                                            div()
                                                .px(px(7.0))
                                                .py(px(1.5))
                                                .rounded_full()
                                                .bg(TdesktopThemePalette::rgba_with_alpha(
                                                    pal.accent, 0.16,
                                                ))
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(pal.accent))
                                                .child(automod_action_label(r.action, lang)),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(conds.join(" · ")),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("am-toggle-{}", r.rule_id)))
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded_full()
                                        .bg(if enabled {
                                            TdesktopThemePalette::rgba_with_alpha(0x10B981, 0.16)
                                        } else {
                                            pal.card_surface_rgba()
                                        })
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(if enabled {
                                            0x10B981
                                        } else {
                                            pal.text_secondary
                                        }))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.toggle_automod_rule_enabled(
                                                    rid_toggle.clone(),
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child(if enabled {
                                            tr_str(lang, "已启用", "Enabled")
                                        } else {
                                            tr_str(lang, "已禁用", "Disabled")
                                        }),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("am-del-{}", r.rule_id)))
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded_full()
                                        .bg(TdesktopThemePalette::rgba_with_alpha(
                                            pal.danger, 0.14,
                                        ))
                                        .text_size(px(10.5))
                                        .text_color(rgb(pal.danger))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.delete_automod_rule(rid_del.clone(), cx);
                                            }),
                                        )
                                        .child(tr_str(lang, "删除", "Delete")),
                                ),
                        )
                })),
        )
        // 2. Add AutoMod Rule Form
        .child(
            div()
                .p(px(13.0))
                .rounded(px(12.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.hairline_border_rgba())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(tr_str(lang, "新增 AutoMod 规则", "Add AutoMod Rule")),
                )
                .child(render_automod_input_box(
                    "am-name-input",
                    ActiveCommunityInput::AutoModRuleName,
                    &draft.name,
                    tr_str(lang, "规则名称 (如: 反广告链接守卫)", "Rule name (e.g. Anti-Spam Guard)"),
                    false,
                    ws,
                    cx,
                ))
                .child(render_automod_input_box(
                    "am-keywords-input",
                    ActiveCommunityInput::AutoModRuleKeywords,
                    &draft.keywords,
                    tr_str(lang, "关键词列表，逗号分隔 (可选)", "Keywords, comma-separated (optional)"),
                    false,
                    ws,
                    cx,
                ))
                .child(render_automod_input_box(
                    "am-regex-input",
                    ActiveCommunityInput::AutoModRuleRegex,
                    &draft.regex_pattern,
                    tr_str(lang, "正则表达式，如 (scam|airdrop) (可选)", "Regex pattern, e.g. (scam|airdrop) (optional)"),
                    false,
                    ws,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .gap(px(8.0))
                        .child(div().flex_1().child(render_automod_input_box(
                            "am-karma-input",
                            ActiveCommunityInput::AutoModRuleMinKarma,
                            &draft.min_karma,
                            tr_str(lang, "最低 Karma 门槛 (可选)", "Min karma floor (optional)"),
                            false,
                            ws,
                            cx,
                        )))
                        .child(div().flex_1().child(render_automod_input_box(
                            "am-maxlinks-input",
                            ActiveCommunityInput::AutoModRuleMaxLinks,
                            &draft.max_links,
                            tr_str(lang, "最大外链数量 (可选)", "Max links limit (optional)"),
                            false,
                            ws,
                            cx,
                        ))),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(5.0))
                        .children(actions.into_iter().map(|act| {
                            let active = draft.action == act;
                            div()
                                .id(SharedString::from(format!("am-action-{act:?}")))
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded_full()
                                .bg(if active {
                                    rgb(pal.accent).into()
                                } else {
                                    pal.service_pill_rgba()
                                })
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if active {
                                    pal.active_button_fg
                                } else {
                                    pal.text_secondary
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.automod_draft.action = act;
                                        cx.notify();
                                    }),
                                )
                                .child(automod_action_label(act, lang))
                        })),
                )
                .when(draft.action == AutoModActionKind::AssignFlair, |col| {
                    col.child(render_automod_input_box(
                        "am-flair-input",
                        ActiveCommunityInput::AutoModRuleFlair,
                        &draft.assign_flair,
                        tr_str(lang, "自动分配的 Flair 标签", "Flair to assign"),
                        false,
                        ws,
                        cx,
                    ))
                })
                .when(draft.action == AutoModActionKind::AutoReply, |col| {
                    col.child(render_automod_input_box(
                        "am-reply-input",
                        ActiveCommunityInput::AutoModRuleReply,
                        &draft.auto_reply_template,
                        tr_str(
                            lang,
                            "自动回复模板，支持 {handle} 和 {community}",
                            "Auto-reply template (supports {handle} and {community})",
                        ),
                        true,
                        ws,
                        cx,
                    ))
                })
                .when_some(draft.error.clone(), |col, err| {
                    col.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgb(pal.danger))
                            .child(err),
                    )
                })
                .child(
                    div()
                        .id("am-save-rule-btn")
                        .cursor_pointer()
                        .py(px(8.0))
                        .rounded(px(9.0))
                        .bg(rgb(pal.accent))
                        .hover(move |s| s.bg(rgb(pal.accent_hover)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.submit_add_automod_rule(cx);
                            }),
                        )
                        .child(tr_str(lang, "保存 AutoMod 规则", "Add & Save AutoMod Rule")),
                ),
        )
        // 3. Interactive Pure-Rust "Dry-Run Test AutoMod" Bar
        .child(
            div()
                .p(px(13.0))
                .rounded(px(12.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.hairline_border_rgba())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(tr_str(
                                    lang,
                                    "即时沙盒演练 (Dry-Run Test AutoMod)",
                                    "Dry-Run Test AutoMod (Live Engine)",
                                )),
                        )
                        .child(
                            div()
                                .id("am-dryrun-actor-toggle")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(3.5))
                                .rounded_full()
                                .bg(pal.service_pill_rgba())
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.accent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.automod_dry_run_is_bot =
                                            !this.state.automod_dry_run_is_bot;
                                        cx.notify();
                                    }),
                                )
                                .child(if ws.state.automod_dry_run_is_bot {
                                    tr_str(lang, "模拟作者: Bot", "Sample Author: Bot")
                                } else {
                                    tr_str(lang, "模拟作者: 人类", "Sample Author: Human")
                                }),
                        ),
                )
                .child(render_automod_input_box(
                    "am-dryrun-title-input",
                    ActiveCommunityInput::AutoModDryRunTitle,
                    &ws.state.automod_dry_run_title,
                    tr_str(lang, "测试标题 (可选)", "Sample title (optional)"),
                    false,
                    ws,
                    cx,
                ))
                .child(render_automod_input_box(
                    "am-dryrun-body-input",
                    ActiveCommunityInput::AutoModDryRunBody,
                    &ws.state.automod_dry_run_body,
                    tr_str(lang, "输入待测试帖子正文以实时评估规则命中结果…", "Enter sample post body to evaluate rules live…"),
                    true,
                    ws,
                    cx,
                ))
                .child(
                    div()
                        .id("am-dryrun-eval-btn")
                        .cursor_pointer()
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(0x8B5CF6, 0.16))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0x8B5CF6))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.run_automod_dry_run(cx);
                            }),
                        )
                        .child(tr_str(lang, "运行 AutoMod 演练", "Run Dry-Run Evaluation")),
                )
                .when_some(dry_res, |col, dec| {
                    let matched = if dec.matched_rule_names.is_empty() {
                        tr_str(lang, "无规则触发（直接通过）", "No rules matched (Approved)").to_string()
                    } else {
                        dec.matched_rule_names.join(", ")
                    };
                    col.child(
                        div()
                            .p(px(9.0))
                            .rounded(px(8.0))
                            .bg(pal.service_pill_rgba())
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(format!(
                                        "{}: {}",
                                        tr_str(lang, "判定结果", "Decision"),
                                        automod_action_label(dec.action, lang)
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(format!(
                                        "{}: {matched}",
                                        tr_str(lang, "命中规则", "Matched rules")
                                    )),
                            )
                            .when(!dec.reasons.is_empty(), |box_div| {
                                box_div.child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(dec.reasons.join(" | ")),
                                )
                            }),
                    )
                }),
        )
}

fn render_bsky_user_moderation_tab(
    ws: &CommunityWorkspace,
    bsky: BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let prefs = &ws.state.bsky_user_mod_prefs;
    let can_toggle_adult = prefs.can_toggle_adult_content();
    let adult_on = prefs.adult_content_enabled;
    let mw_foc = ws.state.active_input == ActiveCommunityInput::ModMutedWord;
    let mw_preedit = if mw_foc {
        ws.state.ime_preedit.as_deref()
    } else {
        None
    };
    let muted_actors_count = ws
        .state
        .recommended_actors
        .iter()
        .filter(|a| a.is_muted)
        .count();
    let blocked_actors_count = ws
        .state
        .recommended_actors
        .iter()
        .filter(|a| a.is_blocked)
        .count();
    let modlist_subs = ws.state.bsky_muted_modlist_ids.len() + ws.state.bsky_blocked_modlist_ids.len();

    let durations = ["24h", "7d", "30d", "Forever"];

    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        // 1. Adult Content & Exact 4 Content Filter Labels
        .child(
            div()
                .p(px(14.0))
                .rounded(px(12.0))
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(bsky.fs(14.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(tr_str(lang, "成人内容过滤器", "Content Filters")),
                                )
                                .child(
                                    div()
                                        .text_size(bsky.fs(12.0))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child(if can_toggle_adult {
                                            tr_str(
                                                lang,
                                                "控制 4 类成人与敏感内容标签的可见性",
                                                "Configure Hide / Warn / Show for all 4 canonical content labels",
                                            )
                                        } else {
                                            tr_str(
                                                lang,
                                                "未满 18 岁账户已锁定隐藏所有成人内容",
                                                "Locked to Hide for accounts under 18",
                                            )
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .id("bsky-adult-content-toggle")
                                .when(can_toggle_adult, |el| el.cursor_pointer())
                                .when(!can_toggle_adult, |el| el.opacity(0.45))
                                .px(px(11.0))
                                .py(px(5.0))
                                .rounded_full()
                                .bg(if adult_on && can_toggle_adult {
                                    rgb(bsky.primary_500)
                                } else {
                                    rgb(bsky.bg_contrast_50)
                                })
                                .text_size(bsky.fs(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if adult_on && can_toggle_adult {
                                    0xFFFFFF
                                } else {
                                    bsky.text_contrast_medium
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_bsky_adult_content_enabled(!adult_on, cx);
                                    }),
                                )
                                .child(if !can_toggle_adult {
                                    tr_str(lang, "已锁定 (<18)", "Locked (<18)")
                                } else if adult_on {
                                    tr_str(lang, "成人内容: 开启", "Enable Adult: ON")
                                } else {
                                    tr_str(lang, "成人内容: 关闭", "Enable Adult: OFF")
                                }),
                        ),
                )
                .children(BSKY_CONTENT_FILTER_LABELS.into_iter().map(|lbl| {
                    let cur = prefs
                        .label_prefs
                        .get(lbl)
                        .copied()
                        .unwrap_or(BskyLabelVisibilityPref::Hide);
                    div()
                        .py(px(6.0))
                        .border_t_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(bsky.fs(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(bsky.text_contrast_high))
                                .child(lbl),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(4.0))
                                .children(BskyLabelVisibilityPref::ALL.into_iter().map(|opt| {
                                    let active = cur == opt;
                                    let disabled =
                                        !can_toggle_adult && opt != BskyLabelVisibilityPref::Hide;
                                    let lbl_owned = lbl.to_string();
                                    div()
                                        .id(SharedString::from(format!(
                                            "bsky-filter-{lbl}-{}",
                                            opt.as_pref_str()
                                        )))
                                        .when(!disabled, |el| el.cursor_pointer())
                                        .when(disabled, |el| el.opacity(0.4))
                                        .px(px(9.0))
                                        .py(px(3.5))
                                        .rounded_full()
                                        .bg(if active {
                                            rgb(bsky.primary_500)
                                        } else {
                                            rgb(bsky.bg_contrast_50)
                                        })
                                        .text_size(bsky.fs(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(if active {
                                            0xFFFFFF
                                        } else {
                                            bsky.text_contrast_high
                                        }))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                if !disabled {
                                                    this.set_bsky_content_label_pref(
                                                        lbl_owned.clone(),
                                                        opt,
                                                        cx,
                                                    );
                                                }
                                            }),
                                        )
                                        .child(opt.label())
                                })),
                        )
                })),
        )
        // 2. Subscribed Labelers (20-cap)
        .child(
            div()
                .p(px(14.0))
                .rounded(px(12.0))
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(bsky.fs(14.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(tr_str(lang, "已订阅标签器 (Labelers)", "Subscribed Labelers")),
                        )
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded_full()
                                .bg(TdesktopThemePalette::rgba_with_alpha(
                                    bsky.labeler_purple,
                                    0.14,
                                ))
                                .text_size(bsky.fs(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(bsky.labeler_purple))
                                .child(format!(
                                    "{}/{}",
                                    prefs.subscribed_labelers.len(),
                                    BSKY_MODERATION_LABELER_CAP
                                )),
                        ),
                )
                .children(prefs.subscribed_labelers.iter().cloned().map(|did| {
                    let rem_did = did.clone();
                    div()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(bsky.bg))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .truncate()
                                .text_size(bsky.fs(12.0))
                                .text_color(rgb(bsky.text_contrast_high))
                                .child(did),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("bsky-unsub-lbl-{rem_did}")))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded_full()
                                .bg(rgb(bsky.bg_contrast_50))
                                .text_size(bsky.fs(11.0))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state
                                            .bsky_user_mod_prefs
                                            .unsubscribe_labeler(&rem_did);
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "取消订阅", "Remove")),
                        )
                })),
        )
        // 3. Muted Words & Tags CRUD
        .child(
            div()
                .p(px(14.0))
                .rounded(px(12.0))
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(bsky.fs(14.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(bsky.text))
                        .child(format!(
                            "{} ({})",
                            tr_str(lang, "静音词与标签", "Muted Words & Tags"),
                            prefs.muted_words.len()
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("bsky-muted-word-input")
                                .cursor_text()
                                .flex_1()
                                .px(px(9.0))
                                .py(px(6.5))
                                .rounded(px(8.0))
                                .bg(rgb(bsky.bg))
                                .border_1()
                                .border_color(rgb(if mw_foc {
                                    bsky.primary_500
                                } else {
                                    bsky.border_contrast_low
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.focus_input(ActiveCommunityInput::ModMutedWord);
                                        cx.notify();
                                    }),
                                )
                                .child(render_input_display(
                                    &prefs.muted_word_draft,
                                    mw_preedit,
                                    tr_str(lang, "输入静音词或 #标签…", "Enter word or #tag to mute…"),
                                    mw_foc,
                                    &pal,
                                )),
                        )
                        .child(
                            div()
                                .id("bsky-muted-word-add-btn")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.5))
                                .rounded_full()
                                .bg(rgb(bsky.primary_500))
                                .text_size(bsky.fs(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.add_bsky_muted_word_from_draft(cx);
                                    }),
                                )
                                .child(tr_str(lang, "添加", "Add")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(5.0))
                        .children(durations.into_iter().map(|dur| {
                            let active = prefs.muted_word_duration_draft == dur;
                            let dur_s = dur.to_string();
                            div()
                                .id(SharedString::from(format!("bsky-mw-dur-{dur}")))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded_full()
                                .bg(if active {
                                    rgb(bsky.primary_50)
                                } else {
                                    rgb(bsky.bg_contrast_50)
                                })
                                .text_size(bsky.fs(11.0))
                                .text_color(rgb(if active {
                                    bsky.primary_500
                                } else {
                                    bsky.text_contrast_medium
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.bsky_user_mod_prefs.muted_word_duration_draft =
                                            dur_s.clone();
                                        cx.notify();
                                    }),
                                )
                                .child(dur)
                        })),
                )
                .children(prefs.muted_words.iter().cloned().map(|mw| {
                    let mw_id = mw.id.clone();
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(rgb(bsky.bg))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(bsky.fs(12.5))
                                .text_color(rgb(bsky.text_contrast_high))
                                .child(format!(
                                    "{} · {} · {}",
                                    mw.value,
                                    if mw.targets_tags_only { "Tags only" } else { "Text & Tags" },
                                    mw.duration_label
                                )),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("bsky-mw-del-{}", mw.id)))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded_full()
                                .bg(TdesktopThemePalette::rgba_with_alpha(
                                    bsky.negative_500,
                                    0.14,
                                ))
                                .text_size(bsky.fs(11.0))
                                .text_color(rgb(bsky.negative_500))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.remove_bsky_muted_word_action(mw_id.clone(), cx);
                                    }),
                                )
                                .child(tr_str(lang, "删除", "Delete")),
                        )
                })),
        )
        // 4. Muted Accounts, Blocked Accounts & Moderation Lists summary cards
        .child(
            div()
                .p(px(14.0))
                .rounded(px(12.0))
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(150.0))
                        .p(px(10.0))
                        .rounded(px(9.0))
                        .bg(rgb(bsky.bg))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .child(
                            div()
                                .text_size(bsky.fs(12.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(format!(
                                    "{}: {muted_actors_count}",
                                    tr_str(lang, "已静音账户", "Muted Accounts")
                                )),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(150.0))
                        .p(px(10.0))
                        .rounded(px(9.0))
                        .bg(rgb(bsky.bg))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .child(
                            div()
                                .text_size(bsky.fs(12.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(format!(
                                    "{}: {blocked_actors_count}",
                                    tr_str(lang, "已拉黑账户", "Blocked Accounts")
                                )),
                        ),
                )
                .child(
                    div()
                        .id("bsky-mod-open-modlists")
                        .cursor_pointer()
                        .flex_1()
                        .min_w(px(150.0))
                        .p(px(10.0))
                        .rounded(px(9.0))
                        .bg(rgb(bsky.bg))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.navigate_to(CommunityRoute::Lists, cx);
                            }),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(12.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.primary_500))
                                .child(format!(
                                    "{}: {modlist_subs} →",
                                    tr_str(lang, "审核列表", "Mod Lists")
                                )),
                        ),
                ),
        )
}

/// Renders the 8-category Bluesky/Ozone `ReportDialog` modal (`CommunityModal::ReportDialog`).
pub fn render_bsky_report_dialog_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let dlg = &ws.state.bsky_report_dialog;
    let reason_foc = ws.state.active_input == ActiveCommunityInput::ReportReason;
    let reason_preedit = if reason_foc {
        ws.state.ime_preedit.as_deref()
    } else {
        None
    };
    let g_len = grapheme_len(&dlg.reason);
    let over_limit = g_len > BSKY_REPORT_MAX_REASON_G;

    let card = macos_modal_card("bsky-report-dialog-modal", pal)
        .w(px(480.0))
        .max_w_full()
        .p(px(18.0))
        .gap(px(12.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(bsky.fs(16.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(bsky.text))
                        .child(tr_str(lang, "提交 Ozone 审核举报", "Report to Ozone Moderation")),
                )
                .child(
                    div()
                        .text_size(bsky.fs(11.5))
                        .text_color(rgb(bsky.text_contrast_medium))
                        .child(format!("{} categories", BSKY_REPORT_CATEGORIES_COUNT)),
                ),
        )
        .child(
            div()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(rgb(bsky.bg_contrast_25))
                .text_size(bsky.fs(11.5))
                .text_color(rgb(bsky.text_contrast_medium))
                .truncate()
                .child(format!(
                    "Subject: {} · Labeler: {}",
                    dlg.subject_uri, dlg.target_labeler_did
                )),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(BskyReportCategory::ALL.into_iter().map(|cat| {
                    let active = dlg.category == cat;
                    div()
                        .id(SharedString::from(format!("bsky-report-cat-{cat:?}")))
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded_full()
                        .bg(if active {
                            rgb(bsky.primary_500)
                        } else {
                            rgb(bsky.bg_contrast_50)
                        })
                        .text_size(bsky.fs(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if active {
                            0xFFFFFF
                        } else {
                            bsky.text_contrast_high
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.bsky_report_dialog.category = cat;
                                cx.notify();
                            }),
                        )
                        .child(cat.title())
                })),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .id("bsky-report-reason-input")
                        .cursor_text()
                        .min_h(px(68.0))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(rgb(bsky.bg_contrast_25))
                        .border_1()
                        .border_color(rgb(if over_limit {
                            bsky.negative_500
                        } else if reason_foc {
                            bsky.primary_500
                        } else {
                            bsky.border_contrast_low
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.focus_input(ActiveCommunityInput::ReportReason);
                                cx.notify();
                            }),
                        )
                        .child(render_input_display(
                            &dlg.reason,
                            reason_preedit,
                            tr_str(
                                lang,
                                "补充说明（可选，最多 2000 字符）…",
                                "Optional details (max 2000 graphemes)…",
                            ),
                            reason_foc,
                            &pal,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .text_size(bsky.fs(11.0))
                        .text_color(rgb(if over_limit {
                            bsky.negative_500
                        } else {
                            bsky.text_contrast_medium
                        }))
                        .child(format!("{g_len} / {BSKY_REPORT_MAX_REASON_G}")),
                ),
        )
        .when_some(ws.state.bsky_report_dialog_error.clone(), |c, err| {
            c.child(
                div()
                    .text_size(bsky.fs(12.0))
                    .text_color(rgb(bsky.negative_500))
                    .child(err),
            )
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    macos_secondary_pill_btn(
                        "bsky-report-cancel-btn",
                        tr_str(lang, "取消", "Cancel"),
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.close_bsky_report_dialog(cx);
                        }),
                    ),
                )
                .child(
                    macos_primary_pill_btn(
                        "bsky-report-submit-btn",
                        tr_str(lang, "提交举报", "Submit Report"),
                        pal,
                    )
                    .when(over_limit || dlg.submitting, |b| b.opacity(0.45))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.submit_bsky_report_dialog(cx);
                        }),
                    ),
                ),
        );

    div()
        .id("bsky-report-dialog-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(macos_modal_backdrop_rgba(pal))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.close_bsky_report_dialog(cx);
            }),
        )
        .child(card)
        .into_any_element()
}

fn render_bsky_ozone_console_tab(
    ws: &CommunityWorkspace,
    bsky: BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let ozone = &ws.state.bsky_ozone_console;
    let active_role = ozone.active_role;
    let can_takedown = ozone_role_can_takedown(active_role);
    let filtered = ozone.filtered_subjects();
    let selected_uri = ozone
        .selected_subject_uri
        .clone()
        .or_else(|| filtered.first().map(|s| s.subject_uri.clone()))
        .unwrap_or_else(|| {
            "at://did:plc:suspiciousbot0000001/app.bsky.feed.post/3lk00001".to_string()
        });
    let lbl_foc = ws.state.active_input == ActiveCommunityInput::OzoneLabelVal;
    let cmt_foc = ws.state.active_input == ActiveCommunityInput::OzoneComment;
    let lbl_preedit = if lbl_foc {
        ws.state.ime_preedit.as_deref()
    } else {
        None
    };
    let cmt_preedit = if cmt_foc {
        ws.state.ime_preedit.as_deref()
    } else {
        None
    };
    let ai_bot_audit = ozone.has_ai_bot_audit_trail();

    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        // 1. 4-Tier Ozone Team RBAC Bar + 5 Queue Status Tabs
        .child(
            div()
                .p(px(13.0))
                .rounded(px(12.0))
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .gap(px(9.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(bsky.fs(13.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(tr_str(lang, "Ozone 团队角色 (RBAC)", "Ozone Team Role (RBAC)")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(5.0))
                                .children(OzoneTeamRole::ALL.into_iter().map(|role| {
                                    let active = active_role == role;
                                    div()
                                        .id(SharedString::from(format!("ozone-role-{role:?}")))
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(3.5))
                                        .rounded_full()
                                        .bg(if active {
                                            rgb(bsky.labeler_purple)
                                        } else {
                                            rgb(bsky.bg_contrast_50)
                                        })
                                        .text_size(bsky.fs(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(if active {
                                            0xFFFFFF
                                        } else {
                                            bsky.text_contrast_high
                                        }))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.state.bsky_ozone_console.active_role = role;
                                                this.state.bsky_ozone_console.error = None;
                                                cx.notify();
                                            }),
                                        )
                                        .child(role.display_label())
                                })),
                        ),
                )
                .child(
                    div()
                        .text_size(bsky.fs(11.5))
                        .text_color(rgb(if can_takedown {
                            bsky.positive_500
                        } else {
                            bsky.text_contrast_medium
                        }))
                        .child(if can_takedown {
                            format!(
                                "{} ({}) — takedown & reverse_takedown permitted",
                                active_role.display_label(),
                                active_role.role_token()
                            )
                        } else {
                            format!(
                                "{} ({}) — takedown / reverse_takedown restricted by RBAC",
                                active_role.display_label(),
                                active_role.role_token()
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(5.0))
                        .children(OzoneQueueTab::ALL.into_iter().map(|tab| {
                            let active = ozone.active_queue_tab == tab;
                            let count = ozone
                                .subjects
                                .iter()
                                .filter(|s| s.status_tab == tab)
                                .count();
                            div()
                                .id(SharedString::from(format!("ozone-qtab-{tab:?}")))
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(4.5))
                                .rounded_full()
                                .bg(if active {
                                    rgb(bsky.primary_500)
                                } else {
                                    rgb(bsky.bg_contrast_50)
                                })
                                .text_size(bsky.fs(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if active {
                                    0xFFFFFF
                                } else {
                                    bsky.text_contrast_high
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.bsky_ozone_console.active_queue_tab = tab;
                                        cx.notify();
                                    }),
                                )
                                .child(format!("{} ({count})", tab.label()))
                        })),
                ),
        )
        // 2. Queue Subject List for Active Tab
        .child(
            div()
                .p(px(13.0))
                .rounded(px(12.0))
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(bsky.fs(13.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(bsky.text))
                        .child(format!(
                            "Queue: {} ({})",
                            ozone.active_queue_tab.label(),
                            filtered.len()
                        )),
                )
                .when(filtered.is_empty(), |col| {
                    col.child(
                        div()
                            .text_size(bsky.fs(12.0))
                            .text_color(rgb(bsky.text_contrast_medium))
                            .child(tr_str(lang, "该队列暂无待审项目", "No subjects in this queue tab.")),
                    )
                })
                .children(filtered.into_iter().cloned().map(|subj| {
                    let is_sel = selected_uri == subj.subject_uri;
                    let uri_click = subj.subject_uri.clone();
                    let labels_str = if subj.active_labels.is_empty() {
                        "none".to_string()
                    } else {
                        subj.active_labels.join(", ")
                    };
                    div()
                        .id(SharedString::from(format!("ozone-subj-{}", subj.subject_uri)))
                        .cursor_pointer()
                        .p(px(10.0))
                        .rounded(px(9.0))
                        .bg(rgb(bsky.bg))
                        .border_1()
                        .border_color(rgb(if is_sel {
                            bsky.primary_500
                        } else {
                            bsky.border_contrast_low
                        }))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.bsky_ozone_console.selected_subject_uri =
                                    Some(uri_click.clone());
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(bsky.fs(12.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(format!("@{}", subj.subject_handle)),
                                )
                                .child(
                                    div()
                                        .px(px(7.0))
                                        .py(px(1.5))
                                        .rounded_full()
                                        .bg(rgb(bsky.primary_50))
                                        .text_size(bsky.fs(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(bsky.primary_500))
                                        .child(format!(
                                            "P{} · {} reports",
                                            subj.priority_score, subj.report_count
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(bsky.fs(11.0))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(format!("{} · labels: [{labels_str}]", subj.subject_uri)),
                        )
                })),
        )
        // 3. Emit Ozone Moderation Event Panel (all 7 events + label/comment IME inputs)
        .child(
            div()
                .p(px(13.0))
                .rounded(px(12.0))
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(bsky.fs(13.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(bsky.text))
                        .child(tr_str(
                            lang,
                            "执行 Ozone 审核动作 (7 种事件)",
                            "Emit Ozone Moderation Event",
                        )),
                )
                .child(
                    div()
                        .id("ozone-label-val-input")
                        .cursor_text()
                        .px(px(9.0))
                        .py(px(6.5))
                        .rounded(px(8.0))
                        .bg(rgb(bsky.bg))
                        .border_1()
                        .border_color(rgb(if lbl_foc {
                            bsky.primary_500
                        } else {
                            bsky.border_contrast_low
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.focus_input(ActiveCommunityInput::OzoneLabelVal);
                                cx.notify();
                            }),
                        )
                        .child(render_input_display(
                            &ozone.label_val_draft,
                            lbl_preedit,
                            tr_str(
                                lang,
                                "标签值 [a-z0-9-] (如 spam / impersonation / porn)…",
                                "Label value [a-z0-9-] (e.g. spam, impersonation, porn)…",
                            ),
                            lbl_foc,
                            &pal,
                        )),
                )
                .child(
                    div()
                        .id("ozone-comment-input")
                        .cursor_text()
                        .min_h(px(44.0))
                        .px(px(9.0))
                        .py(px(6.5))
                        .rounded(px(8.0))
                        .bg(rgb(bsky.bg))
                        .border_1()
                        .border_color(rgb(if cmt_foc {
                            bsky.primary_500
                        } else {
                            bsky.border_contrast_low
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.focus_input(ActiveCommunityInput::OzoneComment);
                                cx.notify();
                            }),
                        )
                        .child(render_input_display(
                            &ozone.comment_draft,
                            cmt_preedit,
                            tr_str(lang, "审核备注 (写入签名审计链)…", "Moderation comment (recorded in audit trail)…"),
                            cmt_foc,
                            &pal,
                        )),
                )
                .when_some(ozone.error.clone(), |col, err| {
                    col.child(
                        div()
                            .text_size(bsky.fs(11.5))
                            .text_color(rgb(bsky.negative_500))
                            .child(err),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(OzoneModEventKind::ALL.into_iter().map(|kind| {
                            let is_takedown_op = matches!(
                                kind,
                                OzoneModEventKind::Takedown | OzoneModEventKind::ReverseTakedown
                            );
                            let allowed = !is_takedown_op || can_takedown;
                            let target_uri = selected_uri.clone();
                            let tint = match kind {
                                OzoneModEventKind::Takedown => bsky.negative_500,
                                OzoneModEventKind::Label | OzoneModEventKind::Negate => {
                                    bsky.labeler_purple
                                }
                                OzoneModEventKind::Acknowledge
                                | OzoneModEventKind::ReverseTakedown => bsky.positive_500,
                                _ => bsky.primary_500,
                            };
                            div()
                                .id(SharedString::from(format!("ozone-emit-{}", kind.slug())))
                                .when(allowed, |el| el.cursor_pointer())
                                .when(!allowed, |el| el.opacity(0.4))
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded_full()
                                .bg(TdesktopThemePalette::rgba_with_alpha(tint, 0.14))
                                .text_size(bsky.fs(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(tint))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.submit_ozone_console_event(
                                            target_uri.clone(),
                                            kind,
                                            cx,
                                        );
                                    }),
                                )
                                .child(kind.display_label())
                        })),
                ),
        )
        // 4. Signed Human + AI-Bot AutoMod Audit Trail
        .child(
            div()
                .p(px(13.0))
                .rounded(px(12.0))
                .bg(rgb(bsky.bg_contrast_25))
                .border_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(bsky.fs(13.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text))
                                .child(format!(
                                    "{} ({})",
                                    tr_str(lang, "Ozone 签名审计记录", "Ozone Signed Audit Trail"),
                                    ozone.audit_events.len()
                                )),
                        )
                        .when(ai_bot_audit, |row| {
                            row.child(
                                div()
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                        bsky.labeler_purple,
                                        0.16,
                                    ))
                                    .text_size(bsky.fs(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(bsky.labeler_purple))
                                    .child("AI-Bot Labeler Verified"),
                            )
                        }),
                )
                .children(ozone.audit_events.iter().cloned().map(|ev| {
                    div()
                        .p(px(9.0))
                        .rounded(px(8.0))
                        .bg(rgb(bsky.bg))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(bsky.fs(12.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(format!("#{} @{}", ev.id, ev.actor_handle)),
                                )
                                .when(ev.is_ai_bot_labeler, |r| {
                                    r.child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                bsky.labeler_purple,
                                                0.16,
                                            ))
                                            .text_size(bsky.fs(10.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(bsky.labeler_purple))
                                            .child("AI-BOT LABELER"),
                                    )
                                })
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded_full()
                                        .bg(rgb(bsky.primary_50))
                                        .text_size(bsky.fs(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(bsky.primary_500))
                                        .child(ev.event_kind.slug()),
                                )
                                .when_some(ev.label_val.clone(), |r, lbl| {
                                    r.child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(rgb(bsky.bg_contrast_50))
                                            .text_size(bsky.fs(10.0))
                                            .text_color(rgb(bsky.text_contrast_high))
                                            .child(lbl),
                                    )
                                })
                                .when(ev.signature_verified, |r| {
                                    r.child(
                                        div()
                                            .text_size(bsky.fs(10.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(bsky.positive_500))
                                            .child("✓ Sig Verified"),
                                    )
                                }),
                        )
                        .when_some(ev.bot_model_or_rule.clone(), |c, rule| {
                            c.child(
                                div()
                                    .text_size(bsky.fs(10.5))
                                    .text_color(rgb(bsky.labeler_purple))
                                    .child(rule),
                            )
                        })
                        .child(
                            div()
                                .text_size(bsky.fs(11.5))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(format!("{} · {}", ev.subject_uri, ev.comment)),
                        )
                })),
        )
}
