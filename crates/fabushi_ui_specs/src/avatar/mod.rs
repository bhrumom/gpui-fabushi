//! Pure-Rust Bloub & Plush avatar specification evaluator and M2 probes (zero GPUI dependency).

pub mod bot_engine;
pub mod bot_engine_eval;
pub mod bot_engine_pose;
pub mod clusters;
pub mod crew_pile;
pub mod crew_pile_physics;
pub mod eyefit_data;
pub mod eyefit_fit;
pub mod head_cases;
pub mod head_cases_catalog;
pub mod image_normalizer;
pub mod image_normalizer_decode;
pub mod plush_motion;
pub mod plush_renderer;
pub mod plush_tint;
pub mod prism_candy;
pub mod prism_candy_render;
pub mod prism_catalog;
pub mod prism_motion;
pub mod prism_render;
pub mod prism_sdf;
pub mod prism_shader;
pub mod probes;
pub mod shanhaijing;
pub mod silhouettes;

pub use bot_engine::BloubBotEngine;
pub use bot_engine_pose::PointerKind;
pub use clusters::{
    AgentAvatarController, AgentAvatarProps, ChannelAvatarLayout, ChannelClusterEval,
    WORKING_FACE_NOMINAL_MS, resolve_channel_cluster, resolve_channel_cluster_sized,
};
pub use crew_pile::CrewPile;
pub use crew_pile_physics::{
    BREATHE_PERIOD, CHARACTERS, CrewPilePhase, CrewRoom, DEFAULT_ROOM, ITERATIONS, STEP,
};
pub use eyefit_data::{
    DecalageOffset, GazeAngles, compose_eye_transforms, expression_def, project_eyes_3d,
};
pub use head_cases::{
    HEAD_CASE_ALL24_COUNT, HEAD_CASE_BLINK_DURATION_SEC, HEAD_CASE_COUNT,
    HEAD_CASE_CREW_COUNT, HEAD_CASE_MAX_PITCH_RAD, HEAD_CASE_MAX_ROLL_RAD, HEAD_CASE_MAX_YAW_RAD,
    HEAD_CASE_POWER_DURATION_SEC, HEAD_CASE_SPECS, HEAD_CASE_SUTRA_COUNT,
    HEAD_CASE_YAWN_DURATION_SEC, HeadCaseBrowKind, HeadCaseFramePose, HeadCaseGroup, HeadCaseId,
    HeadCaseMotionInput, HeadCaseNoseKind, HeadCaseSpec, HeadProjPoint, head_case_blink_amount,
    head_case_clamp01, head_case_emote_envelope, head_case_power_envelope, head_case_smoothstep,
    head_case_yawn_amount, is_valid_head_case_wire_token, project_head_point,
    sample_head_case_pose,
};
pub use image_normalizer::AvatarImageNormalizer;
pub use image_normalizer_decode::AvatarNormalizeError;
pub use plush_renderer::{PlushFeltRenderer, bloub_shape_to_engine};
pub use plush_tint::{PAD_BLEND_MODE, tint_ramp};
pub use prism_candy::{
    CANDY_COLOR_COUNT, CANDY_JUICY_COUNT, CANDY_MACARON_COUNT, CandyColorGroup, CandyColorId,
    CandyFinish, is_valid_candy_wire_token, parse_candy_shape_wire, render_candy_swatch_rgba,
    shade_candy_vinyl_buffer,
};
pub use prism_candy_render::{composite_candy_live_with_sprite, composite_candy_rgba};
pub use prism_catalog::{
    PRISM_COLOR_COUNT, PRISM_JEWEL_COUNT, PRISM_RAINBOW_COUNT, PRISM_SAFE_MARGIN,
    PRISM_SHAPE_COUNT, PrismColorGroup, PrismColorId, PrismFinish, PrismShaderMode, PrismShapeId,
    is_valid_prism_wire_token,
};
pub use prism_motion::{
    PRISM_BLINK_DURATION_SEC, PRISM_LOOP_SEC, PRISM_POWER_DURATION_SEC, PrismAccentKind,
    PrismEyeFace, PrismFramePose, PrismImpulseKind, PrismMotionInput, sample_prism_pose,
};
pub use prism_render::{composite_prism_live_with_sprite, composite_prism_rgba};
pub use prism_sdf::{
    PrismNormalSprite, PrismProjectedEye, bake_prism_normal_sprite, eval_prism_sdf,
    prism_model_eyes,
};
pub use prism_shader::render_prism_swatch_rgba;
pub use probes::{
    AvatarHorizonCullProbeReport, AvatarMidMorphProbeReport, CrewPilePhysicsProbeReport,
    CrewPileReducedMotionProbeReport, probe_avatar_horizon_cull, probe_avatar_mid_morph,
    probe_crew_pile_physics, probe_crew_pile_reduced_motion_and_broken_url,
};
pub use shanhaijing::{
    SHANHAIJING_BEAST_COUNT, SHANHAIJING_BLINK_DURATION_SEC, SHANHAIJING_CLOUD_ASSET,
    SHANHAIJING_DEFAULT_DEPTH, SHANHAIJING_EMOTE_DURATION_SEC, SHANHAIJING_SPECS,
    SHANHAIJING_WING_PERIOD_SEC, ShanhaijingBeastId, ShanhaijingBeastParts, ShanhaijingBeastSpec,
    ShanhaijingEyeSpec, ShanhaijingFramePose, ShanhaijingMotionInput, ShanhaijingQuadrupedPose,
    ShanhaijingRigKind, ShanhaijingRigPivots, ShanhaijingRigPose, ShanhaijingSerpentPose,
    ShanhaijingTailedPose, ShanhaijingWingedPose, majestic_wing_curve, sample_shanhaijing_pose,
    shanhaijing_blink_amount, shanhaijing_emote_envelope, shanhaijing_smoothstep,
};
pub use silhouettes::{
    DEFAULT_PAPER, NOTIF_BLUE, RAYON, Silhouette, VIEW_BOX_STR, bloub_to_engine_shape,
    engine_shape_radii,
};

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use crate::contracts::avatar::{
    AvatarHue, AvatarMood, AvatarStyle, BloubExpression, BloubParametricState, BloubShape,
    PlushState, avatar_mood_presentation, avatar_style_for_seed, bloub_avatar_profile,
    is_avatar_color, nearest_avatar_hue, plush_mood_presentation, working_cycle_for_seed,
};
use crate::contracts::channels::ChannelMember;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AvatarEvalError {
    InvalidHue(u16),
    InvalidColor(String),
    InvalidStyle(String),
    UnsupportedShape(String),
    InvalidMood(String),
    InvalidState(String),
    InvalidExpression(String),
    InvalidPointer(String),
    InvalidPointerType(String),
    ImageNormalize(AvatarNormalizeError),
}

impl AvatarEvalError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::ImageNormalize(AvatarNormalizeError::Io { .. }) => "execution_error",
            _ => "validation_error",
        }
    }

    pub const fn is_validation_error(&self) -> bool {
        !matches!(self, Self::ImageNormalize(AvatarNormalizeError::Io { .. }))
    }
}

impl fmt::Display for AvatarEvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHue(h) => write!(
                f,
                "unsupported avatar hue {h}: expected one of the 10 supported palette hues (0, 30, 55, 100, 150, 185, 215, 245, 280, 320)"
            ),
            Self::InvalidColor(c) => write!(
                f,
                "invalid avatar color '{c}': expected 6-digit #rrggbb lowercase/hex format"
            ),
            Self::InvalidStyle(s) => {
                write!(f, "invalid avatar style '{s}': expected 'plush' or 'flat'")
            }
            Self::UnsupportedShape(sh) => write!(
                f,
                "unsupported avatar shape '{sh}': expected one of the 13 supported silhouettes ('goutte' is excluded)"
            ),
            Self::InvalidMood(m) => write!(
                f,
                "invalid avatar mood '{m}': expected idle|working|waiting|failed|responded|connecting|asleep"
            ),
            Self::InvalidState(st) => write!(
                f,
                "invalid avatar state '{st}': expected one of the 15 Bloub states or 7 Plush states"
            ),
            Self::InvalidExpression(ex) => write!(
                f,
                "invalid avatar expression '{ex}': expected one of the 16 supported expressions"
            ),
            Self::InvalidPointer(p) => write!(
                f,
                "invalid pointer coordinates '{p}': expected finite 'nx,ny' floats"
            ),
            Self::InvalidPointerType(pt) => write!(
                f,
                "invalid pointer type '{pt}': expected 'mouse', 'pen', or 'touch'"
            ),
            Self::ImageNormalize(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for AvatarEvalError {}

impl From<AvatarNormalizeError> for AvatarEvalError {
    fn from(value: AvatarNormalizeError) -> Self {
        Self::ImageNormalize(value)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AvatarEvalRequest {
    pub seed: String,
    pub hue: Option<u16>,
    pub color: Option<String>,
    pub style: Option<String>,
    pub shape: Option<String>,
    pub mood: Option<String>,
    pub state: Option<String>,
    pub expression: Option<String>,
    pub t: Option<f64>,
    pub pointer: Option<(f64, f64)>,
    pub pointer_type: Option<String>,
    pub reduced_motion: bool,
    pub working_faces: bool,
    pub cluster_count: Option<usize>,
    pub normalize_image: Option<PathBuf>,
    pub normalize_output_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvatarEvalProfileReport {
    pub style: String,
    pub shape: String,
    pub expression: String,
    pub color: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvatarEyeSideReport {
    pub w: f64,
    pub h: f64,
    pub alpha: f64,
    pub culled: bool,
    pub cutout_op: String,
    pub pad_blend: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvatarEyesEvalReport {
    pub rest_open: f64,
    pub open_squash: f64,
    pub zero_clipping: bool,
    pub wander_active: bool,
    pub gaze: GazeAngles,
    pub left: AvatarEyeSideReport,
    pub right: AvatarEyeSideReport,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvatarOrnamentsEvalReport {
    pub busy_dots: usize,
    pub notify_color: Option<String>,
    pub orbit_arcs: usize,
    pub sleep_zs: usize,
    pub shake_deg: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvatarClusterEvalReport {
    pub member_count: usize,
    pub shown_faces: usize,
    pub hidden_count: usize,
    pub plus_pill: Option<String>,
    pub fallback_glyph: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvatarNormalizedImageEvalReport {
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub byte_length: usize,
    pub magic: String,
    pub animated: bool,
    pub frame_count: usize,
    pub output_path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvatarEvalReport {
    pub seed: String,
    pub profile: AvatarEvalProfileReport,
    pub nearest_hue: Option<u16>,
    pub mood: String,
    pub state: String,
    pub view_box: String,
    pub paper: String,
    pub rays_count: usize,
    pub cubic_segments: usize,
    pub body_path: String,
    pub breath_sy: f64,
    pub eyes: AvatarEyesEvalReport,
    pub ornaments: AvatarOrnamentsEvalReport,
    pub tint_ramp: BTreeMap<String, [u8; 4]>,
    pub cluster: AvatarClusterEvalReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalized_image: Option<AvatarNormalizedImageEvalReport>,
}

pub fn parse_pointer_pair(raw: &str) -> Result<(f64, f64), AvatarEvalError> {
    let Some((lx, ly)) = raw.trim().split_once(',') else {
        return Err(AvatarEvalError::InvalidPointer(raw.to_string()));
    };
    let nx: f64 = lx
        .trim()
        .parse()
        .map_err(|_| AvatarEvalError::InvalidPointer(raw.to_string()))?;
    let ny: f64 = ly
        .trim()
        .parse()
        .map_err(|_| AvatarEvalError::InvalidPointer(raw.to_string()))?;
    if !nx.is_finite() || !ny.is_finite() {
        return Err(AvatarEvalError::InvalidPointer(raw.to_string()));
    }
    Ok((nx, ny))
}

pub fn parse_pointer_kind(raw: &str) -> Result<PointerKind, AvatarEvalError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mouse" => Ok(PointerKind::Mouse),
        "pen" => Ok(PointerKind::Pen),
        "touch" => Ok(PointerKind::Touch),
        _ => Err(AvatarEvalError::InvalidPointerType(raw.to_string())),
    }
}

fn parse_parametric_state(raw: &str) -> Option<BloubParametricState> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "idle" => Some(BloubParametricState::Idle),
        "thinking" => Some(BloubParametricState::Thinking),
        "wink" => Some(BloubParametricState::Wink),
        "wide" => Some(BloubParametricState::Wide),
        "alert" => Some(BloubParametricState::Alert),
        "notify" => Some(BloubParametricState::Notify),
        "exclaim" => Some(BloubParametricState::Exclaim),
        "sleep" => Some(BloubParametricState::Sleep),
        "egg" => Some(BloubParametricState::Egg),
        "hexagon" => Some(BloubParametricState::Hexagon),
        "play" => Some(BloubParametricState::Play),
        "orbit" => Some(BloubParametricState::Orbit),
        "swirl" => Some(BloubParametricState::Swirl),
        "burst" => Some(BloubParametricState::Burst),
        "comet" => Some(BloubParametricState::Comet),
        _ => None,
    }
}

const fn parametric_state_str(st: BloubParametricState) -> &'static str {
    match st {
        BloubParametricState::Idle => "idle",
        BloubParametricState::Thinking => "thinking",
        BloubParametricState::Wink => "wink",
        BloubParametricState::Wide => "wide",
        BloubParametricState::Alert => "alert",
        BloubParametricState::Notify => "notify",
        BloubParametricState::Exclaim => "exclaim",
        BloubParametricState::Sleep => "sleep",
        BloubParametricState::Egg => "egg",
        BloubParametricState::Hexagon => "hexagon",
        BloubParametricState::Play => "play",
        BloubParametricState::Orbit => "orbit",
        BloubParametricState::Swirl => "swirl",
        BloubParametricState::Burst => "burst",
        BloubParametricState::Comet => "comet",
    }
}

fn parse_plush_state(raw: &str) -> Option<PlushState> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "idle" => Some(PlushState::Idle),
        "wink" => Some(PlushState::Wink),
        "wide" => Some(PlushState::Wide),
        "thinking" => Some(PlushState::Thinking),
        "notify" => Some(PlushState::Notify),
        "asleep" | "sleep" => Some(PlushState::Asleep),
        "failed" => Some(PlushState::Failed),
        _ => None,
    }
}

const fn plush_state_str(st: PlushState) -> &'static str {
    match st {
        PlushState::Idle => "idle",
        PlushState::Wink => "wink",
        PlushState::Wide => "wide",
        PlushState::Thinking => "thinking",
        PlushState::Notify => "notify",
        PlushState::Asleep => "asleep",
        PlushState::Failed => "failed",
    }
}

/// Evaluates a complete Bloub/Plush avatar specification.
pub fn evaluate_avatar_spec(req: &AvatarEvalRequest) -> Result<AvatarEvalReport, AvatarEvalError> {
    let resolved_hue = match req.hue {
        Some(deg) => Some(AvatarHue::from_degrees(deg).ok_or(AvatarEvalError::InvalidHue(deg))?),
        None => None,
    };

    let explicit_color = match req.color.as_deref() {
        Some(raw) => {
            let clean = raw.trim().to_ascii_lowercase();
            if !is_avatar_color(&clean) {
                return Err(AvatarEvalError::InvalidColor(raw.to_string()));
            }
            Some(clean)
        }
        None => None,
    };

    let resolved_style = match req.style.as_deref() {
        Some(raw) => AvatarStyle::parse(raw.trim().to_ascii_lowercase().as_str())
            .ok_or_else(|| AvatarEvalError::InvalidStyle(raw.to_string()))?,
        None => avatar_style_for_seed(&req.seed),
    };

    let base_profile = bloub_avatar_profile(&req.seed, resolved_hue, explicit_color.as_deref());

    let effective_shape = match req.shape.as_deref() {
        Some(raw) => BloubShape::parse(raw.trim().to_ascii_lowercase().as_str())
            .ok_or_else(|| AvatarEvalError::UnsupportedShape(raw.to_string()))?,
        None => base_profile.shape,
    };

    let resolved_mood = match req.mood.as_deref() {
        Some(raw) => AvatarMood::parse(raw.trim().to_ascii_lowercase().as_str())
            .ok_or_else(|| AvatarEvalError::InvalidMood(raw.to_string()))?,
        None => AvatarMood::Idle,
    };

    let explicit_expr = match req.expression.as_deref() {
        Some(raw) => Some(
            BloubExpression::parse(raw.trim().to_ascii_lowercase().as_str())
                .ok_or_else(|| AvatarEvalError::InvalidExpression(raw.to_string()))?,
        ),
        None => None,
    };

    let t_sec = req.t.unwrap_or(0.0);
    if !t_sec.is_finite() {
        return Err(AvatarEvalError::InvalidPointer(format!("t={t_sec}")));
    }

    let pointer_kind = match req.pointer_type.as_deref() {
        Some(raw) => parse_pointer_kind(raw)?,
        None => PointerKind::Mouse,
    };
    if let Some((nx, ny)) = req.pointer
        && (!nx.is_finite() || !ny.is_finite())
    {
        return Err(AvatarEvalError::InvalidPointer(format!("{nx},{ny}")));
    }

    let effective_expr = if let Some(ex) = explicit_expr {
        ex
    } else if req.working_faces
        && matches!(resolved_mood, AvatarMood::Working | AvatarMood::Connecting)
    {
        let tick = ((t_sec.max(0.0) * 1000.0) / (WORKING_FACE_NOMINAL_MS as f64)).floor() as usize;
        working_cycle_for_seed(&req.seed, tick)
    } else {
        match resolved_style {
            AvatarStyle::Plush => plush_mood_presentation(resolved_mood)
                .expression
                .unwrap_or(base_profile.expression),
            AvatarStyle::Flat => avatar_mood_presentation(resolved_mood)
                .expression
                .unwrap_or(base_profile.expression),
        }
    };

    let effective_color = base_profile.color.to_ascii_lowercase();
    let nearest_hue = nearest_avatar_hue(&effective_color).map(AvatarHue::degrees);

    let (state_str, body_path, breath_sy, eyes_report, ornaments_report) = match resolved_style {
        AvatarStyle::Flat => {
            let param_state = match req.state.as_deref() {
                Some(raw) => parse_parametric_state(raw)
                    .ok_or_else(|| AvatarEvalError::InvalidState(raw.to_string()))?,
                None => avatar_mood_presentation(resolved_mood)
                    .state
                    .to_parametric(),
            };
            let mut engine = BloubBotEngine::new(
                bloub_to_engine_shape(effective_shape),
                effective_expr,
                param_state,
            );
            if let Some((nx, ny)) = req.pointer {
                if pointer_kind == PointerKind::Touch {
                    engine.set_pointer(PointerKind::Touch, nx, ny, true, t_sec.max(0.0));
                } else {
                    let end_t = t_sec.max(0.0);
                    let steps = ((end_t / 0.02).ceil() as usize).clamp(1, 256);
                    for i in 0..=steps {
                        let step_t = if end_t == 0.0 {
                            0.0
                        } else {
                            end_t * (i as f64) / (steps as f64)
                        };
                        engine.set_pointer(pointer_kind, nx, ny, true, step_t);
                    }
                }
            }
            let sample = engine.sample(t_sec, req.reduced_motion);
            let left_tr = sample.eyes[0];
            let right_tr = sample.eyes[1];
            let eyes = AvatarEyesEvalReport {
                rest_open: left_tr.open,
                open_squash: left_tr.open_squash,
                zero_clipping: sample.zero_clipping,
                wander_active: sample.wander_active,
                gaze: sample.gaze,
                left: AvatarEyeSideReport {
                    w: left_tr.w / RAYON,
                    h: left_tr.h / RAYON,
                    alpha: left_tr.alpha,
                    culled: left_tr.culled,
                    cutout_op: "DstOut".to_string(),
                    pad_blend: PAD_BLEND_MODE.to_string(),
                },
                right: AvatarEyeSideReport {
                    w: right_tr.w / RAYON,
                    h: right_tr.h / RAYON,
                    alpha: right_tr.alpha,
                    culled: right_tr.culled,
                    cutout_op: "DstOut".to_string(),
                    pad_blend: PAD_BLEND_MODE.to_string(),
                },
            };
            let ornaments = AvatarOrnamentsEvalReport {
                busy_dots: if param_state == BloubParametricState::Thinking {
                    sample.dots.len() + usize::from(sample.body_alpha > 0.001)
                } else {
                    0
                },
                notify_color: sample.notif.map(|_| NOTIF_BLUE.to_string()),
                orbit_arcs: sample.arcs.len(),
                sleep_zs: if param_state == BloubParametricState::Sleep {
                    sample.dots.len()
                } else {
                    0
                },
                shake_deg: 0.0,
            };
            (
                parametric_state_str(param_state).to_string(),
                sample.body_path,
                sample.breath_sy,
                eyes,
                ornaments,
            )
        }
        AvatarStyle::Plush => {
            let plush_state = match req.state.as_deref() {
                Some(raw) => parse_plush_state(raw)
                    .ok_or_else(|| AvatarEvalError::InvalidState(raw.to_string()))?,
                None => plush_mood_presentation(resolved_mood).state,
            };
            let mut renderer = if plush_state == PlushState::Failed && !req.reduced_motion {
                let mut r = PlushFeltRenderer::new(
                    bloub_shape_to_engine(effective_shape),
                    &effective_color,
                    effective_expr,
                    PlushState::Idle,
                );
                r.set_state(PlushState::Failed, 0.0);
                r
            } else {
                PlushFeltRenderer::new(
                    bloub_shape_to_engine(effective_shape),
                    &effective_color,
                    effective_expr,
                    plush_state,
                )
            };
            let pointer_override = req.pointer.filter(|_| pointer_kind != PointerKind::Touch);
            renderer.set_pointer_gaze(pointer_override);
            let sample = renderer.sample_plush_frame(t_sec, req.reduced_motion);
            let left_tr = sample.eyes[0].transform;
            let right_tr = sample.eyes[1].transform;
            let eyes = AvatarEyesEvalReport {
                rest_open: left_tr.open,
                open_squash: left_tr.open_squash,
                zero_clipping: sample.zero_clipping,
                wander_active: !req.reduced_motion && pointer_override.is_none(),
                gaze: sample.gaze,
                left: AvatarEyeSideReport {
                    w: left_tr.w / RAYON,
                    h: left_tr.h / RAYON,
                    alpha: left_tr.alpha,
                    culled: left_tr.culled,
                    cutout_op: "DstOut".to_string(),
                    pad_blend: sample.pad_blend.to_string(),
                },
                right: AvatarEyeSideReport {
                    w: right_tr.w / RAYON,
                    h: right_tr.h / RAYON,
                    alpha: right_tr.alpha,
                    culled: right_tr.culled,
                    cutout_op: "DstOut".to_string(),
                    pad_blend: sample.pad_blend.to_string(),
                },
            };
            let ornaments = AvatarOrnamentsEvalReport {
                busy_dots: sample.busy_dots.len(),
                notify_color: sample.notify_color.map(str::to_string),
                orbit_arcs: 0,
                sleep_zs: sample.sleep_zs.len(),
                shake_deg: sample.shake_deg,
            };
            (
                plush_state_str(plush_state).to_string(),
                sample.body_path,
                sample.breath_sy,
                eyes,
                ornaments,
            )
        }
    };

    let full_ramp = tint_ramp(&effective_color);
    let mut ramp_out = BTreeMap::new();
    for sample_idx in [0usize, 64, 128, 140, 200, 255] {
        ramp_out.insert(sample_idx.to_string(), full_ramp[sample_idx]);
    }

    let member_count = req.cluster_count.unwrap_or(0);
    let members: Vec<ChannelMember> = (0..member_count)
        .map(|idx| ChannelMember {
            agent_id: format!("agent-{idx}"),
        })
        .collect();
    let cluster_eval =
        resolve_channel_cluster(&members, ChannelAvatarLayout::Cluster, None, None, false);
    let cluster = AvatarClusterEvalReport {
        member_count,
        shown_faces: cluster_eval.shown_faces,
        hidden_count: cluster_eval.hidden_count,
        plus_pill: cluster_eval.plus_pill,
        fallback_glyph: cluster_eval.fallback_glyph.map(str::to_string),
    };

    let normalized_image = match req.normalize_image.as_deref() {
        Some(src_path) => {
            let norm = AvatarImageNormalizer::normalize_file(src_path, None)?;
            let out_path_str = if let Some(ref dst) = req.normalize_output_path {
                if let Some(parent) = dst.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::write(dst, &norm.bytes).map_err(|e| AvatarNormalizeError::Io {
                    detail: e.to_string(),
                    i18n: "app.avatar.processFailed",
                })?;
                dst.display().to_string()
            } else {
                src_path.with_extension("webp").display().to_string()
            };
            Some(AvatarNormalizedImageEvalReport {
                mime: norm.mime,
                width: norm.width,
                height: norm.height,
                byte_length: norm.byte_length,
                magic: norm.magic,
                animated: norm.animated,
                frame_count: norm.frame_count,
                output_path: out_path_str,
            })
        }
        None => None,
    };

    let cubic_segments = body_path.bytes().filter(|&b| b == b'C').count();

    Ok(AvatarEvalReport {
        seed: req.seed.clone(),
        profile: AvatarEvalProfileReport {
            style: resolved_style.as_str().to_string(),
            shape: effective_shape.as_str().to_string(),
            expression: effective_expr.as_str().to_string(),
            color: effective_color,
        },
        nearest_hue,
        mood: resolved_mood.as_str().to_string(),
        state: state_str,
        view_box: VIEW_BOX_STR.to_string(),
        paper: DEFAULT_PAPER.to_string(),
        rays_count: 64,
        cubic_segments,
        body_path,
        breath_sy,
        eyes: eyes_report,
        ornaments: ornaments_report,
        tint_ramp: ramp_out,
        cluster,
        normalized_image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluate_avatar_spec_empty_seed_and_goutte_rejection() {
        let empty_eval = evaluate_avatar_spec(&AvatarEvalRequest {
            seed: String::new(),
            ..AvatarEvalRequest::default()
        })
        .expect("empty seed evaluates cleanly");
        assert_eq!(empty_eval.profile.style, "plush");
        assert_eq!(empty_eval.profile.shape, "capsule");
        assert_eq!(empty_eval.profile.expression, "excite");
        assert_eq!(empty_eval.profile.color, "#e8483f");
        assert_eq!(empty_eval.tint_ramp.get("0"), Some(&[0, 0, 0, 255]));
        assert_eq!(empty_eval.tint_ramp.get("140"), Some(&[232, 72, 63, 255]));

        let goutte_err = evaluate_avatar_spec(&AvatarEvalRequest {
            seed: "agent-1".to_string(),
            shape: Some("goutte".to_string()),
            ..AvatarEvalRequest::default()
        })
        .expect_err("goutte must be rejected as unsupported silhouette");
        assert!(goutte_err.is_validation_error());
    }

    #[test]
    fn m2_avatar_probes_meet_invariants() {
        let cp = probe_crew_pile_physics(None, None);
        assert_eq!(cp.step_hz, 240);
        assert_eq!(cp.solver_iterations, 4);
        assert!((8..=64).contains(&cp.body_count));
        assert!((cp.breathe_period_sec - 3.2).abs() < 1e-6);

        let cp_red = probe_crew_pile_reduced_motion_and_broken_url(None, None);
        assert_eq!(cp_red.max_squash, 0.0);
        assert_eq!(cp_red.max_tilt, 0.0);
        assert!(cp_red.all_faces_idle);
        assert!(cp_red.failed_url_fallback);

        let hz = probe_avatar_horizon_cull();
        assert!(hz.culled_at_0_02);
        assert!((hz.alpha_at_0_06 - 0.5).abs() < 0.01);

        let mm = probe_avatar_mid_morph();
        assert!(!mm.snapped_to_rest);
        assert!(mm.max_pose_jump < 0.05);
    }
}
