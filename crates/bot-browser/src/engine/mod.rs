//! OpenCode-aligned standalone CEF 156 browser engine client, installer, wire protocol,
//! state machines (Find, Site Info, Device Emulation, Prompts/Permissions/Auth/Popups,
//! Residency, Site Zoom, SQLite History), zero-PNG BGRA8 surface pipe, and CDP/Backend bridge.

pub mod address;
pub mod backend_bridge;
pub mod bookmarks;
pub mod device;
pub mod engine_log;
pub mod failure;
pub mod find;
pub mod frame;
pub mod history;
pub mod host;
pub mod host_pool;
pub mod import_sources;
pub mod installer;
pub mod prompts;
pub mod protocol;
pub mod residency;
pub mod site;
pub mod site_zoom;

pub use address::{
    HostDisplay, SearchEngine, bare_url, display_host, elide_host_left, host_display, host_of,
    is_web_search_query, resolve_address, resolve_address_with_search_engine,
};
pub use backend_bridge::{CefEngineBackend, CefEngineCdpTransport, CefEngineSessionFactory};
pub use bookmarks::{BookmarkStore, BrowserBookmark, MAX_BOOKMARKS};
pub use device::{
    DEVICE_SCALE_OPTIONS, Device, DevicePreset, MORE_DEVICE_PRESETS, Profile, QUICK_DEVICE_PRESETS,
    find_device_preset, valid_device_dimension,
};
pub use engine_log::{Ended, StderrTail};
pub use failure::{LoadFailureInfo, LoadFailureKind, refusal_message};
pub use find::{FindEvent, FindState};
pub use frame::{BgraFrame, FrameWaker, SurfaceMap, TabSurfaceFrame};
pub use history::{HighlightSpan, HistoryStore, HistoryVisit, highlight_matches};
pub use host::{
    CefEngineHost, CefHostUiEvent, CefTabState, DEFAULT_IDLE_SIDECAR_SHUTDOWN_TTL,
    EngineDiagnosticsSnapshot, OpenTabOptions, PasskeyRefusedInfo, PendingDownloadSave,
    RESPONSIVE_NARROW_VIEWPORT_THRESHOLD_PT, UnsupportedVideoInfo, compute_responsive_narrow_zoom,
};
pub use host_pool::{CefEngineHostPool, DEFAULT_MAX_CONCURRENT_PROFILE_HOSTS};
pub use import_sources::{
    DetectedBrowserProfile, DetectedBrowserSource, ExternalBrowserEngine,
    discover_external_browsers, import_history_from_profile, import_login_from_detected_profile,
    parse_cookie_file_to_wire, read_history_from_profile,
};
pub use installer::{
    CEF_VERSION, DEFAULT_ENGINE_INDEX_URL, ENGINE_DOWNLOAD_MB, ENGINE_REVISION, ENV_ENGINE_APP,
    ENV_ENGINE_BIN, ENV_ENGINE_PROFILE, ENV_ENGINE_SOCKET, ENV_ENGINE_SOURCE, EngineFailure,
    EngineIndex, EngineInstallInfo, EngineRelease, EngineStatus, EngineTargetArtifact, Fault,
    InstalledEngine, NetFaultKind, PauseReason, SOCKET_PATH_MAX, current_target_key,
    dir_disk_bytes, discard_engine_version, download_and_install_engine,
    download_and_install_engine_in_root, engine_root_dir, expected_engine_version,
    find_executable_in_dir, fit_socket_path, inspect_engine_install, locate_installed_engine,
    locate_installed_engine_in_root, prepare_spawn_socket, resolve_engine_source_url,
    uninstall_all_engines, unpack_engine_archive, verify_file_sha256,
};
pub use prompts::{
    ACTIVATION_DELAY_MS, AuthGate, DialogGate, ExternalLinkAction, InputGuard, PermissionDecision,
    PermissionGate, PermissionScope, PopupGate, RefusalNotice, SiteDecision, SitePermissions,
    SiteSetting, TabPromptState, sanitize_prompt_text, sanitize_single_line_prompt,
    trustworthy_origin,
};
pub use protocol::{
    AuthChallenge, ContextKind, ContextMenuCommand, CookieSameSite, CursorKind, DialogKind,
    DownloadFile, DownloadState, EngineCapabilities, EngineMsg, ExtensionMenuGroup,
    ExtensionMenuItem, ExtensionMenuItemKind, FileDialogKind, HostMsg, MOD_ALT, MOD_CMD, MOD_CTRL,
    MOD_SHIFT, PageContextMenu, PageDialog, PermissionKind, PermissionPrompt, PickedElement,
    PointerBtn, RemoteProxyConfig, SitePermissionEntry, TabSnapshot, WireCookie,
};
pub use residency::{ResidencyEffects, ResidencyEvent, TabResidency, step_residency};
pub use site::{SiteConnectionKind, SiteInfoEffect, SiteInfoEvent, SiteInfoState, SiteInfoStatus};
pub use site_zoom::{SiteZoomStore, ZOOM_STEPS, clamp_zoom, zoom_step_in, zoom_step_out};

/// Atomically writes `bytes` to `path` via a unique sibling temporary file in the same directory,
/// calling `sync_all` before renaming into place so partial writes never corrupt persisted state.
pub(crate) fn write_bytes_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    std::fs::create_dir_all(parent)?;

    let base_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("state");
    let pid = std::process::id();

    let mut attempt = 0u32;
    let (tmp_path, mut file) = loop {
        let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{base_name}.tmp.{pid}.{seq}"));
        match std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    };

    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}
