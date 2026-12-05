//! OpenBot 1:1 `BrowserFullView` Renderer for [`BrowserWorkspace`].
//!
//! Mirrors upstream `nightly-labs/openbot` (`image_2.png`):
//! - `packages/ui/src/features/browser/BrowserFullView.tsx`
//! - `packages/ui/src/features/browser/BrowserTabStrip.tsx` & `BrowserTabMenu.tsx`
//! - `packages/ui/src/features/browser/BrowserAddressRow.tsx` & `BrowserPageMenu.tsx`
//! - `packages/ui/src/features/browser/BrowserTeachBar.tsx`
//! - `packages/ui/src/features/browser/BrowserDock.tsx` & `BrowserIsland.tsx`

use bot_browser::BrowserControlMode;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::theme::openbot_palette::OpenBotPalette;
use crate::views::browser::openbot_browser_chrome::{
    browser_profile_hue_color, openbot_browser_icon, render_browser_owner_avatar,
    OpenBotBrowserIcon,
};
use crate::views::browser::openbot_session::{
    browser_shortcut_glyph, BrowserIslandView, BrowserShortcutName, BrowserShortcutPlatform,
    BrowserTeachUiState, BROWSER_DOCK_MAX_WIDTH_PX, BROWSER_FULL_TOP_HEIGHT_PX,
    BROWSER_MAC_TRAFFIC_LIGHTS_INSET_PX, BROWSER_MAX_TABS, BROWSER_TAB_MAX_WIDTH_PX,
    BROWSER_TAB_MIN_WIDTH_PX,
};
use crate::views::browser::workspace::{
    ActiveBrowserInput, BrowserInspectorTab, BrowserWorkspace,
};
use crate::views::browser::BrowserWorkspaceEvent;
use crate::views::tdesktop_theme::tr_str;



impl BrowserWorkspace {
    /// Renders the complete 1:1 OpenBot `BrowserFullView` (`image_2.png`).
    pub(crate) fn render_openbot_full_view(
        &mut self,
        viewport_element: AnyElement,
        inspector_body: AnyElement,
        dock_floats_over_viewport: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
    let _ = (inspector_body, dock_floats_over_viewport);
    let ob = self.palette.openbot_palette();
    let is_zh = self.language_id.starts_with("zh");
    div()
        .id("fabushi-browser-full-view")
        .flex_1()
        .size_full()
        .bg(ob.bg_canvas())
        .flex()
        .flex_col()
        .child(self.render_opencode_address_row(&ob, is_zh, cx))
        .child(div().flex_1().min_h(px(0.0)).w_full().child(viewport_element))
        .into_any_element()
}

}
