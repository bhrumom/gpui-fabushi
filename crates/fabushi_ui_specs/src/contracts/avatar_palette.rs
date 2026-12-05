//! Avatar hue swatches, mood presentation, and validation helpers.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::avatar_core::*;
use super::avatar_mood::*;
use super::limits::AVATAR_IMAGE_LIMITS;

pub fn bloub_avatar_profile(
    seed: &str,
    hue: Option<AvatarHue>,
    color: Option<&str>,
) -> BloubAvatarProfile {
    let shape = named_silhouette(seed).unwrap_or_else(|| seeded_silhouette(seed));
    let expression = seeded_expression(seed);
    let resolved_color = match color {
        Some(c) => c.to_string(),
        None => match hue {
            Some(h) => h.swatch().to_string(),
            None => automatic_color(seed).hex().to_string(),
        },
    };
    BloubAvatarProfile {
        shape,
        color: resolved_color,
        expression,
    }
}

pub const fn avatar_hue_swatch(hue: AvatarHue) -> &'static str {
    hue.swatch()
}

pub fn avatar_hue_for_color(color: &str) -> Option<AvatarHue> {
    AVATAR_HUES
        .iter()
        .copied()
        .find(|hue| hue.swatch() == color)
}

pub fn avatar_head_color(seed: &str, hue: Option<AvatarHue>, color: Option<&str>) -> String {
    bloub_avatar_profile(seed, hue, color).color
}

pub fn server_plush_color(server_id: &str) -> ServerPlushColor {
    automatic_color(server_id)
}

pub fn server_plush_hex(server_id: &str, color: Option<&str>) -> String {
    color
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| automatic_color(server_id).hex().to_string())
}

pub fn avatar_style_for_seed(seed: &str) -> AvatarStyle {
    if FLAT_SEED_RE.is_match(seed) {
        AvatarStyle::Flat
    } else {
        AvatarStyle::Plush
    }
}

pub fn avatar_default_seed(
    agent_id: &str,
    style: AvatarStyle,
) -> Result<String, AvatarContractError> {
    if style == AvatarStyle::Plush {
        return Ok(agent_id.to_string());
    }
    let face = bloub_avatar_profile(agent_id, None, None);
    avatar_seed_for_face(agent_id, face.shape, face.expression, style)
}

pub fn avatar_seed_for_face(
    agent_id: &str,
    shape: BloubShape,
    expression: BloubExpression,
    style: AvatarStyle,
) -> Result<String, AvatarContractError> {
    let named = shape.is_named().then_some(shape);
    let prefix = match named {
        Some(n) => format!("{agent_id}:{}", n.as_str()),
        None => agent_id.to_string(),
    };
    let seeded_shape = shape.seeded_lookalike();
    let segment = style.seed_segment();
    for index in 0..FACE_SEED_TRIES {
        let candidate = format!("{prefix}:{segment}:{index}");
        if named_silhouette(&candidate) == named
            && seeded_silhouette(&candidate) == seeded_shape
            && seeded_expression(&candidate) == expression
        {
            return Ok(candidate);
        }
    }
    Err(AvatarContractError::NoSeedForFace)
}

pub fn avatar_candidate_seeds(agent_id: &str, current_seed: &str, batch: u32) -> Vec<String> {
    let mut candidates = vec![current_seed.to_string()];
    let first_profile = bloub_avatar_profile(current_seed, None, None);
    let mut unseen_silhouettes: HashSet<BloubShape> =
        SEEDED_SUPPORTED_SILHOUETTES.iter().copied().collect();
    let mut used_expressions: HashSet<BloubExpression> = HashSet::from([first_profile.expression]);
    unseen_silhouettes.remove(&first_profile.shape);
    let mut index: u32 = 1;

    while !unseen_silhouettes.is_empty() {
        let candidate = format!("{agent_id}:avatar:{batch}:{index}");
        index += 1;
        if candidates.contains(&candidate) {
            continue;
        }
        let profile = bloub_avatar_profile(&candidate, None, None);
        if !unseen_silhouettes.remove(&profile.shape) {
            continue;
        }
        candidates.push(candidate);
        used_expressions.insert(profile.expression);
    }

    while candidates.len() < 12 {
        let candidate = format!("{agent_id}:avatar:{batch}:{index}");
        index += 1;
        if candidates.contains(&candidate) {
            continue;
        }
        let profile = bloub_avatar_profile(&candidate, None, None);
        if used_expressions.contains(&profile.expression) {
            continue;
        }
        candidates.push(candidate);
        used_expressions.insert(profile.expression);
    }

    candidates
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarMoodPresentation {
    pub state: ShapeSafeStateId,
    pub expression: Option<BloubExpression>,
    pub rings: bool,
    pub breathe: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlushMoodPresentation {
    pub state: PlushState,
    pub expression: Option<BloubExpression>,
    pub busy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoverFace {
    pub state: PlushState,
    pub expression: Option<BloubExpression>,
}

pub const HOVER_FACES: [HoverFace; 5] = [
    HoverFace {
        state: PlushState::Wink,
        expression: None,
    },
    HoverFace {
        state: PlushState::Idle,
        expression: Some(BloubExpression::Surpris),
    },
    HoverFace {
        state: PlushState::Idle,
        expression: Some(BloubExpression::Excite),
    },
    HoverFace {
        state: PlushState::Idle,
        expression: Some(BloubExpression::Attentif),
    },
    HoverFace {
        state: PlushState::Idle,
        expression: Some(BloubExpression::Curieux),
    },
];

pub const fn avatar_mood_presentation(mood: AvatarMood) -> AvatarMoodPresentation {
    match mood {
        AvatarMood::Idle => AvatarMoodPresentation {
            state: ShapeSafeStateId::Idle,
            expression: None,
            rings: false,
            breathe: 0.0,
        },
        AvatarMood::Working => AvatarMoodPresentation {
            state: ShapeSafeStateId::Idle,
            expression: Some(BloubExpression::Attentif),
            rings: true,
            breathe: 0.03,
        },
        AvatarMood::Waiting => AvatarMoodPresentation {
            state: ShapeSafeStateId::Idle,
            expression: Some(BloubExpression::Curieux),
            rings: false,
            breathe: 0.0,
        },
        AvatarMood::Failed => AvatarMoodPresentation {
            state: ShapeSafeStateId::Idle,
            expression: Some(BloubExpression::Triste),
            rings: false,
            breathe: 0.0,
        },
        AvatarMood::Responded => AvatarMoodPresentation {
            state: ShapeSafeStateId::Idle,
            expression: Some(BloubExpression::Heureux),
            rings: false,
            breathe: 0.0,
        },
        AvatarMood::Connecting => AvatarMoodPresentation {
            state: ShapeSafeStateId::Swirl,
            expression: Some(BloubExpression::Attentif),
            rings: true,
            breathe: 0.0,
        },
        AvatarMood::Asleep => AvatarMoodPresentation {
            state: ShapeSafeStateId::Idle,
            expression: Some(BloubExpression::Somnolent),
            rings: false,
            breathe: 0.0,
        },
    }
}

pub const fn plush_mood_presentation(mood: AvatarMood) -> PlushMoodPresentation {
    match mood {
        AvatarMood::Idle => PlushMoodPresentation {
            state: PlushState::Idle,
            expression: None,
            busy: false,
        },
        AvatarMood::Working => PlushMoodPresentation {
            state: PlushState::Thinking,
            expression: Some(BloubExpression::Attentif),
            busy: true,
        },
        AvatarMood::Connecting => PlushMoodPresentation {
            state: PlushState::Thinking,
            expression: Some(BloubExpression::Attentif),
            busy: true,
        },
        AvatarMood::Waiting => PlushMoodPresentation {
            state: PlushState::Notify,
            expression: Some(BloubExpression::Curieux),
            busy: false,
        },
        AvatarMood::Failed => PlushMoodPresentation {
            state: PlushState::Failed,
            expression: None,
            busy: false,
        },
        AvatarMood::Responded => PlushMoodPresentation {
            state: PlushState::Idle,
            expression: Some(BloubExpression::Heureux),
            busy: false,
        },
        AvatarMood::Asleep => PlushMoodPresentation {
            state: PlushState::Asleep,
            expression: None,
            busy: false,
        },
    }
}

pub const fn activity_mood_presentation(activity: AgentStepActivity) -> PlushMoodPresentation {
    match activity {
        AgentStepActivity::Searching => PlushMoodPresentation {
            state: PlushState::Idle,
            expression: Some(BloubExpression::Curieux),
            busy: true,
        },
        AgentStepActivity::Browsing => PlushMoodPresentation {
            state: PlushState::Wide,
            expression: None,
            busy: true,
        },
        AgentStepActivity::Reading => PlushMoodPresentation {
            state: PlushState::Idle,
            expression: Some(BloubExpression::Attentif),
            busy: true,
        },
        AgentStepActivity::Running => PlushMoodPresentation {
            state: PlushState::Idle,
            expression: Some(BloubExpression::Excite),
            busy: true,
        },
        AgentStepActivity::Editing => PlushMoodPresentation {
            state: PlushState::Idle,
            expression: Some(BloubExpression::Fier),
            busy: true,
        },
        AgentStepActivity::Delegating => PlushMoodPresentation {
            state: PlushState::Wink,
            expression: None,
            busy: true,
        },
        AgentStepActivity::Working => PlushMoodPresentation {
            state: PlushState::Idle,
            expression: Some(BloubExpression::Attentif),
            busy: true,
        },
        AgentStepActivity::Reviewing => plush_mood_presentation(AvatarMood::Working),
    }
}

pub fn avatar_mood_is_busy(mood: AvatarMood) -> bool {
    let p = avatar_mood_presentation(mood);
    p.rings || p.breathe > 0.0
}

pub fn avatar_breathe_amount(mood: AvatarMood, style: AvatarStyle) -> f64 {
    match style {
        AvatarStyle::Flat => avatar_mood_presentation(mood).breathe,
        AvatarStyle::Plush => {
            if plush_mood_presentation(mood).busy {
                PHOTO_BREATHE
            } else {
                0.0
            }
        }
    }
}

/// Deterministic working expression cycle for `seed` at step `tick`, never repeating adjacent expressions.
pub fn working_cycle_for_seed(seed: &str, tick: usize) -> BloubExpression {
    let mut current = BloubExpression::Attentif;
    for step in 0..tick {
        let idx = stable_index(
            &format!("{seed}:working:{step}"),
            AVATAR_EXPRESSIONS.len() - 1,
        );
        let mut chosen = 0usize;
        for candidate in AVATAR_EXPRESSIONS {
            if candidate == current {
                continue;
            }
            if chosen == idx {
                current = candidate;
                break;
            }
            chosen += 1;
        }
    }
    current
}

pub const fn compute_agent_avatar_mood(
    failed_turn: bool,
    waiting_input: bool,
    is_working: bool,
    recent_reply: bool,
    asleep: bool,
    connecting: bool,
) -> AvatarMood {
    if failed_turn {
        AvatarMood::Failed
    } else if waiting_input {
        AvatarMood::Waiting
    } else if is_working {
        AvatarMood::Working
    } else if recent_reply {
        AvatarMood::Responded
    } else if asleep {
        AvatarMood::Asleep
    } else if connecting {
        AvatarMood::Connecting
    } else {
        AvatarMood::Idle
    }
}

#[derive(Debug, Clone, Default)]
pub struct AgentAvatarMoodsInput {
    pub agent_ids: Vec<String>,
    pub failed_turns: HashSet<String>,
    pub pending_prompts: HashSet<String>,
    pub pending_approvals: HashSet<String>,
    pub working_agents: HashSet<String>,
    pub recent_replies: HashSet<String>,
}

pub fn compute_agent_avatar_moods(input: &AgentAvatarMoodsInput) -> BTreeMap<String, AvatarMood> {
    let mut moods = BTreeMap::new();
    for id in &input.agent_ids {
        if input.failed_turns.contains(id) {
            moods.insert(id.clone(), AvatarMood::Failed);
        } else if input.pending_approvals.contains(id) || input.pending_prompts.contains(id) {
            moods.insert(id.clone(), AvatarMood::Waiting);
        } else if input.working_agents.contains(id) {
            moods.insert(id.clone(), AvatarMood::Working);
        } else if input.recent_replies.contains(id) {
            moods.insert(id.clone(), AvatarMood::Responded);
        }
    }
    moods
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AvatarMimeType {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/webp")]
    Webp,
}

pub const AVATAR_MIME_TYPES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];

pub fn is_avatar_mime_type(mime_type: &str) -> bool {
    AVATAR_MIME_TYPES.contains(&mime_type)
}

pub fn is_valid_avatar_image(mime_type: &str, bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > AVATAR_IMAGE_LIMITS.stored_bytes {
        return false;
    }
    match mime_type {
        "image/png" => bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/webp" => {
            bytes.len() >= 12
                && bytes.starts_with(&[0x52, 0x49, 0x46, 0x46])
                && bytes[8..12] == [0x57, 0x45, 0x42, 0x50]
        }
        _ => false,
    }
}

pub const fn avatar_file_extension(mime_type: AvatarMimeType) -> &'static str {
    match mime_type {
        AvatarMimeType::Png => "png",
        AvatarMimeType::Jpeg => "jpg",
        AvatarMimeType::Webp => "webp",
    }
}
