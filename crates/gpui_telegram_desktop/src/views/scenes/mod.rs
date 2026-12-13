//! Unified Douyin-style Immersive Browse Stage & Code Scenes Runtime Host.
//!
//! Powered by `fabushi_harness::scenes::LocalSceneRuntimeServer` (sandboxed loopback runtime with
//! offline Three.js r180 module + core pair), native `EmbeddedWkWebView` on macOS (with z-order
//! safe rails + BGRA8 freeze-frame occlusion), and `CefEngineSurface` on Windows/Linux.
//! Surfaces real published Code Scenes, Games, Books, and Moments posts bound to their publishing
//! Bots — with zero hardcoded fake/seed data.

pub mod pool;
pub mod render_overlays;
pub mod render_stage;
pub mod state;
pub mod workspace;

pub use pool::{
    LiveStagePool, MAX_LIVE_POOL_SLOTS, NextSlotPrewarmStatus, PREWARM_STABILIZE_DELAY_MS,
    PooledSlotMeta, ScenePerfTier, StageSlot, SwipeWheelController,
    should_loading_finished_mark_warm_ready, should_reload_slot_on_plugin_installed,
};
pub use state::{
    DOUYIN_WHEEL_SWITCH_DEBOUNCE_MS, ImmersiveAuthorInfo, ImmersiveFeedFilter, ImmersiveFeedItem,
    ImmersiveItemPayload, PublishSceneDraft, STARTER_THREE_SCENE_TEMPLATE, SceneInputField,
    ScenesWorkspaceState,
};
pub use workspace::{ScenesWorkspace, ScenesWorkspaceEvent};
