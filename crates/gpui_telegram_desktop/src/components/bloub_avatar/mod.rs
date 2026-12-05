//! OpenBot Bloub & Plush Bot Avatar Engine, Clusters, Editor, Image Normalizer, and `CrewPile` (`OB-F03`, `OB-F04`).
//!
//! Headless pure-Rust specification evaluation (`evaluate_avatar_spec` and M2 probes) delegates
//! directly to `fabushi_ui_specs::avatar` so CLI and desktop share one single source of truth
//! without coupling CLI to GPUI.

pub mod bot_engine;
pub mod clusters_and_editor;
pub mod crew_pile;
pub mod eyefit;
pub mod image_normalizer;
pub mod live_avatar;
pub mod mascots_and_logo;
pub mod plush_felt;
pub mod silhouettes;

pub use bot_engine::*;
pub use clusters_and_editor::{
    ASLEEP_CUSTOM_IMAGE_OPACITY, AVATAR_BREATHE_PERIOD_SEC, AVATAR_FPS, AVATAR_OPTICAL_BOX_RATIO,
    AVATAR_OPTICAL_OFFSET_RATIO, AgentAvatarController, AgentAvatarEditorState, AgentAvatarProps,
    AgentAvatarResolvedState, AvatarEditorPatch, AvatarMotionMode, BACKGROUND_AVATAR_FPS,
    CHANNEL_ACTIVITY_EXIT_DURATION_MS, CHANNEL_ACTIVITY_LEAVING_MARGIN_END_PX,
    CHANNEL_ACTIVITY_OVERLAP_PX, CHANNEL_CLUSTER_CELLS, CHANNEL_CLUSTER_DEFAULT_SIZE_PX,
    CHANNEL_CLUSTER_PINNED_SIZE_PX, CHANNEL_DEFAULT_EDITOR_ICON, CHANNEL_ICON_COLOR_GRID_COLS,
    CHANNEL_ICON_GRID_COLS, CHANNEL_PICTURE_TRIGGER_SIZE_PX, CHANNEL_ROW_LIMIT,
    CHANNEL_ROW_OVERLAP_PX, CONVERSATION_TITLE_AVATAR_SIZE, CONVERSATION_TITLE_OPTICAL_OFFSET_PX,
    ChannelActivityIndicatorState, ChannelActivitySnapshot, ChannelAgentBrief,
    ChannelAvatarCluster, ChannelAvatarLayout, ChannelClusterEval, ChannelClusterMode,
    ChannelFaceCell, ChannelOverflowPillTone, ChannelPictureEditorState, ChannelWorkerBrief,
    DEFAULT_CHANNEL_ICON_HUE, EDITOR_BACKDROP_BLUR_PX, EDITOR_COLOR_CELL_HEIGHT_PX,
    EDITOR_COLOR_COLS, EDITOR_COLOR_ROWS, EDITOR_COLOR_SWATCH_PX, EDITOR_COLOR_TOTAL_CELLS,
    EDITOR_EYES_AVATAR_PX, EDITOR_EYES_CELL_HEIGHT_PX, EDITOR_EYES_COLS, EDITOR_GUTTER_PX,
    EDITOR_MAX_WIDTH_PX, EDITOR_MIN_PANEL_WIDTH_PX, EDITOR_RADIUS_PX, EDITOR_SHAPE_AVATAR_PX,
    EDITOR_SHAPE_CELL_HEIGHT_PX, EDITOR_SHAPE_COLS, EDITOR_UPLOAD_MIN_HEIGHT_PX,
    EDITOR_UPLOAD_PREVIEW_PX, FeltStatusBadgeState, KnownChannelIcon,
    PLUSH_BODY_SCALE as PLUSH_BODY_SCALE_F32, SIDEBAR_BADGE_BUMP_MS, SIDEBAR_BADGE_RESIZE_MS,
    SIDEBAR_BADGE_ROLL_IN_MS, SIDEBAR_BADGE_ROLL_OFFSET_RATIO, SIDEBAR_BADGE_ROLL_OUT_MS,
    SIDEBAR_FELT_DEFAULT_BOX_PX, SIDEBAR_FELT_RING_BORDER_PX, SIDEBAR_FELT_RING_WIDTH_PX,
    SIDEBAR_FELT_WAITING_BOX_PX, SIDEBAR_WAIT_TOOLTIP_OPEN_DELAY_MS, SidebarBadgeAnimator,
    SidebarBadgePhase, SidebarBadgeTransformSample, SidebarFeltBadge, SidebarPlushRingKind,
    SidebarPlushRingSpec, SidebarRoutinePhase, SidebarWaitReason, WORKING_BADGE_BALL_SIZE_PX,
    WORKING_BADGE_BALL_SPECS, WORKING_BADGE_HEIGHT_PX, WORKING_BADGE_LOOP_MS,
    WORKING_BADGE_STAGGER_MS, WORKING_BADGE_WIDTH_PX, WORKING_FACE_NOMINAL_MS,
    WorkingBadgeLayoutSnapshot, channel_activity_sentence, channel_icon_glyph,
    channel_icon_tile_colors, compute_working_badge_layout, known_channel_icon,
    render_agent_avatar, render_agent_flat_svg, render_avatar_editor_popover,
    render_channel_avatar, render_channel_avatar_with_hover, render_channel_icon_tile,
    render_felt_status_badge, render_sidebar_felt_badge, resolve_channel_cluster,
    resolve_channel_cluster_sized, sidebar_plush_ring_svg_defs, working_ball_hop_sample,
};
pub use crew_pile::*;
pub use eyefit::*;
pub use image_normalizer::*;
pub use live_avatar::*;
pub use mascots_and_logo::*;
pub use plush_felt::*;
pub use silhouettes::*;

/// Public type alias matching `SCOPE.md` / `PROJECT.md` `CrewPilePhysics`.
pub type CrewPilePhysics = CrewPile;

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::PathBuf;

use fabushi_ui_specs::avatar as specs_avatar;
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

fn map_norm_err(err: specs_avatar::AvatarNormalizeError) -> AvatarNormalizeError {
    match err {
        specs_avatar::AvatarNormalizeError::UnsupportedType { mime_hint, i18n } => {
            AvatarNormalizeError::UnsupportedType { mime_hint, i18n }
        }
        specs_avatar::AvatarNormalizeError::SourceTooLarge {
            byte_length,
            limit,
            i18n,
        } => AvatarNormalizeError::SourceTooLarge {
            byte_length,
            limit,
            i18n,
        },
        specs_avatar::AvatarNormalizeError::DecodeFailed { detail, i18n } => {
            AvatarNormalizeError::DecodeFailed { detail, i18n }
        }
        specs_avatar::AvatarNormalizeError::EncodeFailed { detail, i18n } => {
            AvatarNormalizeError::EncodeFailed { detail, i18n }
        }
        specs_avatar::AvatarNormalizeError::OutputTooLarge { limit, i18n } => {
            AvatarNormalizeError::OutputTooLarge { limit, i18n }
        }
        specs_avatar::AvatarNormalizeError::Io { detail, i18n } => {
            AvatarNormalizeError::Io { detail, i18n }
        }
    }
}

fn map_eval_err(err: specs_avatar::AvatarEvalError) -> AvatarEvalError {
    match err {
        specs_avatar::AvatarEvalError::InvalidHue(h) => AvatarEvalError::InvalidHue(h),
        specs_avatar::AvatarEvalError::InvalidColor(c) => AvatarEvalError::InvalidColor(c),
        specs_avatar::AvatarEvalError::InvalidStyle(s) => AvatarEvalError::InvalidStyle(s),
        specs_avatar::AvatarEvalError::UnsupportedShape(sh) => {
            AvatarEvalError::UnsupportedShape(sh)
        }
        specs_avatar::AvatarEvalError::InvalidMood(m) => AvatarEvalError::InvalidMood(m),
        specs_avatar::AvatarEvalError::InvalidState(st) => AvatarEvalError::InvalidState(st),
        specs_avatar::AvatarEvalError::InvalidExpression(ex) => {
            AvatarEvalError::InvalidExpression(ex)
        }
        specs_avatar::AvatarEvalError::InvalidPointer(p) => AvatarEvalError::InvalidPointer(p),
        specs_avatar::AvatarEvalError::InvalidPointerType(pt) => {
            AvatarEvalError::InvalidPointerType(pt)
        }
        specs_avatar::AvatarEvalError::ImageNormalize(ne) => {
            AvatarEvalError::ImageNormalize(map_norm_err(ne))
        }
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
    specs_avatar::parse_pointer_pair(raw).map_err(map_eval_err)
}

pub fn parse_pointer_kind(raw: &str) -> Result<PointerKind, AvatarEvalError> {
    match specs_avatar::parse_pointer_kind(raw).map_err(map_eval_err)? {
        specs_avatar::PointerKind::Mouse => Ok(PointerKind::Mouse),
        specs_avatar::PointerKind::Pen => Ok(PointerKind::Pen),
        specs_avatar::PointerKind::Touch => Ok(PointerKind::Touch),
    }
}

/// Evaluates a complete OpenBot Bloub/Plush avatar specification by delegating to `fabushi_ui_specs`.
pub fn evaluate_avatar_spec(req: &AvatarEvalRequest) -> Result<AvatarEvalReport, AvatarEvalError> {
    let specs_req = specs_avatar::AvatarEvalRequest {
        seed: req.seed.clone(),
        hue: req.hue,
        color: req.color.clone(),
        style: req.style.clone(),
        shape: req.shape.clone(),
        mood: req.mood.clone(),
        state: req.state.clone(),
        expression: req.expression.clone(),
        t: req.t,
        pointer: req.pointer,
        pointer_type: req.pointer_type.clone(),
        reduced_motion: req.reduced_motion,
        working_faces: req.working_faces,
        cluster_count: req.cluster_count,
        normalize_image: req.normalize_image.clone(),
        normalize_output_path: req.normalize_output_path.clone(),
    };
    let rep = specs_avatar::evaluate_avatar_spec(&specs_req).map_err(map_eval_err)?;
    Ok(AvatarEvalReport {
        seed: rep.seed,
        profile: AvatarEvalProfileReport {
            style: rep.profile.style,
            shape: rep.profile.shape,
            expression: rep.profile.expression,
            color: rep.profile.color,
        },
        nearest_hue: rep.nearest_hue,
        mood: rep.mood,
        state: rep.state,
        view_box: rep.view_box,
        paper: rep.paper,
        rays_count: rep.rays_count,
        cubic_segments: rep.cubic_segments,
        body_path: rep.body_path,
        breath_sy: rep.breath_sy,
        eyes: AvatarEyesEvalReport {
            rest_open: rep.eyes.rest_open,
            open_squash: rep.eyes.open_squash,
            zero_clipping: rep.eyes.zero_clipping,
            wander_active: rep.eyes.wander_active,
            gaze: GazeAngles {
                yaw: rep.eyes.gaze.yaw,
                pitch: rep.eyes.gaze.pitch,
                roll: rep.eyes.gaze.roll,
            },
            left: AvatarEyeSideReport {
                w: rep.eyes.left.w,
                h: rep.eyes.left.h,
                alpha: rep.eyes.left.alpha,
                culled: rep.eyes.left.culled,
                cutout_op: rep.eyes.left.cutout_op,
                pad_blend: rep.eyes.left.pad_blend,
            },
            right: AvatarEyeSideReport {
                w: rep.eyes.right.w,
                h: rep.eyes.right.h,
                alpha: rep.eyes.right.alpha,
                culled: rep.eyes.right.culled,
                cutout_op: rep.eyes.right.cutout_op,
                pad_blend: rep.eyes.right.pad_blend,
            },
        },
        ornaments: AvatarOrnamentsEvalReport {
            busy_dots: rep.ornaments.busy_dots,
            notify_color: rep.ornaments.notify_color,
            orbit_arcs: rep.ornaments.orbit_arcs,
            sleep_zs: rep.ornaments.sleep_zs,
            shake_deg: rep.ornaments.shake_deg,
        },
        tint_ramp: rep.tint_ramp,
        cluster: AvatarClusterEvalReport {
            member_count: rep.cluster.member_count,
            shown_faces: rep.cluster.shown_faces,
            hidden_count: rep.cluster.hidden_count,
            plus_pill: rep.cluster.plus_pill,
            fallback_glyph: rep.cluster.fallback_glyph,
        },
        normalized_image: rep.normalized_image.map(|img| AvatarNormalizedImageEvalReport {
            mime: img.mime,
            width: img.width,
            height: img.height,
            byte_length: img.byte_length,
            magic: img.magic,
            animated: img.animated,
            frame_count: img.frame_count,
            output_path: img.output_path,
        }),
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrewPilePhysicsProbeReport {
    pub step_hz: u32,
    pub solver_iterations: usize,
    pub body_count: usize,
    pub characters: Vec<String>,
    pub breathe_period_sec: f64,
    pub phase: CrewPilePhase,
    pub settled: bool,
}

fn to_specs_room(room: Option<CrewRoom>) -> Option<specs_avatar::CrewRoom> {
    room.map(|r| specs_avatar::CrewRoom {
        width: r.width,
        height: r.height,
    })
}

fn from_specs_phase(phase: specs_avatar::CrewPilePhase) -> CrewPilePhase {
    match phase {
        specs_avatar::CrewPilePhase::Intro => CrewPilePhase::Intro,
        specs_avatar::CrewPilePhase::Live => CrewPilePhase::Live,
        specs_avatar::CrewPilePhase::Exit => CrewPilePhase::Exit,
    }
}

/// Runs the `crew-pile-physics` M2 probe via `fabushi_ui_specs::avatar`.
pub fn probe_crew_pile_physics(
    room: Option<CrewRoom>,
    seed: Option<u32>,
) -> CrewPilePhysicsProbeReport {
    let rep = specs_avatar::probe_crew_pile_physics(to_specs_room(room), seed);
    CrewPilePhysicsProbeReport {
        step_hz: rep.step_hz,
        solver_iterations: rep.solver_iterations,
        body_count: rep.body_count,
        characters: rep.characters,
        breathe_period_sec: rep.breathe_period_sec,
        phase: from_specs_phase(rep.phase),
        settled: rep.settled,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrewPileReducedMotionProbeReport {
    pub max_squash: f64,
    pub max_tilt: f64,
    pub all_faces_idle: bool,
    pub failed_url_fallback: bool,
    pub body_count: usize,
}

/// Runs the `crew-pile-reduced-motion-and-broken-url` M2 probe via `fabushi_ui_specs::avatar`.
pub fn probe_crew_pile_reduced_motion_and_broken_url(
    room: Option<CrewRoom>,
    seed: Option<u32>,
) -> CrewPileReducedMotionProbeReport {
    let rep = specs_avatar::probe_crew_pile_reduced_motion_and_broken_url(to_specs_room(room), seed);
    let pile = CrewPile::new(seed.unwrap_or(0xC0FF_EE42), true, room.unwrap_or(DEFAULT_ROOM));
    let failed_set = HashSet::from(["file:///nonexistent/openbot_corrupt_avatar.webp".to_string()]);
    let _stage = render_crew_pile_stage(&pile, 0.0, Some(&failed_set));
    CrewPileReducedMotionProbeReport {
        max_squash: rep.max_squash,
        max_tilt: rep.max_tilt,
        all_faces_idle: rep.all_faces_idle,
        failed_url_fallback: rep.failed_url_fallback,
        body_count: rep.body_count,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvatarHorizonCullProbeReport {
    pub culled_at_0_02: bool,
    pub alpha_at_0_02: f64,
    pub culled_at_0_06: bool,
    pub alpha_at_0_06: f64,
}

/// Runs the `avatar-horizon-cull` M2 probe via `fabushi_ui_specs::avatar`.
pub fn probe_avatar_horizon_cull() -> AvatarHorizonCullProbeReport {
    let rep = specs_avatar::probe_avatar_horizon_cull();
    AvatarHorizonCullProbeReport {
        culled_at_0_02: rep.culled_at_0_02,
        alpha_at_0_02: rep.alpha_at_0_02,
        culled_at_0_06: rep.culled_at_0_06,
        alpha_at_0_06: rep.alpha_at_0_06,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvatarMidMorphProbeReport {
    pub snapped_to_rest: bool,
    pub max_pose_jump: f64,
    pub switch_at_sec: f64,
}

/// Runs the `avatar-mid-morph` M2 probe via `fabushi_ui_specs::avatar`.
pub fn probe_avatar_mid_morph() -> AvatarMidMorphProbeReport {
    let rep = specs_avatar::probe_avatar_mid_morph();
    AvatarMidMorphProbeReport {
        snapped_to_rest: rep.snapped_to_rest,
        max_pose_jump: rep.max_pose_jump,
        switch_at_sec: rep.switch_at_sec,
    }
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
    fn m2_avatar_probes_meet_test_infra_invariants() {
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
