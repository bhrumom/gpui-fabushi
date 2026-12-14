//! Built-in Interactive Browser views (`BrowserWorkspace`, `CefEngineSurface`,
//! `opencode_chrome`, `CdpViewportSurface`, `recorder_panel`, `store_panel`, and engine metadata).

pub mod agent_overlay;
pub mod cdp_surface;
pub mod chrome_tab_strip;
pub mod design_mode;
pub mod engine_surface;
pub mod fingerprint_panel;
pub mod fingerprint_state;
pub mod login_import;
pub mod openbot_browser_chrome;
pub mod openbot_full_view;
pub mod openbot_session;
pub mod opencode_chrome;
pub mod picked_element;
pub mod recorder_panel;
pub mod store_panel;
pub mod task_spaces;
pub mod workspace;

pub use agent_overlay::{
    format_js_dialog_banner, format_manual_takeover_banner, format_permission_banner,
    format_permission_reason_banner, format_permission_reason_banner_from_keys,
    format_takeover_overlay_banner, format_waiting_takeover_banner, permission_kind_to_reason,
    project_cursor_to_canvas_px, resolve_browser_takeover_banner_model, AgentCursorState,
    AgentOverlayState, JsDialogBannerModel, PermissionBannerModel, PermissionReasonBannerModel,
    ProjectedCursorPx, TakeoverOverlayBannerModel,
};
pub use cdp_surface::{decode_png_to_render_image, map_point_contain, CdpViewportSurface};
pub use chrome_tab_strip::{
    compute_chrome_tab_content_policy, compute_chrome_tab_strip_layout,
    should_show_chrome_tab_trailing_divider, stable_tab_element_id_hash, ChromeTabContentPolicy,
    ChromeTabHoverCardView, ChromeTabStripLayout, ChromeTabStripParams,
    CHROME_TAB_ACTIVE_HEIGHT_PX, CHROME_TAB_ACTIVE_ICON_AND_CLOSE_MIN_PX,
    CHROME_TAB_ACTIVE_TITLE_MIN_PX, CHROME_TAB_DIVIDER_HEIGHT_PX, CHROME_TAB_FILLET_RADIUS_PX,
    CHROME_TAB_INACTIVE_CLOSE_ALWAYS_PX, CHROME_TAB_INACTIVE_CLOSE_HOVER_PX,
    CHROME_TAB_INACTIVE_HEIGHT_PX, CHROME_TAB_INACTIVE_TITLE_MIN_PX,
    CHROME_TAB_MIN_ACTIVE_WIDTH_PX, CHROME_TAB_MIN_INACTIVE_WIDTH_PX, CHROME_TAB_NTB_SIZE_PX,
    CHROME_TAB_STANDARD_WIDTH_FULL_PX, CHROME_TAB_STANDARD_WIDTH_SIDE_PANEL_PX,
    CHROME_TAB_STRIP_HEIGHT_PX, CHROME_TAB_TOP_RADIUS_PX, CHROME_TAB_ULTRA_MIN_WIDTH_PX,
};
pub use design_mode::{
    contain_draw_rect, project_css_rect_to_overlay_px, project_norm_bp_to_overlay_px,
    BrowserDataMutationKind, BrowserWorkspaceEvent, DesignHandoffTarget, DesignModePanelState,
    OverlayBoxPx,
};
pub use engine_surface::{
    bgra_frame_to_render_image, compute_surface_draw_rect, estimate_cef_context_menu_height,
    format_selection_search_label, is_http_or_https_url, map_point_cef_surface,
    map_point_cef_surface_with_frame, project_cef_context_menu_position, CefEngineSurface,
    CefEngineSurfaceEvent, CEF_PAGE_CONTEXT_MENU_WIDTH_PX,
};
pub use fingerprint_panel::render_fingerprint_or_session_tab;
pub use fingerprint_state::{
    FingerprintProfileUiItem, FingerprintStudioSection, FingerprintStudioState, ProxyHealthUi,
    SessionInspectorSubTab,
};
pub use login_import::{
    collect_importable_profiles, format_login_import_feedback, format_tcc_keychain_guidance,
    LocalBrowserProfileOption, LoginImportFeedback, LoginImportPopoverState,
};
pub use openbot_browser_chrome::{
    browser_profile_hue_color, openbot_browser_icon, render_browser_owner_avatar,
    render_browser_preview_thumbnail_content, OpenBotBrowserIcon,
};
pub use openbot_session::{
    browser_action_label, browser_address_url, browser_completion, browser_display_url,
    browser_search_query, browser_search_url, browser_shortcut_glyph, browser_suggestions,
    format_teach_message_for_chat, is_recordable_browser_url, resolve_browser_view_command,
    BrowserDockUiState, BrowserHistoryEntry, BrowserIslandView, BrowserPopupFailure,
    BrowserShortcutName, BrowserShortcutPlatform, BrowserSuggestion, BrowserSuggestionKind,
    BrowserTabEntry, BrowserTabIndexTarget, BrowserTabOwner, BrowserTabPreview,
    BrowserTeachUiState, BrowserViewCommand, ClosedBrowserTab, OpenBotBrowserSession, TabPlacement,
    BROWSER_ADDRESS_ROW_HEIGHT_PX, BROWSER_BUSY_CAPTURE_INTERVAL_MS, BROWSER_CLOSED_LIMIT,
    BROWSER_DOCK_MAX_WIDTH_PX, BROWSER_DOCK_REPLY_CLOSE_MS, BROWSER_FULL_TOP_HEIGHT_PX,
    BROWSER_HISTORY_LIMIT, BROWSER_IDLE_CAPTURE_INTERVAL_MS, BROWSER_MAC_TRAFFIC_LIGHTS_INSET_PX,
    BROWSER_MAX_SUGGESTIONS, BROWSER_MAX_TABS, BROWSER_NEW_TAB_URL, BROWSER_PREVIEW_ASPECT_RATIO,
    BROWSER_SEARCH_URL, BROWSER_TAB_MAX_WIDTH_PX, BROWSER_TAB_MIN_WIDTH_PX,
};
pub use opencode_chrome::OpenCodeBrowserUiState;
pub use picked_element::{
    build_dock_submission, format_picked_element_chip, format_picked_element_inline,
    format_picked_element_status_banner, human_readable_element_text, is_raw_node_placeholder,
    localized_element_kind, DockPickedElement, MAX_DOCK_PICKED_ELEMENTS,
};
pub use recorder_panel::{BrowserLogEntry, BrowserLogLevel, ChromeProbeUiState, RecorderPanelState};
pub use store_panel::StorePanelState;
pub use task_spaces::{
    format_concise_action_pill, FinishSpacePlan, FinishSpacePolicy, TaskSpaceEntry, TaskSpaceKind,
    TaskSpaceStatus, TaskSpacesState, TaskTabOrigin, USER_TASK_SPACE_ID,
};
pub use workspace::{
    ActiveBrowserInput, BrowserInspectorTab, BrowserWorkspace, BrowserWorkspaceConfig,
};

/// Active rendering engine backing a built-in browser tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BrowserEngineKind {
    /// OpenCode-architecture out-of-process CEF 156 sidecar engine (`CefEngineSurface`).
    CefEngine,
    /// Cross-platform / headless Rust CDP offscreen viewport (`CdpViewportSurface`).
    RustCdp,
    /// Native macOS out-of-process WebKit (`EmbeddedWkWebView`) compatibility engine.
    WkWebView,
}

impl BrowserEngineKind {
    pub fn default_for_platform() -> Self {
        Self::default_for_platform_with_cef_available(true)
    }

    /// Selects the primary browser engine for the platform:
    /// - `CefEngine` is the primary default whenever available so macOS, Windows, and Linux users
    ///   get live Agent Cursor Overlay, Hierarchical Snapshot v3, Isolated World, OOPIF, and
    ///   TaskSpaces out of the box.
    /// - Falls back cleanly to `WkWebView` on macOS only when the CEF binary is unavailable
    ///   (outside headless/offline test environments).
    pub fn default_for_platform_with_cef_available(cef_available: bool) -> Self {
        #[cfg(target_os = "macos")]
        {
            if !cef_available
                && !crate::components::bots::EmbeddedWkWebView::is_headless_or_offline_test_env()
            {
                return Self::WkWebView;
            }
        }
        let _ = cef_available;
        Self::CefEngine
    }

    pub fn from_preference(preferred_engine: &str, headless_or_offline: bool) -> Self {
        Self::from_preference_with_cef_available(preferred_engine, headless_or_offline, true)
    }

    pub fn from_preference_with_cef_available(
        preferred_engine: &str,
        headless_or_offline: bool,
        cef_available: bool,
    ) -> Self {
        let normalized = preferred_engine.trim().to_ascii_lowercase();
        #[cfg(target_os = "macos")]
        {
            if !headless_or_offline {
                if matches!(normalized.as_str(), "wkwebview" | "webkit" | "safari") {
                    return Self::WkWebView;
                }
                if !cef_available && !matches!(normalized.as_str(), "cef" | "chromium") {
                    return Self::WkWebView;
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (normalized, headless_or_offline, cef_available);
        }
        Self::CefEngine
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::CefEngine => "Fabushi Chromium Engine",
            Self::RustCdp => "Rust CDP",
            Self::WkWebView => "Native WebKit",
        }
    }

    pub fn is_cef_engine(self) -> bool {
        matches!(self, Self::CefEngine)
    }

    pub fn is_native_wkwebview(self) -> bool {
        matches!(self, Self::WkWebView)
    }

    pub fn supports_cdp_surface(self) -> bool {
        matches!(self, Self::CefEngine | Self::RustCdp)
    }
}

/// Inspectable viewport telemetry summary shared across browser surface implementations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserViewportStats {
    pub engine: BrowserEngineKind,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub frame_revision: u64,
    pub has_frame: bool,
}

#[cfg(test)]
mod browser_engine_kind_tests {
    use super::BrowserEngineKind;

    #[test]
    fn from_preference_honors_platform_and_headless_mode() {
        assert_eq!(
            BrowserEngineKind::default_for_platform(),
            BrowserEngineKind::CefEngine
        );
        assert_eq!(
            BrowserEngineKind::from_preference("cef", false),
            BrowserEngineKind::CefEngine
        );
        assert_eq!(
            BrowserEngineKind::from_preference("chromium", false),
            BrowserEngineKind::CefEngine
        );
        assert_eq!(
            BrowserEngineKind::from_preference("auto", true),
            BrowserEngineKind::CefEngine
        );
        assert_eq!(
            BrowserEngineKind::from_preference("auto", false),
            BrowserEngineKind::CefEngine
        );
        if cfg!(target_os = "macos") {
            assert_eq!(
                BrowserEngineKind::from_preference("wkwebview", false),
                BrowserEngineKind::WkWebView
            );
            assert_eq!(
                BrowserEngineKind::from_preference_with_cef_available("auto", false, false),
                BrowserEngineKind::WkWebView
            );
            assert_eq!(
                BrowserEngineKind::from_preference_with_cef_available("cef", false, false),
                BrowserEngineKind::CefEngine
            );
        } else {
            assert_eq!(
                BrowserEngineKind::from_preference("wkwebview", false),
                BrowserEngineKind::CefEngine
            );
            assert_eq!(
                BrowserEngineKind::from_preference_with_cef_available("auto", false, false),
                BrowserEngineKind::CefEngine
            );
        }
    }
}

