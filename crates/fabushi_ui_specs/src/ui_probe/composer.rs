//! Headless `composer-queue-sidepanel` probe evaluator (`OB-F16`).

use std::collections::HashMap;

use openbot_contracts::limits::{ATTACHMENT_LIMITS, INPUT_LIMITS};
use openbot_contracts::mentions::{MentionableAgentInfo, agent_mention_rank};
use openbot_contracts::queue::AttachmentKind;
use openbot_contracts::tags::EVERYONE_MENTION;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::UiProbeError;

pub const COMPOSER_PASTED_TEXT_LIMIT: usize = INPUT_LIMITS.pasted_text;
pub const COMPOSER_MESSAGE_TEXT_LIMIT: usize = INPUT_LIMITS.message_text;
pub const COMPOSER_ATTACHMENT_FILE_BYTES: usize = ATTACHMENT_LIMITS.file_bytes;
pub const COMPOSER_ATTACHMENT_TOTAL_BYTES: usize = ATTACHMENT_LIMITS.total_bytes;
pub const COMPOSER_ATTACHMENTS_LIMIT: usize = INPUT_LIMITS.attachments;
pub const COMPOSER_DRAFT_ATTACHMENTS_LIMIT: usize = INPUT_LIMITS.draft_attachments;
pub const THREAD_SEARCH_DELAY_MS: u64 = 150;
pub const THREAD_SEARCH_MIN_QUERY: usize = 3;
pub const THREAD_SEARCH_ROWS: usize = 5;
pub const PASTED_TEXT_FILE_NAME: &str = "pasted-text.txt";

pub const AT_PICKER_ALL_SECTIONS: [&str; 5] = ["agents", "files", "tabs", "threads", "messages"];
pub const AT_PICKER_SHORT_QUERY_SECTIONS: [&str; 4] = ["agents", "files", "tabs", "threads"];

pub const PILL_LEVELS: usize = 12;
pub const ROUTINE_STEER_BADGE: &str = "Not steered";
pub const ROUTINE_STEER_TOOLTIP: &str = "Routine run";

pub const SETTINGS_PANEL_DEFAULT: f32 = 360.0;
pub const MAX_SIDE_SPLITS: usize = 2;
pub const SIDE_SPLIT_MIN: f32 = 120.0;
pub const SIDE_MAIN_GROUP_MIN: f32 = 160.0;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposerSkillEntry {
    pub slug: String,
    pub name: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposerMcpEntry {
    pub id: String,
    pub name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposerAttachmentDraft {
    pub name: String,
    pub size_bytes: u64,
    pub kind: AttachmentKind,
}

impl ComposerAttachmentDraft {
    pub fn from_raw(name: impl Into<String>, size_bytes: u64, kind: &str) -> Self {
        let parsed_kind = if kind.trim().eq_ignore_ascii_case("image") {
            AttachmentKind::Image
        } else {
            AttachmentKind::File
        };
        Self {
            name: name.into(),
            size_bytes,
            kind: parsed_kind,
        }
    }

    pub const fn is_image(&self) -> bool {
        matches!(self.kind, AttachmentKind::Image)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtPickerAgentItem {
    pub id: String,
    pub name: String,
    pub rank: u8,
    pub is_everyone: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtPickerResolution {
    pub query: String,
    pub at_sections: Vec<String>,
    pub everyone_shown: bool,
    pub messages_debounce_ms: u64,
    pub messages_min_query: usize,
    pub agents: Vec<AtPickerAgentItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DollarPickerItemKind {
    Skill,
    Mcp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DollarPickerItem {
    pub kind: DollarPickerItemKind,
    pub id: String,
    pub name: String,
    pub display_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    pub rank: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillProblemEntry {
    pub slug: String,
    pub name: String,
    pub status: String,
    pub repair_hint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DollarPickerResolution {
    pub query: String,
    pub dollar_items: Vec<DollarPickerItem>,
    pub skill_problems: Vec<SkillProblemEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasteResult {
    pub pasted_as_file: bool,
    pub pasted_file_name: Option<String>,
    pub inline_text_length: usize,
}

fn substring_rank(needle_lower: &str, primary: &str, secondary: &str) -> Option<u8> {
    if needle_lower.is_empty() {
        return Some(0);
    }
    let p_lower = primary.to_lowercase();
    let s_lower = secondary.to_lowercase();
    if p_lower == needle_lower || s_lower == needle_lower {
        Some(0)
    } else if p_lower.starts_with(needle_lower) || s_lower.starts_with(needle_lower) {
        Some(1)
    } else if p_lower.contains(needle_lower) {
        Some(2)
    } else if s_lower.contains(needle_lower) {
        Some(3)
    } else {
        None
    }
}

pub fn resolve_at_picker(
    query: &str,
    in_channel: bool,
    agents: &[(String, String)],
) -> AtPickerResolution {
    let trimmed = query.trim();
    let query_lower = trimmed.to_lowercase();
    let query_chars = trimmed.chars().count();
    let include_messages = query_chars == 0 || query_chars >= THREAD_SEARCH_MIN_QUERY;

    let at_sections: Vec<String> = if include_messages {
        AT_PICKER_ALL_SECTIONS.iter().map(|s| (*s).to_string()).collect()
    } else {
        AT_PICKER_SHORT_QUERY_SECTIONS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    };

    let everyone_shown = in_channel
        && agents.len() > 1
        && (query_lower.is_empty() || "everyone".starts_with(&query_lower));

    let mut ranked_agents: Vec<AtPickerAgentItem> = agents
        .iter()
        .filter_map(|(id, name)| {
            let info = MentionableAgentInfo {
                name: name.clone(),
                title: String::new(),
                description: String::new(),
            };
            agent_mention_rank(&info, trimmed).map(|rank| AtPickerAgentItem {
                id: id.clone(),
                name: name.clone(),
                rank,
                is_everyone: false,
            })
        })
        .collect();
    ranked_agents.sort_by(|a, b| {
        a.rank
            .cmp(&b.rank)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });

    if everyone_shown {
        ranked_agents.insert(
            0,
            AtPickerAgentItem {
                id: "everyone".to_string(),
                name: EVERYONE_MENTION.to_string(),
                rank: 0,
                is_everyone: true,
            },
        );
    }

    AtPickerResolution {
        query: trimmed.to_string(),
        at_sections,
        everyone_shown,
        messages_debounce_ms: THREAD_SEARCH_DELAY_MS,
        messages_min_query: THREAD_SEARCH_MIN_QUERY,
        agents: ranked_agents,
    }
}

pub fn resolve_dollar_picker(
    query: &str,
    skills: &[ComposerSkillEntry],
    mcp_servers: &[ComposerMcpEntry],
) -> DollarPickerResolution {
    let trimmed = query.trim();
    let query_lower = trimmed.to_lowercase();

    let mut ok_name_counts: HashMap<String, usize> = HashMap::new();
    for skill in skills.iter().filter(|s| s.status == "ok") {
        *ok_name_counts.entry(skill.name.to_lowercase()).or_insert(0) += 1;
    }

    let mut dollar_items: Vec<DollarPickerItem> = Vec::new();
    let mut skill_problems: Vec<SkillProblemEntry> = Vec::new();

    for skill in skills {
        if skill.status == "ok" {
            if let Some(rank) = substring_rank(&query_lower, &skill.name, &skill.slug) {
                let is_duplicate_name = ok_name_counts
                    .get(&skill.name.to_lowercase())
                    .copied()
                    .unwrap_or(0)
                    > 1;
                let display_label = if is_duplicate_name {
                    format!("{} ({})", skill.name, skill.slug)
                } else {
                    skill.name.clone()
                };
                dollar_items.push(DollarPickerItem {
                    kind: DollarPickerItemKind::Skill,
                    id: skill.slug.clone(),
                    name: skill.name.clone(),
                    display_label,
                    slug: Some(skill.slug.clone()),
                    rank,
                });
            }
        } else if query_lower.is_empty()
            || skill.name.to_lowercase().contains(&query_lower)
            || skill.slug.to_lowercase().contains(&query_lower)
        {
            skill_problems.push(SkillProblemEntry {
                slug: skill.slug.clone(),
                name: skill.name.clone(),
                status: skill.status.clone(),
                repair_hint: format!("Skill '{}' needs repair before use.", skill.slug),
            });
        }
    }

    for mcp in mcp_servers.iter().filter(|m| m.enabled) {
        if let Some(rank) = substring_rank(&query_lower, &mcp.name, &mcp.id) {
            dollar_items.push(DollarPickerItem {
                kind: DollarPickerItemKind::Mcp,
                id: mcp.id.clone(),
                name: mcp.name.clone(),
                display_label: mcp.name.clone(),
                slug: None,
                rank,
            });
        }
    }

    dollar_items.sort_by(|a, b| {
        a.rank
            .cmp(&b.rank)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });

    DollarPickerResolution {
        query: trimmed.to_string(),
        dollar_items,
        skill_problems,
    }
}

pub fn handle_paste(text_len: usize) -> PasteResult {
    if text_len > COMPOSER_PASTED_TEXT_LIMIT {
        PasteResult {
            pasted_as_file: true,
            pasted_file_name: Some(PASTED_TEXT_FILE_NAME.to_string()),
            inline_text_length: 0,
        }
    } else {
        PasteResult {
            pasted_as_file: false,
            pasted_file_name: None,
            inline_text_length: text_len.min(COMPOSER_MESSAGE_TEXT_LIMIT),
        }
    }
}

pub fn validate_attachments(
    attachments: &[ComposerAttachmentDraft],
    is_draft: bool,
) -> Result<(), String> {
    let max_count = if is_draft {
        COMPOSER_DRAFT_ATTACHMENTS_LIMIT
    } else {
        COMPOSER_ATTACHMENTS_LIMIT
    };
    if attachments.len() > max_count {
        return Err(format!(
            "Attachment count {} exceeds maximum limit of {} attachments.",
            attachments.len(),
            max_count
        ));
    }

    let max_file = COMPOSER_ATTACHMENT_FILE_BYTES as u64;
    let max_total = COMPOSER_ATTACHMENT_TOTAL_BYTES as u128;
    let mut total_bytes: u128 = 0;

    for att in attachments {
        if att.size_bytes > max_file {
            return Err(format!(
                "Attachment '{}' size ({} bytes) exceeds 100 MiB maximum single-file limit.",
                att.name, att.size_bytes
            ));
        }
        total_bytes = total_bytes.saturating_add(att.size_bytes as u128);
    }

    if total_bytes > max_total {
        return Err(format!(
            "Total attachment size ({} bytes) exceeds 250 MiB maximum total limit.",
            total_bytes
        ));
    }

    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteerEvaluation {
    pub can_steer: bool,
    pub steer_refused: bool,
    pub steered_on_tab: bool,
    pub fallback_reason: Option<String>,
    pub badge_label: Option<String>,
    pub tooltip: Option<String>,
}

pub fn evaluate_steer(active_turn_routine: bool, press_tab: bool) -> SteerEvaluation {
    if active_turn_routine {
        SteerEvaluation {
            can_steer: false,
            steer_refused: press_tab,
            steered_on_tab: false,
            fallback_reason: Some("routine-run".to_string()),
            badge_label: Some(ROUTINE_STEER_BADGE.to_string()),
            tooltip: Some(ROUTINE_STEER_TOOLTIP.to_string()),
        }
    } else {
        SteerEvaluation {
            can_steer: true,
            steer_refused: false,
            steered_on_tab: press_tab,
            fallback_reason: None,
            badge_label: None,
            tooltip: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VoicePillPhase {
    Starting,
    Listening,
    Thinking,
    Speaking,
    #[default]
    Offline,
}

impl VoicePillPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Listening => "listening",
            Self::Thinking => "thinking",
            Self::Speaking => "speaking",
            Self::Offline => "offline",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "starting" | "connecting" => Some(Self::Starting),
            "listening" => Some(Self::Listening),
            "thinking" => Some(Self::Thinking),
            "speaking" => Some(Self::Speaking),
            "offline" => Some(Self::Offline),
            _ => None,
        }
    }

    pub const fn is_live(self) -> bool {
        matches!(
            self,
            Self::Starting | Self::Listening | Self::Thinking | Self::Speaking
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VoiceTalkMode {
    #[default]
    Open,
    Push,
}

impl VoiceTalkMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Push => "push",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Some(Self::Open),
            "push" => Some(Self::Push),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidePanelPaneKind {
    Browser,
    Files,
    Threads,
    Settings,
    Question,
    Subagent,
    Tasks,
}

impl SidePanelPaneKind {
    pub const ALL: [Self; 7] = [
        Self::Browser,
        Self::Files,
        Self::Threads,
        Self::Settings,
        Self::Question,
        Self::Subagent,
        Self::Tasks,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Files => "files",
            Self::Threads => "threads",
            Self::Settings => "settings",
            Self::Question => "question",
            Self::Subagent => "subagent",
            Self::Tasks => "tasks",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "browser" => Some(Self::Browser),
            "files" => Some(Self::Files),
            "threads" => Some(Self::Threads),
            "settings" => Some(Self::Settings),
            "question" => Some(Self::Question),
            "subagent" => Some(Self::Subagent),
            "tasks" => Some(Self::Tasks),
            _ => None,
        }
    }
}

pub fn validate_split_config(
    splits: &[SidePanelPaneKind],
    split_share: f64,
    split_height_px: Option<u32>,
) -> Result<(), String> {
    if splits.len() > MAX_SIDE_SPLITS {
        return Err(format!(
            "Side panel vertical split count {} exceeds maximum limit of {} splits.",
            splits.len(),
            MAX_SIDE_SPLITS
        ));
    }
    if let Some(height_px) = split_height_px
        && (height_px as f32) < SIDE_SPLIT_MIN
    {
        return Err(format!(
            "Side panel split height {}px is below minimum bounds of {}px.",
            height_px, SIDE_SPLIT_MIN as u32
        ));
    }
    if !split_share.is_finite() || split_share <= 0.0 || split_share >= 1.0 {
        return Err(format!(
            "Side panel split_share ({split_share}) is out of range: ratio must lie strictly within bounds (0.0, 1.0)."
        ));
    }
    Ok(())
}

pub(crate) fn eval_composer_queue_sidepanel(params: &Value) -> Result<Value, UiProbeError> {
    let query = params.get("query").and_then(Value::as_str).unwrap_or("");
    let in_channel = params
        .get("in_channel")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let custom_pi_text_only = params
        .get("custom_pi_text_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let allow_images_click = params
        .get("allow_images_click")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let active_turn_routine = params
        .get("active_turn_routine")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let press_tab_steer = params
        .get("press_tab_steer")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut skills: Vec<ComposerSkillEntry> = Vec::new();
    if let Some(arr) = params.get("skills").and_then(Value::as_array) {
        for item in arr {
            let slug = item
                .get("slug")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&slug)
                .to_string();
            let status = item
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("ok")
                .to_string();
            skills.push(ComposerSkillEntry { slug, name, status });
        }
    }

    let mut mcp_servers: Vec<ComposerMcpEntry> = Vec::new();
    if let Some(arr) = params.get("mcp_servers").and_then(Value::as_array) {
        for item in arr {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string();
            let enabled = item
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            mcp_servers.push(ComposerMcpEntry { id, name, enabled });
        }
    }

    let mut attachments: Vec<ComposerAttachmentDraft> = Vec::new();
    if let Some(arr) = params.get("attachments").and_then(Value::as_array) {
        for item in arr {
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("attachment.bin");
            let size_bytes = item
                .get("size")
                .or_else(|| item.get("bytes"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let kind = item.get("kind").and_then(Value::as_str).unwrap_or("file");
            attachments.push(ComposerAttachmentDraft::from_raw(name, size_bytes, kind));
        }
    }
    validate_attachments(&attachments, false).map_err(UiProbeError::Validation)?;

    let has_image = attachments.iter().any(ComposerAttachmentDraft::is_image);
    let image_model_warning = !in_channel && custom_pi_text_only && has_image;
    let image_inputs_enabled = if allow_images_click {
        true
    } else {
        !custom_pi_text_only
    };

    let paste_len = params
        .get("paste_length")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let paste = handle_paste(paste_len);

    let probe_agents: Vec<(String, String)> =
        if let Some(arr) = params.get("agents").and_then(Value::as_array) {
            arr.iter()
                .enumerate()
                .filter_map(|(i, v)| {
                    let id = v
                        .get("id")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .unwrap_or_else(|| format!("agent-{i}"));
                    let name = v
                        .get("name")
                        .and_then(Value::as_str)
                        .or_else(|| v.as_str())?
                        .to_string();
                    Some((id, name))
                })
                .collect()
        } else if in_channel {
            vec![
                ("agent-alpha".to_string(), "Alpha".to_string()),
                ("agent-beta".to_string(), "Beta".to_string()),
            ]
        } else {
            Vec::new()
        };
    let at_res = resolve_at_picker(query, in_channel, &probe_agents);
    let dollar_res = resolve_dollar_picker(query, &skills, &mcp_servers);
    let steer_eval = evaluate_steer(active_turn_routine, press_tab_steer);

    let (vp_phase_raw, vp_talk_raw) = if let Some(vp_obj) = params.get("voice_pill") {
        (
            vp_obj
                .get("phase")
                .and_then(Value::as_str)
                .unwrap_or("offline"),
            vp_obj
                .get("talk_mode")
                .and_then(Value::as_str)
                .unwrap_or("open"),
        )
    } else {
        ("offline", "open")
    };
    let parsed_phase = if vp_phase_raw.eq_ignore_ascii_case("connecting") {
        VoicePillPhase::Starting
    } else {
        VoicePillPhase::parse(vp_phase_raw).unwrap_or(VoicePillPhase::Offline)
    };
    let parsed_talk = VoiceTalkMode::parse(vp_talk_raw).unwrap_or(VoiceTalkMode::Open);
    let voice_phase_out = if vp_phase_raw.eq_ignore_ascii_case("connecting") {
        "connecting"
    } else {
        parsed_phase.as_str()
    };

    let split_share = params
        .get("split_share")
        .and_then(Value::as_f64)
        .unwrap_or(0.5);
    let split_height_px = params
        .get("split_height_px")
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    let maximize_side_panel = params
        .get("maximize_side_panel")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let parsed_splits: Vec<SidePanelPaneKind> =
        if let Some(arr) = params.get("side_splits").and_then(Value::as_array) {
            let mut out = Vec::with_capacity(arr.len());
            for entry in arr {
                let raw = entry.as_str().ok_or_else(|| {
                    UiProbeError::Validation("side_splits entries must be strings".to_string())
                })?;
                let kind = SidePanelPaneKind::parse(raw).ok_or_else(|| {
                    UiProbeError::Validation(format!(
                        "unsupported side panel pane '{raw}': expected browser|files|threads|settings|question|subagent"
                    ))
                })?;
                out.push(kind);
            }
            out
        } else {
            vec![SidePanelPaneKind::Browser]
        };

    validate_split_config(&parsed_splits, split_share, split_height_px)
        .map_err(UiProbeError::Validation)?;
    let available_panes: Vec<&'static str> =
        SidePanelPaneKind::ALL.iter().map(|p| p.as_str()).collect();
    let active_splits: Vec<&'static str> =
        parsed_splits.iter().map(|p| p.as_str()).collect();

    Ok(json!({
        "composer_probe": {
            "at_sections": at_res.at_sections,
            "everyone_shown": at_res.everyone_shown,
            "messages_debounce_ms": at_res.messages_debounce_ms,
            "messages_min_query": at_res.messages_min_query,
            "dollar_items": dollar_res.dollar_items,
            "skill_problems": dollar_res.skill_problems,
            "pasted_as_file": paste.pasted_as_file,
            "pasted_file_name": paste.pasted_file_name,
            "inline_text_length": paste.inline_text_length,
            "image_model_warning": image_model_warning,
            "image_inputs_enabled": image_inputs_enabled,
            "queue_panel": {
                "can_steer": steer_eval.can_steer,
                "steer_refused": steer_eval.steer_refused,
                "steered_on_tab": steer_eval.steered_on_tab,
                "fallback_reason": steer_eval.fallback_reason,
                "badge_label": steer_eval.badge_label,
                "tooltip": steer_eval.tooltip,
            },
            "voice_pill": {
                "phase": voice_phase_out,
                "talk_mode": parsed_talk.as_str(),
                "bars": PILL_LEVELS,
                "live": parsed_phase.is_live(),
            },
            "side_panel": {
                "default_width_px": SETTINGS_PANEL_DEFAULT as u32,
                "available_panes": available_panes,
                "active_splits": active_splits,
                "max_splits": MAX_SIDE_SPLITS,
                "split_min_px": SIDE_SPLIT_MIN as u32,
                "main_group_min_px": SIDE_MAIN_GROUP_MIN as u32,
                "maximized": maximize_side_panel,
                "split_share": split_share,
            }
        }
    }))
}
