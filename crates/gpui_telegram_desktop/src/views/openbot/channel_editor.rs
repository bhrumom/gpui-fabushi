//! 1:1 OpenBot `ChannelEditor`, `ChannelCreateDialog`, `ChannelPictureEditor`, and `ChannelSettingsPane` (`OB-F17`).
//! Mirrors `ChannelCreateDialog.tsx`, `ChannelEditor.tsx`, `ChannelPictureEditor.tsx`,
//! `ChannelSettingsPane.tsx`, and `channel-icons.ts`.

use std::collections::HashSet;
use std::fmt;

use fabushi_ui_specs::contracts::avatar::{AVATAR_HUES, AvatarHue, AvatarMood, avatar_head_color};
use fabushi_ui_specs::contracts::channels::{
    CHANNEL_FOLDER_LIMIT, CHANNEL_ICON_NAMES, Channel, ChannelBrowser, ChannelDraft, ChannelIcon,
    ChannelIconName, ChannelMember, with_browser_member,
};
use fabushi_ui_specs::contracts::limits::{INPUT_LIMITS, is_identifier, utf16_len};
use fabushi_ui_specs::contracts::mentions::{MentionableAgent, rank_agent_mentions};
use gpui::prelude::FluentBuilder;
use gpui::*;
use serde::{Deserialize, Serialize};

use crate::components::bloub_avatar::{
    AgentAvatarProps, AvatarNormalizeError, CHANNEL_PICTURE_TRIGGER_SIZE_PX, ChannelAgentBrief,
    ChannelAvatarLayout, ChannelPictureEditorState, NormalizedAvatarOutput, render_agent_avatar,
    render_channel_avatar,
};
use crate::theme::openbot_palette::{OpenBotColorScheme, OpenBotPalette, parse_css_color_to_rgba};
use crate::theme::{IconName, tg_icon_rgba};

/// Exact canonical channel icon catalog cardinality (`channel-icons.ts:L26-L60`).
pub const ICON_CATALOG_COUNT: usize = 20;
/// Canonical 20 channel icon slugs in OpenBot catalog order.
pub const CHANNEL_ICON_CATALOG: [&str; ICON_CATALOG_COUNT] = CHANNEL_ICON_NAMES;
/// Canonical 10 avatar/channel icon hues (`0, 30, 55, 100, 150, 185, 215, 245, 280, 320`).
pub const CHANNEL_ICON_HUES: [AvatarHue; 10] = AVATAR_HUES;
/// Default normalized channel icon hue in degrees (`AvatarHue::Blue = 215`).
pub const DEFAULT_CHANNEL_ICON_HUE: u16 = 215;
/// Default normalized channel icon hue enum value (`215`).
pub const DEFAULT_CHANNEL_ICON_AVATAR_HUE: AvatarHue = AvatarHue::Blue;

/// Minimum trimmed UTF-16 length for channel name.
pub const CHANNEL_NAME_MIN_LEN: usize = 1;
/// Maximum UTF-16 length for channel name (`80`).
pub const CHANNEL_NAME_MAX_LEN: usize = INPUT_LIMITS.agent_name;
/// Maximum UTF-16 length for channel title (`120`).
pub const CHANNEL_TITLE_MAX_LEN: usize = INPUT_LIMITS.agent_title;
/// Maximum UTF-16 length for modified/new channel instructions (`2_000`).
pub const CHANNEL_INSTRUCTIONS_MAX_LEN: usize = INPUT_LIMITS.agent_description;
/// Maximum UTF-16 length for unchanged stored channel instructions (`32_000`).
pub const CHANNEL_STORED_INSTRUCTIONS_MAX_LEN: usize = INPUT_LIMITS.stored_channel_instructions;
/// Minimum channel members required to create/save a channel (`1`).
pub const CHANNEL_MEMBERS_MIN: usize = 1;
/// Maximum channel members permitted in a single channel (`100`).
pub const CHANNEL_MEMBERS_MAX: usize = INPUT_LIMITS.agents;
/// Maximum channel-scoped memories (`32`).
pub const CHANNEL_MEMORIES_MAX: usize = INPUT_LIMITS.channel_memories;
/// Maximum UTF-16 length of a single channel memory entry (`500`).
pub const CHANNEL_MEMORY_TEXT_MAX: usize = INPUT_LIMITS.agent_memory_text;
/// Maximum linked folders on a channel (`8`).
pub const CHANNEL_FOLDERS_MAX: usize = CHANNEL_FOLDER_LIMIT;
/// Members inside `ChannelEditor` stay strictly in insertion order (drag-reorder is unsupported).
pub const MEMBER_DRAG_REORDER_SUPPORTED: bool = false;

/// Normalizes an optional channel icon name and optional hue degree into
/// `(Option<ChannelIconName>, AvatarHue)` in a single call (`UI-F11-02`).
/// Unknown/blank icon names map to `None`; invalid/missing hues fall back to `AvatarHue::Blue` (`215`).
pub fn normalize_channel_icon_and_hue(
    icon: Option<&str>,
    hue: Option<u16>,
) -> (Option<ChannelIconName>, AvatarHue) {
    let icon_name = icon
        .map(|s| s.trim().to_ascii_lowercase())
        .and_then(|norm| ChannelIconName::parse(&norm));
    let resolved_hue = hue
        .and_then(AvatarHue::from_degrees)
        .unwrap_or(DEFAULT_CHANNEL_ICON_AVATAR_HUE);
    (icon_name, resolved_hue)
}

/// Resolves a channel icon `(name, hue)` pair against the 20-icon catalog and 10-hue palette.
///
/// - Unknown icon names (e.g. `"dragon"`) return `None`.
/// - Known icon names with `None` or an out-of-palette hue (e.g. `Some(999)`) normalize hue to
///   `AvatarHue::Blue` (`215`).
pub fn resolve_channel_icon(name: &str, hue: Option<u16>) -> Option<(ChannelIconName, AvatarHue)> {
    let (icon_name, resolved_hue) = normalize_channel_icon_and_hue(Some(name), hue);
    Some((icon_name?, resolved_hue))
}

/// Resolves an optional contract [`ChannelIcon`] using [`resolve_channel_icon`].
pub fn resolve_channel_icon_struct(
    icon: Option<&ChannelIcon>,
) -> Option<(ChannelIconName, AvatarHue)> {
    let icon = icon?;
    resolve_channel_icon(&icon.name, Some(icon.hue))
}

/// Converts a resolved `(ChannelIconName, AvatarHue)` into a contract [`ChannelIcon`].
pub fn channel_icon_from_resolved(name: ChannelIconName, hue: AvatarHue) -> ChannelIcon {
    ChannelIcon {
        name: name.as_str().to_string(),
        hue: hue.degrees(),
    }
}

/// Candidate agent row shown in the live-searchable `ChannelEditor` member checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelEditorAgentOption {
    pub id: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub avatar_seed: Option<String>,
    pub avatar_hue: Option<AvatarHue>,
    pub avatar_color: Option<String>,
    pub avatar_url: Option<String>,
}

impl ChannelEditorAgentOption {
    /// Builds a `ChannelAgentBrief` for M2 `render_channel_avatar`.
    pub fn to_agent_brief(&self) -> ChannelAgentBrief {
        ChannelAgentBrief {
            id: self.id.clone(),
            avatar_seed: self.avatar_seed.clone(),
            avatar_hue: self.avatar_hue,
            avatar_color: self.avatar_color.clone(),
            avatar_url: self.avatar_url.clone(),
        }
    }
}

impl MentionableAgent for ChannelEditorAgentOption {
    fn mention_name(&self) -> &str {
        &self.name
    }

    fn mention_title(&self) -> &str {
        &self.title
    }

    fn mention_description(&self) -> &str {
        &self.description
    }
}

/// Validation and state-guard errors surfaced by `ChannelEditorState` & `ChannelSettingsPaneState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelEditorValidationError {
    EmptyName,
    NameTooLong { max: usize },
    TitleTooLong { max: usize },
    InstructionsTooLong { max: usize },
    EmptyMembers,
    TooManyMembers { max: usize },
    DuplicateMember(String),
    InvalidMemberId(String),
    LeadNotMember(String),
    BrowserMemberNotMember(String),
    InvalidIcon(String),
    MemberDragReorderUnsupported,
    ArchiveBlockedByRunningTasks,
    TooManyMemories { max: usize },
    MemoryTextInvalid { max: usize },
    TooManyFolders { max: usize },
    InvalidFolderPath(String),
    ChannelArchivedReadOnly,
    Contract(String),
}

impl fmt::Display for ChannelEditorValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => write!(f, "Channel name is required."),
            Self::NameTooLong { max } => {
                write!(
                    f,
                    "Channel name exceeds maximum length of {max} characters."
                )
            }
            Self::TitleTooLong { max } => {
                write!(
                    f,
                    "Channel title exceeds maximum length of {max} characters."
                )
            }
            Self::InstructionsTooLong { max } => {
                write!(
                    f,
                    "Channel instructions exceed maximum length of {max} characters."
                )
            }
            Self::EmptyMembers => {
                write!(f, "At least one channel member is required.")
            }
            Self::TooManyMembers { max } => {
                write!(f, "Channel member roster exceeds maximum limit of {max}.")
            }
            Self::DuplicateMember(id) => write!(f, "Duplicate channel member '{id}'."),
            Self::InvalidMemberId(id) => write!(f, "Invalid channel member identifier '{id}'."),
            Self::LeadNotMember(id) => {
                write!(f, "Lead agent '{id}' must be a member of the channel.")
            }
            Self::BrowserMemberNotMember(id) => {
                write!(
                    f,
                    "Browser policy member '{id}' must be a member of the channel."
                )
            }
            Self::InvalidIcon(name) => {
                write!(
                    f,
                    "Unknown channel icon '{name}' (expected one of 20 icons)."
                )
            }
            Self::MemberDragReorderUnsupported => {
                write!(
                    f,
                    "Member drag-reorder is not supported in ChannelEditor; members remain in insertion order."
                )
            }
            Self::ArchiveBlockedByRunningTasks => {
                write!(f, "Cannot archive channel while tasks are still running.")
            }
            Self::TooManyMemories { max } => {
                write!(f, "Channel memory limit of {max} entries reached.")
            }
            Self::MemoryTextInvalid { max } => {
                write!(f, "Channel memory text must be 1..={max} characters.")
            }
            Self::TooManyFolders { max } => {
                write!(f, "Channel folder limit of {max} entries reached.")
            }
            Self::InvalidFolderPath(path) => write!(f, "Invalid channel folder path '{path}'."),
            Self::ChannelArchivedReadOnly => {
                write!(f, "Archived channels are read-only until restored.")
            }
            Self::Contract(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ChannelEditorValidationError {}

/// Compact summary of a scheduled or webhook routine bound to a channel (`ChannelSettingsPane`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelRoutineSummary {
    pub id: String,
    pub name: String,
    pub schedule_label: String,
    pub enabled: bool,
    pub last_run_status: Option<String>,
    pub next_run_at: Option<String>,
}

/// Action triggers exposed in `ChannelSettingsPane` conversation & lifecycle section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChannelSettingsDangerAction {
    StartNewConversation,
    CompactContext,
    DeleteHistory,
    ArchiveChannel,
    RestoreChannel,
}

/// Editable channel draft & member/lead/picture state shared between `ChannelCreateDialog` and `ChannelSettingsPane`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelEditorState {
    pub channel_id: Option<String>,
    pub name: String,
    pub title: String,
    pub instructions: String,
    pub existing_instructions: Option<String>,
    pub members: Vec<String>,
    pub lead_agent_id: Option<String>,
    pub member_search_query: String,
    pub picture_editor: ChannelPictureEditorState,
    pub image_failed: bool,
    pub submitting: bool,
    pub validation_error: Option<String>,
}

impl Default for ChannelEditorState {
    fn default() -> Self {
        Self::new_create()
    }
}

impl ChannelEditorState {
    /// Creates an empty create-channel draft (`members` empty until selected; first added becomes lead).
    pub fn new_create() -> Self {
        Self {
            channel_id: None,
            name: String::new(),
            title: String::new(),
            instructions: String::new(),
            existing_instructions: None,
            members: Vec::new(),
            lead_agent_id: None,
            member_search_query: String::new(),
            picture_editor: ChannelPictureEditorState::new(None, None),
            image_failed: false,
            submitting: false,
            validation_error: None,
        }
    }

    /// Hydrates editor state from an existing persisted [`Channel`].
    pub fn from_channel(channel: &Channel) -> Self {
        let mut unique_members = Vec::with_capacity(channel.draft.members.len());
        let mut seen = HashSet::new();
        for member in &channel.draft.members {
            if seen.insert(member.agent_id.clone()) {
                unique_members.push(member.agent_id.clone());
            }
        }
        let lead_agent_id = channel
            .draft
            .lead_agent_id
            .as_ref()
            .filter(|id| unique_members.iter().any(|m| m == *id))
            .cloned()
            .or_else(|| unique_members.first().cloned());

        let icon = channel
            .draft
            .icon
            .as_ref()
            .and_then(|opt| opt.as_ref())
            .and_then(|ic| resolve_channel_icon_struct(Some(ic)))
            .map(|(n, h)| channel_icon_from_resolved(n, h));
        let image_url = channel
            .image_url
            .as_ref()
            .and_then(|opt| opt.as_ref())
            .filter(|u| !u.trim().is_empty())
            .cloned();
        let picture_editor = if image_url.is_some() {
            ChannelPictureEditorState::new(None, image_url)
        } else {
            ChannelPictureEditorState::new(icon, None)
        };

        Self {
            channel_id: Some(channel.id.clone()),
            name: channel.draft.name.clone(),
            title: channel.draft.title.clone(),
            instructions: channel.draft.instructions.clone(),
            existing_instructions: Some(channel.draft.instructions.clone()),
            members: unique_members,
            lead_agent_id,
            member_search_query: String::new(),
            picture_editor,
            image_failed: false,
            submitting: false,
            validation_error: None,
        }
    }

    pub fn set_name(&mut self, name: impl Into<String>) {
        self.name = name.into();
        self.validation_error = None;
    }

    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
        self.validation_error = None;
    }

    pub fn set_instructions(&mut self, instructions: impl Into<String>) {
        self.instructions = instructions.into();
        self.validation_error = None;
    }

    pub fn set_member_search_query(&mut self, query: impl Into<String>) {
        self.member_search_query = query.into();
    }

    /// Filters and ranks candidate agents via NFD diacritic-folded `rank_agent_mentions`.
    pub fn filtered_agents(
        &self,
        available_agents: &[ChannelEditorAgentOption],
    ) -> Vec<ChannelEditorAgentOption> {
        if self.member_search_query.trim().is_empty() {
            available_agents.to_vec()
        } else {
            rank_agent_mentions(available_agents, &self.member_search_query)
        }
    }

    pub fn is_member(&self, agent_id: &str) -> bool {
        self.members.iter().any(|m| m == agent_id)
    }

    /// Adds a member in strict insertion order; the first added member auto-becomes `lead_agent_id`.
    pub fn add_member(
        &mut self,
        agent_id: impl Into<String>,
    ) -> Result<bool, ChannelEditorValidationError> {
        let agent_id = agent_id.into();
        if !is_identifier(&agent_id) {
            return Err(ChannelEditorValidationError::InvalidMemberId(agent_id));
        }
        if self.is_member(&agent_id) {
            return Ok(false);
        }
        if self.members.len() >= CHANNEL_MEMBERS_MAX {
            return Err(ChannelEditorValidationError::TooManyMembers {
                max: CHANNEL_MEMBERS_MAX,
            });
        }
        self.members.push(agent_id.clone());
        if self.lead_agent_id.is_none() {
            self.lead_agent_id = Some(agent_id);
        }
        self.validation_error = None;
        Ok(true)
    }

    /// Removes a member preserving insertion order; removing the current lead falls back to `members[0]`.
    /// Blocks removal of the last remaining channel member so a channel cannot become empty (`UI-F17-03`).
    pub fn remove_member(&mut self, agent_id: &str) -> bool {
        if self.members.len() <= 1 && self.is_member(agent_id) {
            self.validation_error = Some("Cannot remove the last channel member".to_string());
            return false;
        }
        let before = self.members.len();
        self.members.retain(|m| m != agent_id);
        let removed = self.members.len() != before;
        if removed && self.lead_agent_id.as_deref() == Some(agent_id) {
            self.lead_agent_id = self.members.first().cloned();
        }
        if removed {
            self.validation_error = None;
        }
        removed
    }

    /// Toggles membership for `agent_id` in the searchable member checklist.
    pub fn toggle_member(&mut self, agent_id: &str) -> Result<bool, ChannelEditorValidationError> {
        if self.is_member(agent_id) {
            Ok(!self.remove_member(agent_id))
        } else {
            self.add_member(agent_id.to_string())?;
            Ok(true)
        }
    }

    /// Promotes an existing member to `lead_agent_id` (gold `Crown` button).
    pub fn promote_lead(&mut self, agent_id: &str) -> Result<(), ChannelEditorValidationError> {
        if !self.is_member(agent_id) {
            return Err(ChannelEditorValidationError::LeadNotMember(
                agent_id.to_string(),
            ));
        }
        self.lead_agent_id = Some(agent_id.to_string());
        self.validation_error = None;
        Ok(())
    }

    /// Explicitly rejects member drag-reorder (`MEMBER_DRAG_REORDER_SUPPORTED == false`).
    pub fn attempt_member_drag_reorder(
        &mut self,
        _from_index: usize,
        _to_index: usize,
    ) -> Result<(), ChannelEditorValidationError> {
        Err(ChannelEditorValidationError::MemberDragReorderUnsupported)
    }

    /// Selects a channel icon preset (clears custom uploaded image and failed-image state).
    pub fn select_icon(&mut self, name: ChannelIconName) -> ChannelIcon {
        self.image_failed = false;
        self.picture_editor.select_icon(name)
    }

    /// Selects a channel icon hue (defaults icon to `"star"` if none chosen; clears uploaded image).
    pub fn select_hue(&mut self, hue: AvatarHue) -> ChannelIcon {
        self.image_failed = false;
        self.picture_editor.select_hue(hue)
    }

    /// Applies an uploaded image URL and clears any selected icon tile (mutually exclusive).
    pub fn set_uploaded_image_url(&mut self, url: impl Into<String>) {
        let trimmed = url.into().trim().to_string();
        if trimmed.is_empty() {
            self.picture_editor.image_url = None;
        } else {
            self.picture_editor.icon = None;
            self.picture_editor.image_url = Some(trimmed);
            self.image_failed = false;
        }
    }

    /// Normalizes and attaches an uploaded image (`<= 10 MiB` -> `512px <= 512 KiB` WebP), clearing icon.
    pub fn upload_image_bytes(
        &mut self,
        bytes: &[u8],
        mime_hint: Option<&str>,
    ) -> Result<NormalizedAvatarOutput, AvatarNormalizeError> {
        let output = self.picture_editor.upload_image_bytes(bytes, mime_hint)?;
        self.picture_editor.icon = None;
        self.image_failed = false;
        Ok(output)
    }

    /// Marks the active custom image URL as failed so preview falls back to icon or member face cluster.
    pub fn mark_image_failed(&mut self) {
        self.image_failed = true;
    }

    /// Resets both uploaded image and icon tile so the channel reverts to its member face cluster.
    pub fn reset_picture(&mut self) {
        self.picture_editor.reset();
        self.image_failed = false;
    }

    pub fn toggle_picture_popover(&mut self) {
        self.picture_editor.open = !self.picture_editor.open;
    }

    pub fn resolved_icon(&self) -> Option<(ChannelIconName, AvatarHue)> {
        if self.picture_editor.has_image() && !self.image_failed {
            return None;
        }
        resolve_channel_icon_struct(self.picture_editor.icon.as_ref())
    }

    pub fn active_image_url(&self) -> Option<&str> {
        self.picture_editor.image_url.as_deref()
    }

    pub fn channel_members(&self) -> Vec<ChannelMember> {
        self.members
            .iter()
            .map(|agent_id| ChannelMember {
                agent_id: agent_id.clone(),
            })
            .collect()
    }

    /// Builds a wire [`ChannelDraft`] with optional browser policy & isolation override.
    pub fn to_channel_draft(
        &self,
        browser: Option<ChannelBrowser>,
        isolated: Option<bool>,
    ) -> ChannelDraft {
        let icon = if self.picture_editor.has_image() {
            Some(None)
        } else {
            Some(
                resolve_channel_icon_struct(self.picture_editor.icon.as_ref())
                    .map(|(n, h)| channel_icon_from_resolved(n, h)),
            )
        };
        ChannelDraft {
            name: self.name.trim().to_string(),
            title: self.title.trim().to_string(),
            instructions: self.instructions.clone(),
            members: self.channel_members(),
            lead_agent_id: self.lead_agent_id.clone(),
            isolated,
            browser,
            icon,
        }
    }

    /// Validates the channel editor draft against all OpenBot length, member, lead, and icon bounds.
    pub fn validate_draft(&self) -> Result<ChannelDraft, ChannelEditorValidationError> {
        let trimmed_name = self.name.trim();
        let name_len = utf16_len(trimmed_name);
        if name_len < CHANNEL_NAME_MIN_LEN {
            return Err(ChannelEditorValidationError::EmptyName);
        }
        if name_len > CHANNEL_NAME_MAX_LEN {
            return Err(ChannelEditorValidationError::NameTooLong {
                max: CHANNEL_NAME_MAX_LEN,
            });
        }
        if utf16_len(self.title.trim()) > CHANNEL_TITLE_MAX_LEN {
            return Err(ChannelEditorValidationError::TitleTooLong {
                max: CHANNEL_TITLE_MAX_LEN,
            });
        }
        let instructions_limit =
            if self.existing_instructions.as_deref() == Some(self.instructions.as_str()) {
                CHANNEL_STORED_INSTRUCTIONS_MAX_LEN
            } else {
                CHANNEL_INSTRUCTIONS_MAX_LEN
            };
        if utf16_len(&self.instructions) > instructions_limit {
            return Err(ChannelEditorValidationError::InstructionsTooLong {
                max: instructions_limit,
            });
        }
        if self.members.len() < CHANNEL_MEMBERS_MIN {
            return Err(ChannelEditorValidationError::EmptyMembers);
        }
        if self.members.len() > CHANNEL_MEMBERS_MAX {
            return Err(ChannelEditorValidationError::TooManyMembers {
                max: CHANNEL_MEMBERS_MAX,
            });
        }
        let mut seen = HashSet::with_capacity(self.members.len());
        for member_id in &self.members {
            if !is_identifier(member_id) {
                return Err(ChannelEditorValidationError::InvalidMemberId(
                    member_id.clone(),
                ));
            }
            if !seen.insert(member_id.as_str()) {
                return Err(ChannelEditorValidationError::DuplicateMember(
                    member_id.clone(),
                ));
            }
        }
        if let Some(lead) = &self.lead_agent_id {
            if !seen.contains(lead.as_str()) {
                return Err(ChannelEditorValidationError::LeadNotMember(lead.clone()));
            }
        }
        if !self.picture_editor.has_image() {
            if let Some(raw_icon) = &self.picture_editor.icon {
                if resolve_channel_icon(&raw_icon.name, Some(raw_icon.hue)).is_none() {
                    return Err(ChannelEditorValidationError::InvalidIcon(
                        raw_icon.name.clone(),
                    ));
                }
            }
        }

        let draft = self.to_channel_draft(None, None);
        draft
            .validate_strict(self.existing_instructions.as_deref())
            .map_err(|e| ChannelEditorValidationError::Contract(e.to_string()))?;
        Ok(draft)
    }

    pub fn can_submit(&self) -> bool {
        !self.submitting && self.validate_draft().is_ok()
    }

    pub fn create_dialog_layout(&self, palette: &OpenBotPalette) -> ChannelCreateDialogLayout {
        ChannelCreateDialogLayout {
            width_px: CHANNEL_CREATE_DIALOG_WIDTH_PX,
            radius_px: CHANNEL_CREATE_DIALOG_RADIUS_PX,
            surface_hex: palette
                .token("--openbot-bg-surface")
                .unwrap_or("#212121")
                .to_string(),
            selected_members: self.members.len(),
            submit_disabled: !self.can_submit(),
        }
    }
}

pub const CHANNEL_CREATE_DIALOG_WIDTH_PX: f32 = 440.0;
pub const CHANNEL_CREATE_DIALOG_RADIUS_PX: f32 = 14.0;

#[derive(Debug, Clone, PartialEq)]
pub struct ChannelCreateDialogLayout {
    pub width_px: f32,
    pub radius_px: f32,
    pub surface_hex: String,
    pub selected_members: usize,
    pub submit_disabled: bool,
}

/// Complete right-pane `ChannelSettingsPane` controller embedding `ChannelEditorState` plus
/// shared browser policy, isolated context, memories, routines, folders, and archive/restore lifecycle.

/// Live candidate member row (Fabushi bot or Telegram contact) shown in `ChannelCreateDialogModal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelCreateMemberCandidate {
    pub id: String,
    pub user_id: Option<u64>,
    pub username: Option<String>,
    pub name: String,
    pub description: String,
    pub is_bot: bool,
    pub avatar_seed: Option<String>,
    pub avatar_shape: Option<String>,
    pub avatar_hue: Option<AvatarHue>,
    pub avatar_color: Option<String>,
    pub avatar_url: Option<String>,
}

/// Submitted payload when the user clicks `Create` in `ChannelCreateDialogModal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelCreateSubmission {
    pub name: String,
    pub member_user_ids: Vec<u64>,
    pub member_usernames: Vec<String>,
    pub member_agent_ids: Vec<String>,
    pub lead_user_id: Option<u64>,
    pub instructions: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelCreateInputField {
    Name,
    Instructions,
    MemberSearch,
}

/// Interactive OpenBot `ChannelCreateDialog` modal entity (`UI-F11`, `ChannelCreateDialog.tsx`).
/// Owns its own `FocusHandle` and `EntityInputHandler` `canvas` for full macOS/Linux CJK IME.
pub struct ChannelCreateDialogModal {
    pub name: String,
    pub instructions: String,
    pub search_query: String,
    pub active_field: ChannelCreateInputField,
    pub candidates: Vec<ChannelCreateMemberCandidate>,
    pub selected_ids: Vec<String>,
    pub lead_candidate_id: Option<String>,
    pub validation_error: Option<String>,
    pub palette: crate::theme::TdesktopThemePalette,
    pub language_id: String,
    pub focus_handle: FocusHandle,
    pub ime: crate::components::ui::TextInputController,
    pub pending_submit: Option<ChannelCreateSubmission>,
    pub pending_close: bool,
}

impl ChannelCreateDialogModal {
    pub fn new(
        candidates: Vec<ChannelCreateMemberCandidate>,
        palette: crate::theme::TdesktopThemePalette,
        language_id: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            name: String::new(),
            instructions: String::new(),
            search_query: String::new(),
            active_field: ChannelCreateInputField::Name,
            candidates,
            selected_ids: Vec::new(),
            lead_candidate_id: None,
            validation_error: None,
            palette,
            language_id: language_id.into(),
            focus_handle: cx.focus_handle(),
            ime: crate::components::ui::TextInputController::new(),
            pending_submit: None,
            pending_close: false,
        }
    }

    pub fn set_theme_and_locale(
        &mut self,
        palette: crate::theme::TdesktopThemePalette,
        language_id: impl Into<String>,
    ) {
        self.palette = palette;
        self.language_id = language_id.into();
    }

    pub fn take_pending_submit(&mut self) -> Option<ChannelCreateSubmission> {
        self.pending_submit.take()
    }

    pub fn take_pending_close(&mut self) -> bool {
        std::mem::take(&mut self.pending_close)
    }

    fn effective_name_with_preedit(&self) -> String {
        if self.active_field == ChannelCreateInputField::Name {
            if let Some(pre) = self.ime.ime_preedit.as_deref().filter(|s| !s.is_empty()) {
                return format!("{}{}", self.name, pre);
            }
        }
        self.name.clone()
    }

    pub fn can_submit(&self) -> bool {
        let effective = self.effective_name_with_preedit();
        let trimmed = effective.trim();
        !trimmed.is_empty()
            && utf16_len(trimmed) <= CHANNEL_NAME_MAX_LEN
            && !self.selected_ids.is_empty()
    }

    pub fn filtered_candidates(&self) -> Vec<&ChannelCreateMemberCandidate> {
        let q = self.search_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.candidates.iter().collect();
        }
        self.candidates
            .iter()
            .filter(|c| {
                c.name.to_ascii_lowercase().contains(&q)
                    || c.description.to_ascii_lowercase().contains(&q)
                    || c.username
                        .as_deref()
                        .is_some_and(|u| u.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }

    fn first_selected_bot_candidate_id(&self) -> Option<String> {
        self.selected_ids.iter().find_map(|sid| {
            self.candidates
                .iter()
                .find(|c| &c.id == sid && c.is_bot)
                .map(|c| c.id.clone())
        })
    }

    pub fn set_lead_candidate(&mut self, id: &str) {
        let is_selected_bot = self.selected_ids.iter().any(|s| s == id)
            && self.candidates.iter().any(|c| c.id == id && c.is_bot);
        if is_selected_bot {
            self.lead_candidate_id = Some(id.to_string());
        }
    }

    pub fn toggle_member(&mut self, id: &str) {
        if let Some(pos) = self.selected_ids.iter().position(|s| s == id) {
            self.selected_ids.remove(pos);
            if self.lead_candidate_id.as_deref() == Some(id) {
                self.lead_candidate_id = self.first_selected_bot_candidate_id();
            }
        } else if self.selected_ids.len() < CHANNEL_MEMBERS_MAX {
            self.selected_ids.push(id.to_string());
            if self.lead_candidate_id.is_none()
                && self.candidates.iter().any(|c| c.id == id && c.is_bot)
            {
                self.lead_candidate_id = Some(id.to_string());
            }
        }
        self.validation_error = None;
    }

    pub fn request_close(&mut self, cx: &mut Context<Self>) {
        self.ime.clear_ime_state();
        self.pending_close = true;
        cx.notify();
    }

    pub fn try_submit(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.active_field,
            ChannelCreateInputField::Name | ChannelCreateInputField::Instructions
        ) {
            if let Some(pre) = self.ime.ime_preedit.take().filter(|s| !s.is_empty()) {
                self.insert_committed_text(&pre, cx);
            }
        }
        let trimmed = self.name.trim();
        if trimmed.is_empty() {
            self.validation_error = Some(
                crate::i18n::tr_str(
                    &self.language_id,
                    "请输入群聊名称",
                    "Channel name is required",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if utf16_len(trimmed) > CHANNEL_NAME_MAX_LEN {
            self.validation_error = Some(
                crate::i18n::tr_str(
                    &self.language_id,
                    "群聊名称不能超过 80 个字符",
                    "Channel name cannot exceed 80 characters",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if self.selected_ids.is_empty() {
            self.validation_error = Some(
                crate::i18n::tr_str(
                    &self.language_id,
                    "请至少选择 1 位助手或成员",
                    "Select at least one agent or member",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if self.selected_ids.len() > CHANNEL_MEMBERS_MAX {
            self.validation_error = Some(
                crate::i18n::tr_str(
                    &self.language_id,
                    "群聊成员最多支持 100 位",
                    "Channel cannot exceed 100 members",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let mut editor_state = ChannelEditorState::new_create();
        editor_state.name = trimmed.to_string();
        for sid in &self.selected_ids {
            if let Err(err) = editor_state.add_member(sid.clone()) {
                self.validation_error = Some(err.to_string());
                cx.notify();
                return;
            }
        }
        let created_preview = match editor_state.validate_draft() {
            Ok(conv) => conv,
            Err(err) => {
                self.validation_error = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        let resolved_name = created_preview.name;
        let mut member_user_ids = Vec::new();
        let mut member_usernames = Vec::new();
        let mut member_agent_ids = Vec::new();
        for sid in &self.selected_ids {
            if let Some(c) = self.candidates.iter().find(|cand| &cand.id == sid) {
                if let Some(uid) = c.user_id {
                    if !member_user_ids.contains(&uid) {
                        member_user_ids.push(uid);
                    }
                }
                if let Some(ref uname) = c.username {
                    let clean = uname.trim().trim_start_matches('@').to_string();
                    if !clean.is_empty() && !member_usernames.contains(&clean) {
                        member_usernames.push(clean);
                    }
                }
                if c.is_bot {
                    member_agent_ids.push(c.id.clone());
                }
            }
        }
        let effective_lead_cid = self
            .lead_candidate_id
            .clone()
            .filter(|lid| self.selected_ids.iter().any(|s| s == lid))
            .or_else(|| self.first_selected_bot_candidate_id());
        let lead_user_id = effective_lead_cid.and_then(|lid| {
            self.candidates
                .iter()
                .find(|c| c.id == lid && c.is_bot)
                .and_then(|c| c.user_id)
        });
        let instructions = {
            let trimmed_instr = self.instructions.trim();
            (!trimmed_instr.is_empty()).then(|| trimmed_instr.to_string())
        };
        self.ime.clear_ime_state();
        self.pending_submit = Some(ChannelCreateSubmission {
            name: resolved_name,
            member_user_ids,
            member_usernames,
            member_agent_ids,
            lead_user_id,
            instructions,
        });
        self.pending_close = true;
        cx.notify();
    }

    fn active_text(&self) -> &str {
        match self.active_field {
            ChannelCreateInputField::Name => &self.name,
            ChannelCreateInputField::Instructions => &self.instructions,
            ChannelCreateInputField::MemberSearch => &self.search_query,
        }
    }

    fn active_text_mut(&mut self) -> &mut String {
        match self.active_field {
            ChannelCreateInputField::Name => &mut self.name,
            ChannelCreateInputField::Instructions => &mut self.instructions,
            ChannelCreateInputField::MemberSearch => &mut self.search_query,
        }
    }

    fn active_field_utf16_limit(&self) -> usize {
        match self.active_field {
            ChannelCreateInputField::Name => CHANNEL_NAME_MAX_LEN,
            ChannelCreateInputField::Instructions => CHANNEL_INSTRUCTIONS_MAX_LEN,
            ChannelCreateInputField::MemberSearch => 120,
        }
    }

    fn truncate_to_utf16_limit(text: &mut String, limit: usize) {
        if utf16_len(text) <= limit {
            return;
        }
        let mut out = String::with_capacity(text.len());
        let mut u16_acc = 0usize;
        for ch in text.chars() {
            let n = ch.len_utf16();
            if u16_acc + n > limit {
                break;
            }
            out.push(ch);
            u16_acc += n;
        }
        *text = out;
    }

    fn try_unified_shortcut(&mut self, key: &str, is_shift: bool, cx: &mut Context<Self>) -> bool {
        let key_lower = key.to_ascii_lowercase();
        if key_lower == "u" {
            self.ime.clear_ime_state();
            self.active_text_mut().clear();
            crate::components::ui::unified_input_force_reset(
                cx,
                crate::components::ui::ImeAnchorKey::ChannelCreateModal,
            );
            self.validation_error = None;
            cx.notify();
            return true;
        }
        if !matches!(
            key_lower.as_str(),
            "a" | "c" | "x" | "v" | "z" | "y" | "left" | "right" | "up" | "down" | "backspace" | "delete"
        ) {
            return false;
        }
        let clip_text = if key_lower == "v" {
            cx.read_from_clipboard().and_then(|c| c.text())
        } else {
            None
        };
        let limit = self.active_field_utf16_limit();
        let mut buf = self.active_text().to_string();
        let out = crate::components::ui::unified_input_edit(
            cx,
            crate::components::ui::ImeAnchorKey::ChannelCreateModal,
            &mut buf,
            |st, text| st.apply_shortcut(text, &key_lower, is_shift, false, false, clip_text.as_deref()),
        );
        if !out.handled {
            return false;
        }
        if let Some(clip) = out.write_clipboard {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(clip));
        }
        if out.mutated {
            Self::truncate_to_utf16_limit(&mut buf, limit);
            *self.active_text_mut() = buf.clone();
            crate::components::ui::unified_input_with_mut(
                cx,
                crate::components::ui::ImeAnchorKey::ChannelCreateModal,
                &buf,
                |st| st.reconcile(&buf),
            );
            self.validation_error = None;
            self.ime.clear_ime_state();
        }
        crate::components::ui::notify_caret_activity();
        cx.notify();
        true
    }

    fn try_unified_non_char(
        &mut self,
        key: &str,
        is_shift: bool,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let key_lower = key.to_ascii_lowercase();
        if !matches!(
            key_lower.as_str(),
            "backspace" | "delete" | "left" | "right" | "home" | "end"
        ) {
            return false;
        }
        let mut buf = self.active_text().to_string();
        let out = crate::components::ui::unified_input_edit(
            cx,
            crate::components::ui::ImeAnchorKey::ChannelCreateModal,
            &mut buf,
            |st, text| st.apply_non_char_key(text, &key_lower, is_shift, is_alt, false),
        );
        if out.handled {
            if out.mutated {
                *self.active_text_mut() = buf;
                self.validation_error = None;
            }
            crate::components::ui::notify_caret_activity();
            cx.notify();
            return true;
        }
        false
    }

    pub fn insert_committed_text(&mut self, raw: &str, cx: &mut Context<Self>) {
        let clean = crate::components::ui::sanitize_paste_text(raw, false);
        if clean.is_empty() {
            return;
        }
        let limit = self.active_field_utf16_limit();
        let mut buf = self.active_text().to_string();
        let mutated = crate::components::ui::unified_input_edit(
            cx,
            crate::components::ui::ImeAnchorKey::ChannelCreateModal,
            &mut buf,
            |st, text| st.insert_text(text, &clean),
        );
        if mutated {
            Self::truncate_to_utf16_limit(&mut buf, limit);
            *self.active_text_mut() = buf.clone();
            crate::components::ui::unified_input_with_mut(
                cx,
                crate::components::ui::ImeAnchorKey::ChannelCreateModal,
                &buf,
                |st| st.reconcile(&buf),
            );
        }
        self.validation_error = None;
        self.ime.clear_preedit();
        crate::components::ui::notify_caret_activity();
        cx.notify();
    }
}

impl ChannelCreateDialogModal {
    /// Window-level key handler wired to `.on_key_down(...)` so GPUI's native macOS
    /// `NSTextInputClient` / Linux IME routes printable characters (including Chinese Pinyin)
    /// cleanly through `EntityInputHandler` without being swallowed by `cx.stop_propagation()`.
    pub fn handle_window_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let cmd = mods.platform || mods.control;

        if cmd && !mods.alt && self.try_unified_shortcut(key, mods.shift, cx) {
            cx.stop_propagation();
            return;
        }

        // While the OS IME is actively composing preedit (e.g. macOS Pinyin candidate bar),
        // let all non-Cmd keys (Backspace, Space, digits, arrows, Enter, Escape, letters)
        // pass through to `NSTextInputClient::interpretKeyEvents:`.
        if self.ime.has_preedit() {
            return;
        }

        if key.eq_ignore_ascii_case("escape") {
            cx.stop_propagation();
            self.request_close(cx);
            return;
        }
        if key.eq_ignore_ascii_case("tab") {
            cx.stop_propagation();
            self.ime.clear_ime_state();
            crate::components::ui::unified_input_force_reset(
                cx,
                crate::components::ui::ImeAnchorKey::ChannelCreateModal,
            );
            self.active_field = match self.active_field {
                ChannelCreateInputField::Name => ChannelCreateInputField::Instructions,
                ChannelCreateInputField::Instructions => ChannelCreateInputField::MemberSearch,
                ChannelCreateInputField::MemberSearch => ChannelCreateInputField::Name,
            };
            cx.notify();
            return;
        }
        if key.eq_ignore_ascii_case("enter") {
            cx.stop_propagation();
            if self.ime.take_just_committed() {
                return;
            }
            self.try_submit(cx);
            return;
        }
        if !cmd && self.try_unified_non_char(key, mods.shift, mods.alt, cx) {
            cx.stop_propagation();
        }
        // Printable characters (`space`, `key_char`) are intentionally NOT stopped here so
        // GPUI routes both ASCII (`insertText:`) and CJK Pinyin (`setMarkedText:`) through
        // `EntityInputHandler`.
    }

    /// Synthetic/test key handler (for unit tests without OS `NSTextInputClient`).
    pub fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let cmd = mods.platform || mods.control;

        if key.eq_ignore_ascii_case("escape") {
            cx.stop_propagation();
            self.request_close(cx);
            return;
        }
        if key.eq_ignore_ascii_case("tab") {
            cx.stop_propagation();
            self.ime.clear_ime_state();
            crate::components::ui::unified_input_force_reset(
                cx,
                crate::components::ui::ImeAnchorKey::ChannelCreateModal,
            );
            self.active_field = match self.active_field {
                ChannelCreateInputField::Name => ChannelCreateInputField::Instructions,
                ChannelCreateInputField::Instructions => ChannelCreateInputField::MemberSearch,
                ChannelCreateInputField::MemberSearch => ChannelCreateInputField::Name,
            };
            cx.notify();
            return;
        }
        if key.eq_ignore_ascii_case("enter") {
            cx.stop_propagation();
            if self.ime.has_preedit() {
                if let Some(p) = self.ime.ime_preedit.take().filter(|s| !s.is_empty()) {
                    self.insert_committed_text(&p, cx);
                }
                return;
            }
            if self.ime.take_just_committed() {
                return;
            }
            if self.can_submit() {
                self.try_submit(cx);
            }
            return;
        }
        if cmd && !mods.alt && self.try_unified_shortcut(key, mods.shift, cx) {
            cx.stop_propagation();
            return;
        }
        if key.eq_ignore_ascii_case("backspace") && self.ime.has_preedit() {
            cx.stop_propagation();
            self.ime.clear_preedit();
            cx.notify();
            return;
        }
        if !cmd && self.try_unified_non_char(key, mods.shift, mods.alt, cx) {
            cx.stop_propagation();
            return;
        }
        if !cmd && !mods.alt {
            if self.ime.has_preedit() || self.ime.take_just_committed() {
                return;
            }
            if key == "space" {
                cx.stop_propagation();
                self.insert_committed_text(" ", cx);
            } else if let Some(ref kc) = event.keystroke.key_char {
                if !kc.chars().all(|c| c.is_control()) {
                    cx.stop_propagation();
                    self.insert_committed_text(kc, cx);
                }
            }
        }
    }
}

impl EntityInputHandler for ChannelCreateDialogModal {
    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        _adjusted_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let full = crate::components::ui::unified_input_combined_text(
            cx,
            crate::components::ui::ImeAnchorKey::ChannelCreateModal,
            self.active_text(),
            self.ime.ime_preedit.as_deref(),
        );
        let start = crate::components::ui::utf16_offset_to_utf8(&full, range_utf16.start);
        let end = crate::components::ui::utf16_offset_to_utf8(&full, range_utf16.end).max(start);
        Some(full.get(start..end).unwrap_or("").to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(crate::components::ui::unified_input_utf16_selection(
            cx,
            crate::components::ui::ImeAnchorKey::ChannelCreateModal,
            self.active_text(),
            self.ime.ime_preedit.as_deref(),
        ))
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        crate::components::ui::unified_input_marked_utf16_range(
            cx,
            crate::components::ui::ImeAnchorKey::ChannelCreateModal,
            self.active_text(),
            self.ime.ime_preedit.as_deref(),
        )
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.ime.ime_preedit.take().filter(|s| !s.is_empty()) {
            self.insert_committed_text(&p, cx);
            self.ime.mark_ime_committed();
            return;
        }
        self.ime.clear_ime_state();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_composing = self.ime.has_preedit();
        let pre_before = self.ime.ime_preedit.clone();
        self.ime.clear_ime_state();
        let clean = crate::components::ui::sanitize_paste_text(text, false);
        let limit = self.active_field_utf16_limit();
        let mut buf = self.active_text().to_string();
        let mutated = crate::components::ui::unified_input_edit(
            cx,
            crate::components::ui::ImeAnchorKey::ChannelCreateModal,
            &mut buf,
            |st, dst| st.apply_ime_replace(dst, range_utf16, &clean, pre_before.as_deref(), false),
        );
        if mutated {
            Self::truncate_to_utf16_limit(&mut buf, limit);
            *self.active_text_mut() = buf.clone();
            crate::components::ui::unified_input_with_mut(
                cx,
                crate::components::ui::ImeAnchorKey::ChannelCreateModal,
                &buf,
                |st| st.reconcile(&buf),
            );
            self.validation_error = None;
            crate::components::ui::notify_caret_activity();
            if was_composing && !clean.is_empty() {
                self.ime.mark_ime_committed();
            }
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range_utf16: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if new_text.is_empty() {
            self.ime.clear_ime_state();
        } else {
            self.ime.ime_preedit = Some(new_text.to_string());
            self.ime.clear_commit_fence();
        }
        crate::components::ui::notify_caret_activity();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let container =
            crate::components::ui::effective_ime_container_bounds(element_bounds, window);
        let chars = self.active_text().chars().count()
            + self
                .ime
                .ime_preedit
                .as_deref()
                .map_or(0, |p| p.chars().count());
        let caret_x = container.origin.x + px(28.0 + (chars as f32 * 8.5).min(280.0));
        let y_off = match self.active_field {
            ChannelCreateInputField::Name => 112.0,
            ChannelCreateInputField::Instructions => 182.0,
            ChannelCreateInputField::MemberSearch => 258.0,
        };
        let fallback = Bounds::new(
            point(caret_x, container.origin.y + px(y_off)),
            size(px(2.0), px(22.0)),
        );
        Some(crate::components::ui::resolve_ime_bounds_for_window(
            window,
            crate::components::ui::ImeAnchorKey::ChannelCreateModal,
            self.ime.has_preedit(),
            fallback,
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(crate::components::ui::utf16_len(self.active_text()))
    }
}

impl Render for ChannelCreateDialogModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ob = self.palette.openbot_palette();
        let is_dark = self.palette.mode.is_dark();
        let lang = self.language_id.as_str();
        let is_zh = lang.starts_with("zh");
        let vp_h = f32::from(window.viewport_size().height).max(480.0);
        let scrim = if is_dark {
            hsla(0.0, 0.0, 0.0, 0.52)
        } else {
            hsla(0.0, 0.0, 0.0, 0.28)
        };
        let input_bg: Rgba = if is_dark {
            rgb(0x1E1E1E).into()
        } else {
            ob.bg_canvas()
        };
        let hover_bg = ob.hover();
        let focus_border = ob.text_dim();
        let idle_border = ob.border_strong_hairline();

        let ime_entity = cx.entity().clone();
        let ime_focus = self.focus_handle.clone();
        let ime_canvas = canvas(
            move |_, _, _| {},
            move |bounds, _, window, cx| {
                window.handle_input(
                    &ime_focus,
                    ElementInputHandler::new(bounds, ime_entity.clone()),
                    cx,
                );
            },
        )
        .absolute()
        .inset_0()
        .size_full();

        let preedit = self.ime.ime_preedit.clone().unwrap_or_default();
        let name_focused = self.active_field == ChannelCreateInputField::Name;
        let instructions_focused = self.active_field == ChannelCreateInputField::Instructions;
        let search_focused = self.active_field == ChannelCreateInputField::MemberSearch;
        let name_base = self.name.clone();
        let name_preedit = if name_focused {
            preedit.clone()
        } else {
            String::new()
        };
        let instructions_base = self.instructions.clone();
        let instructions_preedit = if instructions_focused {
            preedit.clone()
        } else {
            String::new()
        };
        let search_base = self.search_query.clone();
        let search_preedit = if search_focused {
            preedit
        } else {
            String::new()
        };

        let filtered: Vec<ChannelCreateMemberCandidate> =
            self.filtered_candidates().into_iter().cloned().collect();
        let selected_count = self.selected_ids.len();
        let can_submit = self.can_submit();

        let mut list = div()
            .id("channel-create-member-scroll")
            .w_full()
            .max_h(px(280.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.0));

        if filtered.is_empty() {
            list = list.child(
                div()
                    .py(px(24.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .text_color(ob.text_muted())
                    .child(if self.candidates.is_empty() {
                        if is_zh {
                            "暂无可添加的助手或联系人"
                        } else {
                            "No agents or contacts available"
                        }
                    } else if is_zh {
                        "未找到匹配的成员"
                    } else {
                        "No matching agents or contacts"
                    }),
            );
        } else {
            let active_lead_id = self
                .lead_candidate_id
                .clone()
                .or_else(|| self.first_selected_bot_candidate_id());
            for (idx, cand) in filtered.into_iter().enumerate() {
                let is_checked = self.selected_ids.iter().any(|s| s == &cand.id);
                let is_lead = is_checked
                    && cand.is_bot
                    && active_lead_id.as_deref() == Some(cand.id.as_str());
                let cid = cand.id.clone();
                let lead_cid = cand.id.clone();
                let avatar_el: AnyElement = if cand.is_bot {
                    let seed = cand.avatar_seed.as_deref().unwrap_or(&cand.name);
                    let color_hint = cand.avatar_color.clone().or_else(|| {
                        cand.avatar_hue
                            .map(|h| avatar_head_color(seed, Some(h), None))
                    });
                    crate::components::avatar::render_canonical_bot_avatar(
                        seed,
                        cand.avatar_shape.as_deref(),
                        color_hint.as_deref(),
                        24.0,
                        AvatarMood::Idle,
                        None,
                        is_dark,
                    )
                    .into_any_element()
                } else {
                    let initial: String = cand
                        .name
                        .chars()
                        .filter(|c| !c.is_whitespace())
                        .take(1)
                        .collect::<String>()
                        .to_uppercase();
                    div()
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(rgb(self.palette.peer_avatar_color(
                            cand.user_id.unwrap_or(idx as u64) as i64,
                        )))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .child(if initial.is_empty() {
                            "?".to_string()
                        } else {
                            initial
                        })
                        .into_any_element()
                };
                let check_bg = if is_checked {
                    ob.surface_light()
                } else {
                    input_bg
                };
                let row_bg = if is_checked {
                    ob.accent_soft()
                } else {
                    hsla(0.0, 0.0, 0.0, 0.0).into()
                };
                list = list.child(
                    div()
                        .id(("channel-create-cand-row", idx))
                        .w_full()
                        .h(px(40.0))
                        .px(px(8.0))
                        .rounded(px(8.0))
                        .bg(row_bg)
                        .hover(move |s| s.bg(hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(9.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_member(&cid);
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w(px(16.0))
                                .h(px(16.0))
                                .flex_shrink_0()
                                .rounded(px(4.0))
                                .bg(check_bg)
                                .border_1()
                                .border_color(if is_checked { ob.surface_light() } else { idle_border })
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(is_checked, |b| {
                                    b.child(crate::views::stage::openbot_stage_chrome::openbot_stage_icon(
                                        crate::views::stage::openbot_stage_chrome::OpenBotStageIcon::Check,
                                        11.0,
                                        ob.text_on_light(),
                                    ))
                                }),
                        )
                        .child(avatar_el)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(cand.name),
                                )
                                .when(!cand.description.trim().is_empty(), |col| {
                                    col.child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(11.5))
                                            .text_color(ob.text_muted())
                                            .child(cand.description),
                                    )
                                }),
                        )
                        .when(cand.is_bot && is_checked, |row| {
                            row.child(
                                div()
                                    .id(("channel-create-lead-btn", idx))
                                    .flex_shrink_0()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(6.0))
                                    .cursor_pointer()
                                    .bg(if is_lead {
                                        rgba(0xF59E0B2E)
                                    } else {
                                        ob.bg_control_active()
                                    })
                                    .border_1()
                                    .border_color(if is_lead {
                                        rgba(0xF59E0B73)
                                    } else {
                                        rgba(0x00000000)
                                    })
                                    .text_size(px(10.5))
                                    .font_weight(if is_lead {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if is_lead {
                                        rgb(0xD97706).into()
                                    } else {
                                        ob.text_muted()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.set_lead_candidate(&lead_cid);
                                            cx.notify();
                                        }),
                                    )
                                    .child(if is_lead {
                                        if is_zh { "♛ 主理人" } else { "♛ Lead" }
                                    } else if is_zh {
                                        "设为主理人"
                                    } else {
                                        "Set Lead"
                                    }),
                            )
                        })
                        .when(cand.is_bot && !is_checked, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .bg(ob.bg_control_active())
                                    .text_size(px(10.5))
                                    .text_color(ob.text_muted())
                                    .child(if is_zh { "助手" } else { "Agent" }),
                            )
                        }),
                );
            }
        }

        let mut editor_state = ChannelEditorState::new_create();
        editor_state.name = self.effective_name_with_preedit();
        editor_state.members = self.selected_ids.clone();
        let dlg_layout = editor_state.create_dialog_layout(&ob);
        let card_surface = rgb(
            crate::views::content_hub::apple_primitives::parse_hex_color(
                &dlg_layout.surface_hex,
                0x212121,
            ),
        );
        let card = div()
            .id("openbot-channel-create-dialog-card")
            .relative()
            .w(px(dlg_layout.width_px))
            .max_w_full()
            .max_h(px((vp_h - 48.0).max(360.0)))
            .rounded(px(dlg_layout.radius_px))
            .bg(card_surface)
            .border_1()
            .border_color(ob.border_strong_hairline())
            .shadow(self.palette.popover_shadows())
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .flex()
            .flex_col()
            .child(ime_canvas)
            .child(
                div()
                    .px(px(16.0))
                    .py(px(14.0))
                    .border_b_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(if is_zh { "新建群聊" } else { "New channel" }),
                    )
                    .child(
                        div()
                            .id("channel-create-close-btn")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(6.0))
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.request_close(cx);
                                }),
                            )
                            .child(crate::views::stage::openbot_stage_chrome::openbot_stage_icon(
                                crate::views::stage::openbot_stage_chrome::OpenBotStageIcon::Close,
                                15.0,
                                ob.text_muted(),
                            )),
                    ),
            )
            .child(
                div()
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .when_some(self.validation_error.clone(), |col, err| {
                        col.child(
                            div()
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(ob.rgba("--openbot-danger-soft").unwrap_or_else(|| ob.danger()))
                                .text_size(px(12.5))
                                .text_color(ob.danger())
                                .child(err),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_secondary())
                                    .child(if is_zh { "名称 *" } else { "Name *" }),
                            )
                            .child(
                                div()
                                    .id("channel-create-name-input")
                                    .h(px(38.0))
                                    .px(px(12.0))
                                    .rounded(px(8.0))
                                    .bg(input_bg)
                                    .border_1()
                                    .border_color(if name_focused { focus_border } else { idle_border })
                                    .cursor_text()
                                    .flex()
                                    .items_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, window, cx| {
                                            cx.stop_propagation();
                                            if this.active_field != ChannelCreateInputField::Name {
                                                this.ime.clear_ime_state();
                                                this.active_field = ChannelCreateInputField::Name;
                                            }
                                            window.focus(&this.focus_handle);
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        crate::components::ui::render_unified_single_line_input(
                                            &name_base,
                                            (!name_preedit.is_empty()).then_some(name_preedit.as_str()),
                                            if is_zh {
                                                "例如：产品设计讨论组"
                                            } else {
                                                "e.g. Design Sync"
                                            },
                                            name_focused,
                                            false,
                                            false,
                                            14.0,
                                            crate::components::ui::ImeAnchorKey::ChannelCreateModal,
                                            &self.palette,
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_secondary())
                                    .child(if is_zh {
                                        "群聊指令（可选）"
                                    } else {
                                        "Instructions (optional)"
                                    }),
                            )
                            .child(
                                div()
                                    .id("channel-create-instructions-input")
                                    .h(px(36.0))
                                    .px(px(12.0))
                                    .rounded(px(8.0))
                                    .bg(input_bg)
                                    .border_1()
                                    .border_color(if instructions_focused {
                                        focus_border
                                    } else {
                                        idle_border
                                    })
                                    .cursor_text()
                                    .flex()
                                    .items_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, window, cx| {
                                            cx.stop_propagation();
                                            if this.active_field
                                                != ChannelCreateInputField::Instructions
                                            {
                                                this.ime.clear_ime_state();
                                                this.active_field =
                                                    ChannelCreateInputField::Instructions;
                                            }
                                            crate::components::ui::notify_caret_activity();
                                            window.focus(&this.focus_handle);
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        crate::components::ui::render_unified_single_line_input(
                                            &instructions_base,
                                            (!instructions_preedit.is_empty())
                                                .then_some(instructions_preedit.as_str()),
                                            if is_zh {
                                                "例如：本群用于产品评审，默认简洁中文输出"
                                            } else {
                                                "e.g. Shared rules or goals for agents in this channel"
                                            },
                                            instructions_focused,
                                            false,
                                            false,
                                            13.0,
                                            crate::components::ui::ImeAnchorKey::ChannelCreateModal,
                                            &self.palette,
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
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
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ob.text_secondary())
                                            .child(if is_zh { "添加助手或成员 *" } else { "Add agents *" }),
                                    )
                                    .when(selected_count > 0, |r| {
                                        r.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(ob.text_muted())
                                                .child(if is_zh {
                                                    format!("已选 {selected_count} · ♛ 默认调度主理人")
                                                } else {
                                                    format!("{selected_count} selected · ♛ Lead router")
                                                }),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .id("channel-create-member-search")
                                    .h(px(34.0))
                                    .px(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(input_bg)
                                    .border_1()
                                    .border_color(if search_focused { focus_border } else { idle_border })
                                    .cursor_text()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, window, cx| {
                                            cx.stop_propagation();
                                            if this.active_field != ChannelCreateInputField::MemberSearch {
                                                this.ime.clear_ime_state();
                                                this.active_field = ChannelCreateInputField::MemberSearch;
                                            }
                                            crate::components::ui::notify_caret_activity();
                                            window.focus(&this.focus_handle);
                                            cx.notify();
                                        }),
                                    )
                                    .child(crate::views::stage::openbot_stage_chrome::openbot_stage_icon(
                                        crate::views::stage::openbot_stage_chrome::OpenBotStageIcon::Search,
                                        14.0,
                                        ob.text_muted(),
                                    ))
                                    .child(
                                        crate::components::ui::render_unified_single_line_input(
                                            &search_base,
                                            (!search_preedit.is_empty())
                                                .then_some(search_preedit.as_str()),
                                            if is_zh {
                                                "搜索助手或联系人…"
                                            } else {
                                                "Search agents or contacts…"
                                            },
                                            search_focused,
                                            false,
                                            false,
                                            13.0,
                                            crate::components::ui::ImeAnchorKey::ChannelCreateModal,
                                            &self.palette,
                                        ),
                                    ),
                            )
                            .child(list),
                    ),
            )
            .child(
                div()
                    .px(px(16.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("channel-create-cancel-btn")
                            .h(px(32.0))
                            .px(px(14.0))
                            .rounded(px(8.0))
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(13.0))
                            .text_color(ob.text_muted())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.request_close(cx);
                                }),
                            )
                            .child(if is_zh { "取消" } else { "Cancel" }),
                    )
                    .child(
                        div()
                            .id("channel-create-submit-btn")
                            .h(px(32.0))
                            .px(px(16.0))
                            .rounded(px(8.0))
                            .bg(ob.surface_light())
                            .cursor_pointer()
                            .when(!can_submit, |el| el.opacity(0.45))
                            .when(can_submit, |el| el.hover(|s| s.opacity(0.88)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.try_submit(cx);
                                }),
                            )
                            .flex()
                            .items_center()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_on_light())
                            .child(if is_zh { "创建" } else { "Create" }),
                    ),
            );

        div()
            .id("openbot-channel-create-backdrop")
            .track_focus(&self.focus_handle)
            .key_context("ChannelCreateDialogModal")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.handle_window_key_down(event, cx);
            }))
            .absolute()
            .inset_0()
            .bg(scrim)
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.request_close(cx);
                }),
            )
            .child(card)
    }
}
