//! Fabushi Code Scenes ("视界 · 代码场景") — Douyin-style vertical interactive code-scene feed.

pub mod render_overlays;
pub mod state;
pub mod workspace;

pub use state::{PublishSceneDraft, SceneInputField, ScenesWorkspaceState, builtin_seed_dtos};
pub use workspace::{ScenesWorkspace, ScenesWorkspaceEvent};
