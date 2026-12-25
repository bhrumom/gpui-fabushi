//! Kid-Friendly Simple Mode Desktop Shell Controller (`simple_welcome`)
//!
//! Wires `fabushi_ui_specs::simple_ux` directly into `gpui_telegram_desktop`:
//! - Defaults to `UxComplexityMode::Simple` with 4 unmistakable destinations
//!   (`Chat`, `AI Helper`, `Explore`, `Settings`) so children and first-time users
//!   can get started in seconds.
//! - One-click toggle to `UxComplexityMode::Pro` reveals every advanced workspace
//!   (Browser, MCP Tools, Remote Computers, Task Center, Orca IDE) with zero
//!   features removed.
//! - One-tap visual starter cards dispatch ready-to-send prompts directly to the
//!   AI Helper conversation without typing.
//! - Translates raw technical errors into calm, bilingual `FriendlyErrorNotice`
//!   banners with a single clear retry action.

use crate::views::shell::ActiveWorkspacePanel;
use fabushi_ui_specs::simple_ux::{
    FriendlyErrorNotice, MIN_KID_FRIENDLY_TARGET_PX, OneTapStarterCard, SimpleComposerSpec,
    SimplePrimaryTab, SimpleTabSpec, UxComplexityMode, composer_spec_for_mode,
    default_starter_cards, simple_primary_tabs, translate_friendly_error,
};

/// Result of tapping one of the 4 kid-friendly starter cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StarterCardDispatch {
    pub card_id: &'static str,
    pub target_panel: ActiveWorkspacePanel,
    pub prompt: &'static str,
}

/// Progressive-disclosure UI controller for the desktop shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleModeShellController {
    mode: UxComplexityMode,
    active_tab: SimplePrimaryTab,
    pending_error: Option<FriendlyErrorNotice>,
}

impl Default for SimpleModeShellController {
    fn default() -> Self {
        Self::new()
    }
}

impl SimpleModeShellController {
    /// Starts in `UxComplexityMode::Simple` on the `Chat` destination.
    pub const fn new() -> Self {
        Self {
            mode: UxComplexityMode::Simple,
            active_tab: SimplePrimaryTab::Chat,
            pending_error: None,
        }
    }

    pub const fn mode(&self) -> UxComplexityMode {
        self.mode
    }

    pub const fn is_simple_mode(&self) -> bool {
        matches!(self.mode, UxComplexityMode::Simple)
    }

    pub const fn active_tab(&self) -> SimplePrimaryTab {
        self.active_tab
    }

    /// Toggles between `Simple` (kid-friendly 4-tab layout) and `Pro` (full power-user layout).
    pub fn toggle_mode(&mut self) -> UxComplexityMode {
        self.mode = match self.mode {
            UxComplexityMode::Simple => UxComplexityMode::Pro,
            UxComplexityMode::Pro => UxComplexityMode::Simple,
        };
        self.mode
    }

    pub fn set_mode(&mut self, mode: UxComplexityMode) {
        self.mode = mode;
    }

    /// Returns the 4 crystal-clear primary navigation tabs for Simple mode.
    pub const fn primary_tabs(&self) -> [SimpleTabSpec; 4] {
        simple_primary_tabs()
    }

    /// Returns the active composer ergonomics spec for the current complexity mode.
    pub const fn composer_spec(&self) -> SimpleComposerSpec {
        composer_spec_for_mode(self.mode)
    }

    /// Returns the 4 one-tap visual starter cards shown on empty/welcome screens.
    pub const fn starter_cards(&self) -> [OneTapStarterCard; 4] {
        default_starter_cards()
    }

    /// Maps a Simple-mode tab click directly to the desktop `ActiveWorkspacePanel`.
    pub fn select_tab(&mut self, tab: SimplePrimaryTab) -> ActiveWorkspacePanel {
        self.active_tab = tab;
        match tab {
            SimplePrimaryTab::Chat => ActiveWorkspacePanel::Chats,
            SimplePrimaryTab::AiHelper => ActiveWorkspacePanel::OpenBot,
            SimplePrimaryTab::Explore => ActiveWorkspacePanel::Community,
            SimplePrimaryTab::Settings => ActiveWorkspacePanel::Settings,
        }
    }

    /// Dispatches a 1-tap starter card by ID, routing straight into `OpenBot` (AI Helper).
    pub fn trigger_starter_card(
        &mut self,
        card_id: &str,
        prefer_zh: bool,
    ) -> Option<StarterCardDispatch> {
        let card = self
            .starter_cards()
            .into_iter()
            .find(|c| c.id == card_id)?;
        let target_panel = self.select_tab(SimplePrimaryTab::AiHelper);
        Some(StarterCardDispatch {
            card_id: card.id,
            target_panel,
            prompt: if prefer_zh {
                card.prompt_zh
            } else {
                card.prompt_en
            },
        })
    }

    /// Translates a raw backend/network error into a calm, kid-readable notice.
    pub fn surface_raw_error(&mut self, raw_error: &str) -> FriendlyErrorNotice {
        let notice = translate_friendly_error(raw_error);
        self.pending_error = Some(notice);
        notice
    }

    pub const fn pending_error(&self) -> Option<FriendlyErrorNotice> {
        self.pending_error
    }

    pub fn dismiss_error(&mut self) {
        self.pending_error = None;
    }

    /// Minimum touch/click target size guaranteed in Simple mode.
    pub const fn min_target_px(&self) -> f32 {
        MIN_KID_FRIENDLY_TARGET_PX
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_shell_defaults_to_kid_friendly_mode_and_switches_cleanly_to_pro() {
        let mut ctrl = SimpleModeShellController::new();
        assert!(ctrl.is_simple_mode());
        assert_eq!(ctrl.primary_tabs().len(), 4);
        assert!(ctrl.composer_spec().min_height_px >= ctrl.min_target_px());
        assert!(!ctrl.composer_spec().show_raw_tool_toggles);

        assert_eq!(ctrl.select_tab(SimplePrimaryTab::Explore), ActiveWorkspacePanel::Community);
        assert_eq!(ctrl.select_tab(SimplePrimaryTab::Settings), ActiveWorkspacePanel::Settings);

        assert_eq!(ctrl.toggle_mode(), UxComplexityMode::Pro);
        assert!(!ctrl.is_simple_mode());
        assert!(ctrl.composer_spec().show_model_picker_inline);
    }

    #[test]
    fn starter_card_dispatch_and_friendly_error_banner_work_end_to_end() {
        let mut ctrl = SimpleModeShellController::new();
        let dispatch = ctrl
            .trigger_starter_card("starter_draw", true)
            .expect("starter_draw card should exist");
        assert_eq!(dispatch.target_panel, ActiveWorkspacePanel::OpenBot);
        assert!(dispatch.prompt.contains("小猫"));

        let err = ctrl.surface_raw_error("HTTP 429 rate limit exceeded");
        assert!(err.can_retry);
        assert!(ctrl.pending_error().is_some());
        ctrl.dismiss_error();
        assert!(ctrl.pending_error().is_none());
    }
}
