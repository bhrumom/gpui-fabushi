//! Submodule: crates/gpui_telegram_desktop/src/components/bots
pub mod bot_attach_web_view;
pub use bot_attach_web_view::BotAttachWebView;
pub mod fapp_host;
pub mod fapp_host_sync;
pub mod fapp_host_ui;
pub use fapp_host::{
    DesktopFappContributionsSnapshot, DesktopFappHost, DesktopFappInstallResult,
    DesktopFappLaunchSpec, PendingPermissionDiffGate, ProjectedAiTool,
    ProjectedContextInspectorSection, ProjectedNavRailApp, ProjectedSlashCommand,
    SlashCommandDispatchResult,
};
pub mod bot_dock_overlay;
#[cfg(target_os = "macos")]
pub mod macos_bot_dock_overlay;
pub mod wkwebview_automation;
pub use wkwebview_automation::WkPasskeyRefusedEvent;
#[cfg(target_os = "macos")]
pub mod macos_wkwebview;
#[cfg(not(target_os = "macos"))]
pub mod macos_wkwebview {
    //! Cross-platform stub surface mirroring macOS `WKWebView` Swipe Feed scene presentation APIs.

    use std::cell::Cell;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};

    use gpui::{Bounds, Pixels};

    /// Visual/lifecycle presentation mode for a pooled Swipe Feed scene `WKWebView` slot.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SceneSlotPresentation {
        Active,
        Prewarming,
        Parked,
    }

    /// Cross-platform mirror of `WkWebViewConfig` for non-macOS compilation and tests.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct WkWebViewConfig {
        pub profile_id: Option<String>,
        pub ephemeral: bool,
        pub inject_telegram_proxy: bool,
        pub enable_fabushi_host_bridge: bool,
        pub inject_observer_scripts: bool,
        pub require_isolated_data_store: bool,
        pub allowed_nav_origins: Vec<String>,
        pub enable_dom_recorder: bool,
        pub load_popups_in_same_tab: bool,
        pub allow_file_urls: bool,
        pub is_dark_mode: bool,
        pub downloads_dir: Option<PathBuf>,
        pub disable_navigation_gestures: bool,
        pub non_persistent_data_store: bool,
        pub disable_inactive_throttling: bool,
        pub is_scene_slot: bool,
        pub adopt_popups_in_workspace: bool,
    }

    impl WkWebViewConfig {
        pub fn scene_loopback_pooled() -> Self {
            Self {
                profile_id: Some("fabushi:scenes-loopback".to_string()),
                ephemeral: false,
                inject_telegram_proxy: false,
                enable_fabushi_host_bridge: false,
                inject_observer_scripts: false,
                require_isolated_data_store: false,
                allowed_nav_origins: Vec::new(),
                enable_dom_recorder: false,
                load_popups_in_same_tab: true,
                allow_file_urls: false,
                is_dark_mode: true,
                downloads_dir: None,
                disable_navigation_gestures: true,
                non_persistent_data_store: false,
                disable_inactive_throttling: true,
                is_scene_slot: true,
                adopt_popups_in_workspace: false,
            }
        }

        pub fn scene_slot_isolated(slot_idx: usize) -> Self {
            Self {
                profile_id: Some(format!("fabushi:scenes-slot-v2-{slot_idx}")),
                ephemeral: false,
                inject_telegram_proxy: false,
                enable_fabushi_host_bridge: false,
                inject_observer_scripts: false,
                require_isolated_data_store: false,
                allowed_nav_origins: Vec::new(),
                enable_dom_recorder: false,
                load_popups_in_same_tab: true,
                allow_file_urls: false,
                is_dark_mode: true,
                downloads_dir: None,
                disable_navigation_gestures: true,
                non_persistent_data_store: false,
                disable_inactive_throttling: true,
                is_scene_slot: true,
                adopt_popups_in_workspace: false,
            }
        }
    }

    /// Non-macOS no-op stub mirroring `EmbeddedWkWebView`'s scene presentation contract.
    pub struct EmbeddedWkWebView {
        is_scene_slot: bool,
        last_frame: Cell<Option<(f64, f64, f64, f64)>>,
        last_scene_presentation: Cell<Option<SceneSlotPresentation>>,
        media_suspended: AtomicBool,
    }

    impl EmbeddedWkWebView {
        pub fn new_stub(config: &WkWebViewConfig) -> Self {
            Self {
                is_scene_slot: config.is_scene_slot,
                last_frame: Cell::new(None),
                last_scene_presentation: Cell::new(None),
                media_suspended: AtomicBool::new(false),
            }
        }

        pub fn is_headless_or_offline_test_env() -> bool {
            true
        }

        pub fn is_scene_slot(&self) -> bool {
            self.is_scene_slot
        }

        pub fn scene_presentation(&self) -> Option<SceneSlotPresentation> {
            self.last_scene_presentation.get()
        }

        pub fn is_media_suspended(&self) -> bool {
            self.media_suspended.load(Ordering::Acquire)
        }

        pub fn set_scene_presentation(&self, presentation: SceneSlotPresentation) {
            if self.last_scene_presentation.get() == Some(presentation) {
                return;
            }
            self.last_scene_presentation.set(Some(presentation));
            if presentation == SceneSlotPresentation::Parked {
                self.force_set_media_suspended(true);
            }
        }

        pub fn sync_scene_bounds(
            &self,
            bounds: Bounds<Pixels>,
            presentation: SceneSlotPresentation,
        ) {
            let x = f64::from(f32::from(bounds.origin.x));
            let y = f64::from(f32::from(bounds.origin.y));
            let w = f64::from(f32::from(bounds.size.width));
            let h = f64::from(f32::from(bounds.size.height));
            if w < 2.0 || h < 2.0 {
                self.set_scene_presentation(SceneSlotPresentation::Parked);
                return;
            }
            let frame_changed = match self.last_frame.get() {
                Some((px, py, pw, ph)) => {
                    (px - x).abs() >= 0.5
                        || (py - y).abs() >= 0.5
                        || (pw - w).abs() >= 0.5
                        || (ph - h).abs() >= 0.5
                }
                None => true,
            };
            if frame_changed {
                self.last_frame.set(Some((x, y, w, h)));
            }
            self.set_scene_presentation(presentation);
        }

        pub fn force_set_media_suspended(&self, suspended: bool) {
            self.media_suspended.store(suspended, Ordering::Release);
        }

        pub fn load_url_cached(&mut self, _url: &str) -> bool {
            false
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use gpui::{point, px, size};

        #[test]
        fn non_macos_scene_slot_stub_tracks_presentation_and_media_suspension() {
            let cfg = WkWebViewConfig::scene_slot_isolated(2);
            assert!(!cfg.non_persistent_data_store);
            assert!(!cfg.ephemeral);
            assert!(cfg.disable_inactive_throttling);
            assert!(cfg.is_scene_slot);
            assert!(!cfg.require_isolated_data_store);
            assert!(!cfg.inject_telegram_proxy);
            assert!(cfg.disable_navigation_gestures);
            assert_eq!(cfg.profile_id.as_deref(), Some("fabushi:scenes-slot-v2-2"));

            let pooled = WkWebViewConfig::scene_loopback_pooled();
            assert!(!pooled.non_persistent_data_store);
            assert!(pooled.disable_inactive_throttling);
            assert!(pooled.is_scene_slot);

            let mut stub = EmbeddedWkWebView::new_stub(&cfg);
            assert!(stub.is_scene_slot());
            assert_eq!(stub.scene_presentation(), None);
            assert!(!stub.is_media_suspended());

            let bounds = Bounds::new(point(px(12.0), px(24.0)), size(px(960.0), px(640.0)));
            stub.sync_scene_bounds(bounds, SceneSlotPresentation::Prewarming);
            assert_eq!(
                stub.scene_presentation(),
                Some(SceneSlotPresentation::Prewarming)
            );
            assert!(!stub.is_media_suspended());

            stub.set_scene_presentation(SceneSlotPresentation::Parked);
            assert_eq!(stub.scene_presentation(), Some(SceneSlotPresentation::Parked));
            assert!(stub.is_media_suspended());

            stub.force_set_media_suspended(false);
            assert!(!stub.is_media_suspended());

            stub.sync_scene_bounds(bounds, SceneSlotPresentation::Active);
            assert_eq!(stub.scene_presentation(), Some(SceneSlotPresentation::Active));
            assert!(!stub.load_url_cached("http://127.0.0.1:9999/scene"));
        }
    }
}
pub use macos_wkwebview::SceneSlotPresentation;
#[cfg(target_os = "macos")]
pub use macos_wkwebview::{
    restore_gpui_first_responder, EmbeddedWkWebView, MacOsWkWebView, RecordedDomEvent,
    WkWebViewBackend, WkWebViewBgraSnapshot, WkWebViewConfig, WkWebViewEvent,
};
pub mod webview_chrome_render;
pub mod webview_inspector_render;
pub mod webview_widget_renderer;
pub mod inline_bot_confirm_prepared;
pub use inline_bot_confirm_prepared::InlineBotConfirmPrepared;
pub mod inline_bot_downloads;
pub use inline_bot_downloads::InlineBotDownloads;
pub mod inline_bot_layout_internal;
pub use inline_bot_layout_internal::InlineBotLayoutInternal;
pub mod inline_bot_layout_item;
pub use inline_bot_layout_item::InlineBotLayoutItem;
pub mod inline_bot_result;
pub use inline_bot_result::InlineBotResult;
pub mod inline_bot_send_data;
pub use inline_bot_send_data::InlineBotSendData;
pub mod inline_bot_storage;
pub use inline_bot_storage::InlineBotStorage;
pub mod inline_results_inner;
pub use inline_results_inner::InlineResultsInner;
pub mod inline_results_widget;
pub use inline_results_widget::InlineResultsWidget;
