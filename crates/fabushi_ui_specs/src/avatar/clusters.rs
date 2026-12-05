//! Pure-Rust channel avatar cluster layout & custom image fallback resolver (zero GPUI dependency).

use std::collections::BTreeSet;

use base64::Engine as _;
use openbot_contracts::avatar::{
    AvatarHue, AvatarMood, AvatarStyle, BloubExpression, BloubShape, PlushState, ShapeSafeStateId,
    avatar_mood_presentation, avatar_style_for_seed, bloub_avatar_profile, plush_mood_presentation,
};
use openbot_contracts::channels::{ChannelIcon, ChannelIconName, ChannelMember};
use serde::{Deserialize, Serialize};

pub const WORKING_FACE_NOMINAL_MS: u64 = 1_800;
pub const CHANNEL_ROW_LIMIT: usize = 3;
pub const CHANNEL_CLUSTER_CELLS: usize = 4;
pub const CHANNEL_ROW_OVERLAP_PX: f32 = -16.0;
pub const CHANNEL_CLUSTER_DEFAULT_SIZE_PX: f32 = 36.0;
pub const DEFAULT_CHANNEL_ICON_HUE: AvatarHue = AvatarHue::Blue;

pub fn is_renderable_avatar_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(rest) = trimmed.strip_prefix("data:") {
        let Some((mime, b64)) = rest.split_once(";base64,") else {
            return false;
        };
        if !mime.starts_with("image/") {
            return false;
        }
        let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64) else {
            return false;
        };
        return image::guess_format(&raw).is_ok();
    }
    if trimmed.starts_with('/') || trimmed.starts_with("file://") {
        let fs_path = trimmed.strip_prefix("file://").unwrap_or(trimmed);
        let Ok(raw) = std::fs::read(fs_path) else {
            return false;
        };
        return image::guess_format(&raw).is_ok();
    }
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentAvatarProps {
    pub seed: String,
    pub hue: Option<AvatarHue>,
    pub color: Option<String>,
    pub avatar_url: Option<String>,
    pub failed_url: Option<String>,
    pub mood: AvatarMood,
    pub reduced_motion: bool,
}

impl AgentAvatarProps {
    pub fn new(seed: impl Into<String>) -> Self {
        Self {
            seed: seed.into(),
            hue: None,
            color: None,
            avatar_url: None,
            failed_url: None,
            mood: AvatarMood::Idle,
            reduced_motion: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentAvatarResolvedState {
    pub uses_custom_image: bool,
    pub active_url: Option<String>,
    pub style: AvatarStyle,
    pub shape: BloubShape,
    pub color: String,
    pub plush_state: PlushState,
    pub flat_state: ShapeSafeStateId,
    pub expression: BloubExpression,
}

#[derive(Debug, Clone, Default)]
pub struct AgentAvatarController {
    pub failed_url: Option<String>,
    last_url: Option<String>,
}

impl AgentAvatarController {
    pub fn new(_seed: &str) -> Self {
        Self::default()
    }

    pub fn sync_url(&mut self, next_url: Option<&str>) {
        let clean = next_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if clean != self.last_url {
            self.last_url = clean;
            self.failed_url = None;
        }
    }

    pub fn mark_image_failed(&mut self, url: &str) {
        self.failed_url = Some(url.trim().to_string());
    }

    pub fn resolve(&self, props: &AgentAvatarProps) -> AgentAvatarResolvedState {
        let seed = if props.seed.trim().is_empty() {
            "agent"
        } else {
            props.seed.as_str()
        };
        let profile = bloub_avatar_profile(seed, props.hue, props.color.as_deref());
        let style = avatar_style_for_seed(seed);

        let url_candidate = props
            .avatar_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let failed = props
            .failed_url
            .as_deref()
            .or(self.failed_url.as_deref())
            .map(str::trim);
        let active_url = url_candidate
            .filter(|u| Some(*u) != failed && is_renderable_avatar_url(u))
            .map(str::to_string);
        let uses_custom_image = active_url.is_some();

        let plush_mood = plush_mood_presentation(props.mood);
        let flat_pres = avatar_mood_presentation(props.mood);
        let expression = match style {
            AvatarStyle::Plush => plush_mood.expression.unwrap_or(profile.expression),
            AvatarStyle::Flat => flat_pres.expression.unwrap_or(profile.expression),
        };

        AgentAvatarResolvedState {
            uses_custom_image,
            active_url,
            style,
            shape: profile.shape,
            color: profile.color,
            plush_state: plush_mood.state,
            flat_state: flat_pres.state,
            expression,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownChannelIcon {
    pub name: ChannelIconName,
    pub hue: AvatarHue,
}

pub fn known_channel_icon(icon: Option<&ChannelIcon>) -> Option<KnownChannelIcon> {
    let icon = icon?;
    let name = ChannelIconName::parse(&icon.name)?;
    let hue = AvatarHue::from_degrees(icon.hue).unwrap_or(DEFAULT_CHANNEL_ICON_HUE);
    Some(KnownChannelIcon { name, hue })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelAvatarLayout {
    Row,
    Cluster,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChannelClusterMode {
    CustomImage,
    IconTile,
    MemberFaces,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelFaceCell {
    pub agent_id: String,
    pub grid_row_start: u8,
    pub grid_row_span: u8,
    pub grid_col_start: u8,
    pub grid_col_span: u8,
    pub face_px: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelOverflowPillTone {
    None,
    Lilac,
    Amber,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelClusterEval {
    pub mode: ChannelClusterMode,
    pub layout: ChannelAvatarLayout,
    pub active_image_url: Option<String>,
    pub image_failed: bool,
    pub resolved_icon: Option<KnownChannelIcon>,
    pub unique_member_ids: Vec<String>,
    pub shown_member_ids: Vec<String>,
    pub shown_faces: usize,
    pub hidden_count: usize,
    pub plus_pill: Option<String>,
    pub overflow_pill_tone: ChannelOverflowPillTone,
    pub fallback_glyph: Option<&'static str>,
    pub size_px: f32,
    pub pitch_px: f32,
    pub face_px: f32,
    pub custom_face_px: f32,
    pub pill_box_px: f32,
    pub row_overlap_px: f32,
    pub cells: Vec<ChannelFaceCell>,
}

fn is_broken_local_or_data_url(url: &str) -> bool {
    if url.starts_with("data:") || url.starts_with('/') || url.starts_with("file://") {
        !is_renderable_avatar_url(url)
    } else {
        false
    }
}

pub fn resolve_channel_cluster(
    members: &[ChannelMember],
    layout: ChannelAvatarLayout,
    icon: Option<&ChannelIcon>,
    image_url: Option<&str>,
    image_failed: bool,
) -> ChannelClusterEval {
    let default_size = match layout {
        ChannelAvatarLayout::Row => 32.0,
        ChannelAvatarLayout::Cluster => CHANNEL_CLUSTER_DEFAULT_SIZE_PX,
    };
    resolve_channel_cluster_sized(members, layout, icon, image_url, image_failed, default_size)
}

pub fn resolve_channel_cluster_sized(
    members: &[ChannelMember],
    layout: ChannelAvatarLayout,
    icon: Option<&ChannelIcon>,
    image_url: Option<&str>,
    image_failed: bool,
    size_px: f32,
) -> ChannelClusterEval {
    let size_px = if size_px.is_finite() {
        size_px.clamp(16.0, 256.0)
    } else {
        CHANNEL_CLUSTER_DEFAULT_SIZE_PX
    };
    let pitch_px = size_px * 0.38;
    let face_px = size_px * 0.54;
    let custom_face_px = size_px * 0.46;
    let pill_box_px = size_px * 0.46;

    let mut seen = BTreeSet::new();
    let mut unique_member_ids = Vec::with_capacity(members.len());
    for m in members {
        if seen.insert(m.agent_id.clone()) {
            unique_member_ids.push(m.agent_id.clone());
        }
    }

    let trimmed_url = image_url.map(str::trim).filter(|s| !s.is_empty());
    let effective_failed = match trimmed_url {
        Some(u) => image_failed || is_broken_local_or_data_url(u),
        None => image_failed,
    };

    if let Some(u) = trimmed_url
        && !effective_failed
    {
        return ChannelClusterEval {
            mode: ChannelClusterMode::CustomImage,
            layout,
            active_image_url: Some(u.to_string()),
            image_failed: false,
            resolved_icon: known_channel_icon(icon),
            unique_member_ids,
            shown_member_ids: Vec::new(),
            shown_faces: 0,
            hidden_count: 0,
            plus_pill: None,
            overflow_pill_tone: ChannelOverflowPillTone::None,
            fallback_glyph: None,
            size_px,
            pitch_px,
            face_px,
            custom_face_px,
            pill_box_px,
            row_overlap_px: CHANNEL_ROW_OVERLAP_PX,
            cells: Vec::new(),
        };
    }

    if let Some(known) = known_channel_icon(icon) {
        return ChannelClusterEval {
            mode: ChannelClusterMode::IconTile,
            layout,
            active_image_url: None,
            image_failed: effective_failed,
            resolved_icon: Some(known),
            unique_member_ids,
            shown_member_ids: Vec::new(),
            shown_faces: 0,
            hidden_count: 0,
            plus_pill: None,
            overflow_pill_tone: ChannelOverflowPillTone::None,
            fallback_glyph: None,
            size_px,
            pitch_px,
            face_px,
            custom_face_px,
            pill_box_px,
            row_overlap_px: CHANNEL_ROW_OVERLAP_PX,
            cells: Vec::new(),
        };
    }

    let n = unique_member_ids.len();
    if n == 0 {
        return ChannelClusterEval {
            mode: ChannelClusterMode::MemberFaces,
            layout,
            active_image_url: None,
            image_failed: effective_failed,
            resolved_icon: None,
            unique_member_ids,
            shown_member_ids: Vec::new(),
            shown_faces: 0,
            hidden_count: 0,
            plus_pill: None,
            overflow_pill_tone: ChannelOverflowPillTone::None,
            fallback_glyph: Some("UsersRound"),
            size_px,
            pitch_px,
            face_px,
            custom_face_px,
            pill_box_px,
            row_overlap_px: CHANNEL_ROW_OVERLAP_PX,
            cells: Vec::new(),
        };
    }

    match layout {
        ChannelAvatarLayout::Row => {
            let shown_faces = n.min(CHANNEL_ROW_LIMIT);
            let shown_member_ids: Vec<String> = unique_member_ids
                .iter()
                .take(shown_faces)
                .cloned()
                .collect();
            let cells = shown_member_ids
                .iter()
                .enumerate()
                .map(|(idx, id)| ChannelFaceCell {
                    agent_id: id.clone(),
                    grid_row_start: 1,
                    grid_row_span: 1,
                    grid_col_start: (idx as u8) + 1,
                    grid_col_span: 1,
                    face_px: size_px,
                })
                .collect();
            ChannelClusterEval {
                mode: ChannelClusterMode::MemberFaces,
                layout,
                active_image_url: None,
                image_failed: effective_failed,
                resolved_icon: None,
                unique_member_ids,
                shown_member_ids,
                shown_faces,
                hidden_count: n.saturating_sub(shown_faces),
                plus_pill: None,
                overflow_pill_tone: ChannelOverflowPillTone::None,
                fallback_glyph: None,
                size_px,
                pitch_px,
                face_px: size_px,
                custom_face_px,
                pill_box_px,
                row_overlap_px: CHANNEL_ROW_OVERLAP_PX,
                cells,
            }
        }
        ChannelAvatarLayout::Cluster => {
            let shown_faces = if n <= CHANNEL_CLUSTER_CELLS {
                n
            } else {
                let count_with_three = n - (CHANNEL_CLUSTER_CELLS - 1);
                if count_with_three >= 10 {
                    CHANNEL_CLUSTER_CELLS - 2
                } else {
                    CHANNEL_CLUSTER_CELLS - 1
                }
            };
            let hidden_count = n.saturating_sub(shown_faces);
            let plus_pill = (hidden_count > 0).then(|| format!("+{hidden_count}"));
            let overflow_pill_tone = if hidden_count == 0 {
                ChannelOverflowPillTone::None
            } else if hidden_count >= 10 {
                ChannelOverflowPillTone::Amber
            } else {
                ChannelOverflowPillTone::Lilac
            };
            let shown_member_ids: Vec<String> = unique_member_ids
                .iter()
                .take(shown_faces)
                .cloned()
                .collect();
            let total_slots = shown_faces + usize::from(plus_pill.is_some());
            let cells = build_cluster_cells(&shown_member_ids, total_slots, size_px, face_px);
            ChannelClusterEval {
                mode: ChannelClusterMode::MemberFaces,
                layout,
                active_image_url: None,
                image_failed: effective_failed,
                resolved_icon: None,
                unique_member_ids,
                shown_member_ids,
                shown_faces,
                hidden_count,
                plus_pill,
                overflow_pill_tone,
                fallback_glyph: None,
                size_px,
                pitch_px,
                face_px,
                custom_face_px,
                pill_box_px,
                row_overlap_px: CHANNEL_ROW_OVERLAP_PX,
                cells,
            }
        }
    }
}

fn build_cluster_cells(
    shown_ids: &[String],
    total_slots: usize,
    size_px: f32,
    face_px: f32,
) -> Vec<ChannelFaceCell> {
    shown_ids
        .iter()
        .enumerate()
        .map(|(idx, id)| match total_slots {
            1 => ChannelFaceCell {
                agent_id: id.clone(),
                grid_row_start: 1,
                grid_row_span: 2,
                grid_col_start: 1,
                grid_col_span: 2,
                face_px: size_px,
            },
            2 => ChannelFaceCell {
                agent_id: id.clone(),
                grid_row_start: 1,
                grid_row_span: 2,
                grid_col_start: (idx as u8) + 1,
                grid_col_span: 1,
                face_px,
            },
            3 => {
                if idx == 2 {
                    ChannelFaceCell {
                        agent_id: id.clone(),
                        grid_row_start: 2,
                        grid_row_span: 1,
                        grid_col_start: 1,
                        grid_col_span: 2,
                        face_px,
                    }
                } else {
                    ChannelFaceCell {
                        agent_id: id.clone(),
                        grid_row_start: 1,
                        grid_row_span: 1,
                        grid_col_start: (idx as u8) + 1,
                        grid_col_span: 1,
                        face_px,
                    }
                }
            }
            _ => ChannelFaceCell {
                agent_id: id.clone(),
                grid_row_start: ((idx / 2) as u8) + 1,
                grid_row_span: 1,
                grid_col_start: ((idx % 2) as u8) + 1,
                grid_col_span: 1,
                face_px,
            },
        })
        .collect()
}
