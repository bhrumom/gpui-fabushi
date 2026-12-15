//! Fabushi Remote Engine — cross-platform low-latency remote desktop, persistent PTY mux,
//! local IPC, hardware-accelerated codec/ABR, HID input, audio, clipboard, file transfer,
//! accessibility, display/privacy, and power management engine.

pub mod accessibility;
pub mod audio;
pub mod ax_platform;
pub mod capabilities;
pub mod capture;
pub mod clipboard;
pub mod codec;
pub mod control_lease;
pub mod cua_rich_actions;
pub mod cua_runtime;
pub mod cursor_motion;
pub mod cursor_overlay;
pub mod desktop_capture_scale;
pub mod display_privacy;
pub mod draw_overlay_bridge;
pub mod error;
pub mod file_transfer;
pub mod focus_guard;
pub mod grounding;
pub mod input;
pub mod input_arbiter;
pub mod input_pacing;
pub mod ipc;
pub mod macos_permissions;
pub mod platform_guards;
pub mod power;
pub mod presence;
pub mod snapshot_store;
pub mod terminal;
pub mod trajectory;
pub mod verify_state;

pub use ax_platform::point_inspect::{
    PointInspectAncestor, PointInspectResult, PointPermissionStatus, inspect_element_at_point,
    probe_point_permissions,
};
pub use capture::point_capture::{
    PointCaptureBundle, PointCaptureRequest, capture_point_and_chat_bundle,
};
pub use control_lease::LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX;
pub use cua_runtime::{
    HumanTakeoverInputKind, HumanTakeoverInputRequest, HumanTakeoverInputResult,
};
pub use draw_overlay_bridge::{
    NativeDrawKind, NativeDrawOverlayManager, NativeDrawOverlayState, NativeDrawPrimitive,
};
pub use error::{EngineResult, RemoteEngineError};
pub use input_arbiter::{
    ArbiterDecision, ArbiterMode, FABUSHI_EVENT_TAG, HeldInputItem, HeldInputStep,
    HeldInputTracker, HumanInputArbiter, HumanInputEvent, KillSwitch, KillSwitchOutcome,
    PointerTolerance, ProcessIdentity, probe_process_identity,
};
pub use platform_guards::{
    CompositePaintTracker, GuardRect, OcclusionResult, ScreenWindowLayer, UiaActionPattern,
    UiaActionPatternLadder, UwpWindowInfo, WaylandPrivateSourceCheck, WaylandSourceType,
    WinHookPumpStatus,
};

use std::sync::atomic::{AtomicBool, Ordering};

static HEADLESS_TEST_MODE: AtomicBool = AtomicBool::new(false);

/// Enables process-wide headless test mode (used by external integration tests and offline runners).
pub fn set_headless_test_mode(enabled: bool) {
    HEADLESS_TEST_MODE.store(enabled, Ordering::SeqCst);
}

/// Returns `true` when running inside unit/integration tests or with `GPUI_OFFLINE_TEST` set,
/// so native macOS/Windows GUI, audio, display, and HID FFI calls stay deterministically headless.
#[inline]
pub fn is_headless_test_env() -> bool {
    cfg!(test)
        || HEADLESS_TEST_MODE.load(Ordering::Relaxed)
        || std::env::var_os("GPUI_OFFLINE_TEST").is_some()
}
