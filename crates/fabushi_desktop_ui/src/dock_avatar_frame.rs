//! Pure shared frame buffer and dock mode enum lifted out of `bot_dock_overlay` / `shell_bot_fusion`
//! so `fabushi_desktop_ui` (`bloub_avatar::live_avatar`) has zero back-edge into `fabushi_desktop_bots`.

use std::sync::{Arc, OnceLock};

use gpui::RenderImage;
use parking_lot::Mutex;

/// 3-state floating Bot dock inside fullscreen tab view (`image_8.png`, `image_9.png`, `image_10.png`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullViewBotDockMode {
    /// Bottom-center floating Bot input pill (`image_8.png`); clicking expands to `ExpandedChat`.
    ComposerBar,
    /// Expanded floating Bot chat panel (`image_9.png`) hosting live stage + composer.
    ExpandedChat,
    /// Collapsed bottom-right floating bot avatar button with live activity animation & pill.
    MinimizedIcon,
}

/// Prefix shared by the fullscreen minimized bot dock live avatar instance key.
pub const FULLVIEW_DOCK_AVATAR_PREFIX: &str = "fullview-dock-fab-bot:";

/// Snapshot of the latest painted frame for the fullscreen floating bot dock avatar.
#[derive(Clone)]
pub struct CapturedDockAvatarFrame {
    pub instance_key: String,
    pub image_id: u64,
    pub image: Arc<RenderImage>,
    /// Logical offset inside the `base_size x base_size` avatar container.
    pub offset_x: f32,
    pub offset_y: f32,
    /// Logical draw width and height of the avatar sprite.
    pub draw_size: f32,
    pub base_size: f32,
    /// When true, apply an anti-aliased circular clip when converting for native AppKit display.
    pub clip_circle: bool,
}

static LATEST_DOCK_AVATAR_FRAME: OnceLock<Mutex<Option<CapturedDockAvatarFrame>>> = OnceLock::new();

fn dock_avatar_slot() -> &'static Mutex<Option<CapturedDockAvatarFrame>> {
    LATEST_DOCK_AVATAR_FRAME.get_or_init(|| Mutex::new(None))
}

/// Publishes the freshly painted live avatar frame for the fullscreen bottom-right bot dock.
///
/// Returns the previously stored `RenderImage` when replaced with a different image handle so the
/// caller can pass it to `defer_drop_exclusive_images` and prevent GPU sprite-atlas leaks.
pub fn publish_dock_avatar_frame(frame: CapturedDockAvatarFrame) -> Option<Arc<RenderImage>> {
    let mut slot = dock_avatar_slot().lock();
    let new_img_id = frame.image.id;
    let prev = slot.replace(frame);
    prev.and_then(|old| {
        if old.image.id != new_img_id {
            Some(old.image)
        } else {
            None
        }
    })
}

/// Returns the latest painted live avatar frame matching `instance_key`, if available.
pub fn latest_dock_avatar_frame(instance_key: &str) -> Option<CapturedDockAvatarFrame> {
    let guard = dock_avatar_slot().lock();
    guard
        .as_ref()
        .filter(|f| f.instance_key == instance_key)
        .cloned()
}

/// Clears the cached dock avatar frame and returns its `Arc<RenderImage>` so the caller can drop
/// its GPU sprite-atlas slot promptly when hidden.
pub fn clear_dock_avatar_frame() -> Option<Arc<RenderImage>> {
    dock_avatar_slot().lock().take().map(|old| old.image)
}
