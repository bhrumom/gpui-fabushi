//! Pure-Rust, zero-GPUI specification, geometry, finite state machine, and
//! untrusted-screen-context fencing for **Fabushi Point and Chat (指向提问)**.
//!
//! Shared across Layer 0/1/3 crates (including `gpui_telegram_desktop` and
//! `gpui_telegram_cli`) without pulling GPUI into headless or CLI targets.

pub mod context_fence;
pub mod geometry;
pub mod hotkey;
pub mod state;

/// Pointer displacement (logical px) at or above which pointer-down transitions
/// from smart single-click element lock to rectangular marquee drag selection.
pub const DRAG_THRESHOLD_PX: f32 = 6.0;

/// Logical pixel padding added around a locked selection before clamping to display bounds.
pub const CAPTURE_PADDING_PX: f32 = 12.0;

/// Maximum long-edge resolution (physical px) for the primary cropped target image.
pub const MAX_CAPTURE_LONG_EDGE_PX: u32 = 1568;

/// Maximum long-edge resolution (physical px) for optional surrounding window context.
pub const MAX_CONTEXT_LONG_EDGE_PX: u32 = 1024;

/// Maximum number of attached screen regions carried in a single Point and Chat composer.
pub const MAX_ATTACHED_REGIONS: usize = 4;

/// Maximum UTF-8 byte budget per untrusted AX/OCR text field injected into screen context.
pub const MAX_UNTRUSTED_TEXT_BYTES: usize = 4096;

/// Default width (logical px) of the anchored floating Ask & Chat popover.
pub const POPOVER_DEFAULT_WIDTH_PX: f32 = 416.0;

/// Maximum height (logical px) of the anchored floating Ask & Chat popover.
pub const POPOVER_MAX_HEIGHT_PX: f32 = 540.0;

/// Vertical gap (logical px) between the selected screen rect and the anchored popover.
pub const POPOVER_ANCHOR_GAP_PX: f32 = 8.0;

pub use context_fence::{format_fenced_screen_context, truncate_utf8_bytes};
pub use geometry::{
    DisplayViewport, PopoverPlacement, ScreenRect, compute_popover_placement,
    compute_scaled_dimensions, should_enter_drag_select, should_include_surrounding_context,
};
pub use state::{
    AttachedScreenRegion, DEFAULT_QUICK_ACTIONS, EscOutcome, HotkeySpec, HoveredAncestor,
    HoveredTarget, PointAndChatMachine, PointAndChatMode, QuickActionChip,
};
