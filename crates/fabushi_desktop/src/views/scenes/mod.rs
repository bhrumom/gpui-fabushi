//! Unified Douyin-style Immersive Browse Stage & Code Scenes Runtime Host.
//!
//! Powered by `fabushi_harness::scenes::LocalSceneRuntimeServer` (sandboxed loopback runtime with
//! offline Three.js r180 module + core pair and static-at-boot AOT WebGL2 Turbo Governor),
//! macOS hardware CoreAnimation `MacSceneDeck` + `EmbeddedWkWebView`, persistent `ScenePosterCache`,
//! and zero-copy `CefEngineSurface` on Windows/Linux.
//! Surfaces real published Code Scenes, Games, Books, and Moments posts bound to their publishing
//! Bots — with zero hardcoded fake/seed data.

pub mod pool;
pub mod render_overlays;
pub mod render_stage;
pub mod state;
pub mod workspace;

pub use pool::{
    LiveStagePool, MACOS_SWIPE_SPRING_DURATION_MS, MAX_BACKGROUND_PREWARM_DEPTH,
    MAX_LIVE_POOL_SLOTS, NextSlotPrewarmStatus, PREWARM_FPS_HEALTH_THRESHOLD,
    PREWARM_MAX_DEFER_FALLBACK_MS, PREWARM_RETRY_POLL_MS, PREWARM_STABILIZE_DELAY_MS,
    PREWARM_TIMEOUT_MS, PREWARM_WARM_PROMOTION_DELAY_MS, PooledSlotMeta,
    RAPID_SWIPE_COLD_NAV_DEBOUNCE_MS, SWIPE_TRANSITION_DURATION_MS, SWIPE_TRANSITION_FRAME_MS,
    ScenePerfTier, StageSlot, SwipeSpringTransition, SwipeWheelController,
    effective_prewarm_delay_ms, is_fast_prewarm_eligible, is_fps_gated_prewarm_eligible,
    should_loading_finished_mark_warm_ready, should_reload_slot_on_plugin_installed,
};
pub use state::{
    ConnectedFederatedSiteSummary, DOUYIN_WHEEL_SWITCH_DEBOUNCE_MS, ImmersiveAuthorInfo,
    ImmersiveFeedFilter, ImmersiveFeedItem, ImmersiveItemPayload, PublishSceneDraft,
    STARTER_THREE_SCENE_TEMPLATE, SceneInputField, ScenesWorkspaceState,
    TelemetryDisplayFingerprint, displayed_fps_bucket,
};
pub use workspace::{
    ScenesPerfAuditSnapshot, ScenesWorkspace, ScenesWorkspaceEvent,
    encode_bgra_snapshot_to_poster_jpeg, extract_verified_fapp_cover_bytes,
    parse_scene_bridge_event_json,
};
