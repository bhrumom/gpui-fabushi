//! OpenCode-aligned standalone CEF 156 browser engine client, installer, wire protocol,
//! state machines (Find, Site Info, Device Emulation, Prompts/Permissions/Auth/Popups,
//! Residency, Site Zoom, SQLite History), zero-PNG BGRA8 surface pipe, and CDP/Backend bridge.

pub mod address;
pub mod backend_bridge;
pub mod device;
pub mod failure;
pub mod find;
pub mod frame;
pub mod history;
pub mod host;
pub mod installer;
pub mod prompts;
pub mod protocol;
pub mod residency;
pub mod site;
pub mod site_zoom;

pub use address::{HostDisplay, bare_url, display_host, elide_host_left, host_display, host_of, resolve_address};
pub use backend_bridge::{CefEngineBackend, CefEngineCdpTransport, CefEngineSessionFactory};
pub use device::{
    DEVICE_SCALE_OPTIONS, Device, DevicePreset, MORE_DEVICE_PRESETS, Profile, QUICK_DEVICE_PRESETS,
    find_device_preset, valid_device_dimension,
};
pub use failure::{LoadFailureInfo, LoadFailureKind, refusal_message};
pub use find::{FindEvent, FindState};
pub use frame::{BgraFrame, FrameWaker, SurfaceMap, TabSurfaceFrame};
pub use history::{HighlightSpan, HistoryStore, HistoryVisit, highlight_matches};
pub use host::{CefEngineHost, CefHostUiEvent, CefTabState};
pub use installer::{
    CEF_VERSION, DEFAULT_ENGINE_INDEX_URL, ENGINE_DOWNLOAD_MB, ENGINE_REVISION, ENV_ENGINE_APP,
    ENV_ENGINE_BIN, ENV_ENGINE_PROFILE, ENV_ENGINE_SOCKET, ENV_ENGINE_SOURCE, EngineFailure,
    EngineIndex, EngineRelease, EngineStatus, EngineTargetArtifact, Fault, InstalledEngine,
    NetFaultKind, PauseReason, current_target_key, download_and_install_engine,
    expected_engine_version, find_executable_in_dir, locate_installed_engine,
    resolve_engine_source_url, unpack_engine_archive, verify_file_sha256,
};
pub use prompts::{
    ACTIVATION_DELAY_MS, AuthGate, DialogGate, ExternalLinkAction, InputGuard, PermissionDecision,
    PermissionGate, PermissionScope, PopupGate, RefusalNotice, SiteDecision, SitePermissions,
    SiteSetting, TabPromptState, sanitize_prompt_text, sanitize_single_line_prompt,
    trustworthy_origin,
};
pub use protocol::{
    AuthChallenge, ContextKind, ContextMenuCommand, CookieSameSite, CursorKind, DialogKind,
    DownloadFile, DownloadState, EngineCapabilities, EngineMsg, HostMsg, MOD_ALT, MOD_CMD,
    MOD_CTRL, MOD_SHIFT, PageContextMenu, PageDialog, PermissionKind, PermissionPrompt,
    PickedElement, PointerBtn, TabSnapshot, WireCookie,
};
pub use residency::{ResidencyEffects, ResidencyEvent, TabResidency, step_residency};
pub use site::{SiteConnectionKind, SiteInfoEffect, SiteInfoEvent, SiteInfoState, SiteInfoStatus};
pub use site_zoom::{SiteZoomStore, ZOOM_STEPS, clamp_zoom, zoom_step_in, zoom_step_out};
