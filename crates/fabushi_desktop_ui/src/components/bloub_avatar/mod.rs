//! Fabushi Bloub & Plush Bot Avatar Engine, Clusters, Editor, Image Normalizer, and `CrewPile`.
//!
//! Pure-Rust specification types, physics, math, and headless evaluators (`evaluate_avatar_spec`
//! and M2 probes) are re-exported directly from `fabushi_ui_specs::avatar` (zero duplication,
//! zero CLI coupling to GPUI).

pub mod bot_engine;
pub mod clusters_and_editor;
pub mod crew_pile;
pub mod eyefit;
pub mod head_cases_renderer;
pub mod image_normalizer;
pub mod live_avatar;
pub mod plush_felt;
pub mod prism_renderer;
pub mod shanhaijing_renderer;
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
    EDITOR_UPLOAD_PREVIEW_PX, FeltStatusBadgeState, KnownChannelIcon, OverlappingAvatarRowLayout,
    PLUSH_BODY_SCALE as PLUSH_BODY_SCALE_F32, SIDEBAR_BADGE_BUMP_MS, SIDEBAR_BADGE_RESIZE_MS,
    SIDEBAR_BADGE_ROLL_IN_MS, SIDEBAR_BADGE_ROLL_OFFSET_RATIO, SIDEBAR_BADGE_ROLL_OUT_MS,
    SIDEBAR_FELT_DEFAULT_BOX_PX, SIDEBAR_FELT_RING_BORDER_PX, SIDEBAR_FELT_RING_WIDTH_PX,
    SIDEBAR_FELT_WAITING_BOX_PX, SIDEBAR_WAIT_TOOLTIP_OPEN_DELAY_MS, SidebarBadgeAnimator,
    SidebarBadgePhase, SidebarBadgeTransformSample, SidebarFeltBadge, SidebarPlushRingKind,
    SidebarPlushRingSpec, SidebarRoutinePhase, SidebarWaitReason, WORKING_BADGE_BALL_SIZE_PX,
    WORKING_BADGE_BALL_SPECS, WORKING_BADGE_HEIGHT_PX, WORKING_BADGE_LOOP_MS,
    WORKING_BADGE_STAGGER_MS, WORKING_BADGE_WIDTH_PX, WORKING_FACE_NOMINAL_MS,
    WorkingBadgeLayoutSnapshot, channel_activity_sentence, channel_icon_glyph,
    channel_icon_tile_colors, compute_overlapping_avatar_row_layout, compute_working_badge_layout,
    known_channel_icon, render_agent_avatar, render_agent_flat_svg, render_avatar_editor_popover,
    render_channel_avatar, render_channel_avatar_with_hover, render_channel_icon_tile,
    render_felt_status_badge, render_sidebar_felt_badge, resolve_channel_brief_avatar_style,
    resolve_channel_cluster, resolve_channel_cluster_sized, sidebar_plush_ring_svg_defs,
    working_ball_hop_sample,
};
pub use crew_pile::*;
pub use eyefit::*;
pub use head_cases_renderer::*;
pub use image_normalizer::*;
pub use live_avatar::*;
pub use plush_felt::*;
pub use prism_renderer::*;
pub use shanhaijing_renderer::*;
pub use silhouettes::*;

pub use fabushi_ui_specs::avatar::{
    AvatarClusterEvalReport, AvatarEvalError, AvatarEvalProfileReport, AvatarEvalReport,
    AvatarEvalRequest, AvatarEyeSideReport, AvatarEyesEvalReport, AvatarHorizonCullProbeReport,
    AvatarMidMorphProbeReport, AvatarNormalizedImageEvalReport, AvatarOrnamentsEvalReport,
    CANDY_COLOR_COUNT, CANDY_JUICY_COUNT, CANDY_MACARON_COUNT, CandyColorGroup, CandyColorId,
    CandyFinish, CrewPilePhysicsProbeReport, CrewPileReducedMotionProbeReport,
    HEAD_CASE_ALL24_COUNT, HEAD_CASE_BLINK_DURATION_SEC, HEAD_CASE_COUNT, HEAD_CASE_CREW_COUNT,
    HEAD_CASE_MAX_PITCH_RAD, HEAD_CASE_MAX_ROLL_RAD, HEAD_CASE_MAX_YAW_RAD,
    HEAD_CASE_POWER_DURATION_SEC, HEAD_CASE_SPECS, HEAD_CASE_SUTRA_COUNT,
    HEAD_CASE_YAWN_DURATION_SEC, HeadCaseBrowKind, HeadCaseFramePose, HeadCaseGroup, HeadCaseId,
    HeadCaseMotionInput, HeadCaseNoseKind, HeadCaseSpec, HeadProjPoint, PRISM_BLINK_DURATION_SEC,
    PRISM_COLOR_COUNT, PRISM_JEWEL_COUNT, PRISM_LOOP_SEC, PRISM_POWER_DURATION_SEC,
    PRISM_RAINBOW_COUNT, PRISM_SAFE_MARGIN, PRISM_SHAPE_COUNT, PrismAccentKind, PrismColorGroup,
    PrismColorId, PrismEyeFace, PrismFinish, PrismFramePose, PrismImpulseKind, PrismMotionInput,
    PrismNormalSprite, PrismProjectedEye, PrismShaderMode, PrismShapeId, SHANHAIJING_BEAST_COUNT,
    SHANHAIJING_CLOUD_ASSET, SHANHAIJING_EMOTE_DURATION_SEC, SHANHAIJING_SPECS,
    ShanhaijingBeastId, ShanhaijingBeastParts, ShanhaijingBeastSpec, ShanhaijingEyeSpec,
    ShanhaijingFramePose, ShanhaijingMotionInput, ShanhaijingQuadrupedPose, ShanhaijingRigKind,
    ShanhaijingRigPivots, ShanhaijingRigPose, ShanhaijingSerpentPose, ShanhaijingTailedPose,
    ShanhaijingWingedPose, bake_prism_normal_sprite, composite_candy_live_with_sprite,
    composite_candy_rgba, composite_prism_live_with_sprite, composite_prism_rgba, eval_prism_sdf,
    evaluate_avatar_spec, head_case_blink_amount, head_case_clamp01, head_case_emote_envelope,
    head_case_power_envelope, head_case_smoothstep, head_case_yawn_amount,
    is_valid_candy_wire_token, is_valid_head_case_wire_token, is_valid_prism_wire_token,
    majestic_wing_curve, parse_candy_shape_wire, prism_model_eyes, probe_avatar_horizon_cull,
    probe_avatar_mid_morph, probe_crew_pile_physics,
    probe_crew_pile_reduced_motion_and_broken_url, project_head_point, render_candy_swatch_rgba,
    render_prism_swatch_rgba, sample_head_case_pose, sample_prism_pose, sample_shanhaijing_pose,
    shade_candy_vinyl_buffer, shanhaijing_blink_amount, shanhaijing_emote_envelope,
};

/// Public type alias matching `CrewPilePhysics`.
pub type CrewPilePhysics = CrewPile;
