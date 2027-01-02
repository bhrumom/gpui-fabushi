//! Module definitions for `crates/fabushi_desktop/src/views`

pub mod app_shell;
pub mod apple_sidebar;
pub mod auth;
pub mod boxes;
pub use fabushi_desktop_browser as browser;
pub mod call_overlay;
pub mod canonical_composer;
pub mod chat_sidebar;
pub mod community_contracts;
pub mod community {
    pub use fabushi_desktop_community::*;
    pub use super::community_contracts::{verify_cmd_shift_c_toggle_contract, verify_logout_workspace_teardown_contract};
}
pub mod composer;
pub mod computer_workbench;
pub mod connect;
pub use fabushi_desktop_content_hub as content_hub;
pub mod context_inspector;
pub mod conversation_stage;
pub mod cua_pip_window;
pub mod drawer;
pub mod field_autocomplete;
pub mod fworld_stage;
pub mod global_tasks_workspace;
pub mod main_menu_drawer;
pub mod media_viewer;
pub mod modal_boxes_suite;
pub mod nav_rail;
pub mod openbot;
pub mod point_and_chat;
pub mod remote_terminal_view;
pub mod scenes;
pub mod settings;
pub mod settings_workspace;
pub mod shell;
pub mod sidebar;
pub mod stage;
pub use fabushi_desktop_ui::tdesktop_theme;
pub use fabushi_desktop_ui::views_theme as theme;
pub mod usage_dialog;

pub use app_shell::ModalContainer;
pub use apple_sidebar::{AppleAppSidebar, AppleSidebarEvent, AppleSidebarSection};
pub use browser::{
    BrowserEngineKind, BrowserViewportStats, BrowserWorkspace, CdpViewportSurface,
};
pub use call_overlay::{CallOverlay, GroupCallParticipantTile, TalkModeState, TranscriptEntry};
pub use canonical_composer::CanonicalComposer;
pub use chat_sidebar::ChatSidebar;
pub use community::{
    ActiveCommunityInput, CommunityLayoutMode, CommunityRoute, CommunityWorkspace,
    CommunityWorkspaceAction, FeedDensity,
};
pub use computer_workbench::{ComputerWorkbench, HostDeviceSpec};
pub use connect::{
    ConnectModalEvent, ConnectModalOpenRequest, ConnectModalTab, ConnectProviderModal,
};
pub use content_hub::{ContentHubEvent, ContentHubSection, ContentHubWorkspace};
pub use context_inspector::ContextInspector;
pub use conversation_stage::ConversationStage;
pub use global_tasks_workspace::GlobalTasksWorkspace;
pub use main_menu_drawer::{MainMenuCommand, MainMenuDrawer};
pub use media_viewer::{rgba8_to_render_image, MediaViewer, MediaViewerItem, VideoPipState};
pub use modal_boxes_suite::{ActiveModalDialog, ModalActionOutcome, ModalDialogKind};
pub use nav_rail::NavRail;
pub use openbot::OpenBotWorkspaceShell;
pub use remote_terminal_view::RemoteTerminalView;
pub use settings_workspace::{SettingsMutation, SettingsPageId, SettingsWorkspaceView};
pub use shell::AppShell;
pub use stage::audio_player_bar::{AudioBarTrack, AudioPlayerBarAction, GlobalAudioPlayerBar};
pub use stage::cards::*;
pub use drawer::downloads_manager::{
    allocate_unique_download_path, resolve_default_downloads_dir, sanitize_download_filename,
    DownloadsFilterTab, DownloadsManagerAction, DownloadsManagerView, ManagedTransferItem,
    ManagedTransferStatus, TransferDirection,
};
pub use tdesktop_theme::{TdesktopThemeMode, TdesktopThemePalette, tr_str};
pub use usage_dialog::{ModelRecommendation, UsageDialogEvent, UsageDialogView};
pub use composer::{
    AttachmentsDrawer, FormattingBar, ImeSafetyMachine, ImeState, KeyAction,
    SessionFreeLimitPanel, SessionGoLimitTray, TextStyleKind, UnpaidFreeModelPicker,
    UpgradeModalThrottle, VoiceGestureMachine, VoiceGestureState,
};
pub use drawer::inspector_tabs::{
    InspectorTab, MemberItem, MembersTabModel, ProfileTabModel, SettingsTabModel,
    SharedFileItem, SharedLinkItem, SharedMediaSubTab, SharedMediaTabModel,
};

pub mod iv;
pub use iv::*;

pub mod simple_welcome;
pub use simple_welcome::{SimpleModeShellController, StarterCardDispatch};

/// Records one render duration when `FABUSHI_FRAME_LOG` names a directory.
/// Idle builds leave the variable unset, so this is a no-op in normal runs.
pub(crate) struct FrameProbe {
    label: &'static str,
    started: std::time::Instant,
    enabled: bool,
}

impl FrameProbe {
    pub(crate) fn start(label: &'static str) -> Self {
        let enabled = std::env::var_os("FABUSHI_FRAME_LOG").is_some();
        Self {
            label,
            started: std::time::Instant::now(),
            enabled,
        }
    }
}

impl Drop for FrameProbe {
    fn drop(&mut self) {
        if !self.enabled {
            return;
        }
        let Some(dir) = std::env::var_os("FABUSHI_FRAME_LOG") else {
            return;
        };
        let path = std::path::PathBuf::from(dir).join(format!("{}.log", self.label));
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            use std::io::Write;
            let ms = self.started.elapsed().as_secs_f64() * 1000.0;
            let _ = writeln!(file, "{ms:.3}");
        }
    }
}
