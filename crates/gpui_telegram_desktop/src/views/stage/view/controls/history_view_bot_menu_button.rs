//! Bot menu button with dynamic text size animation and custom emoji support.
//! Upstream reference: `tdesktop/Telegram/SourceFiles/history/view/controls/history_view_bot_menu_button.cpp`
//! Upstream header: `tdesktop/Telegram/SourceFiles/history/view/controls/history_view_bot_menu_button.h`

use gpui::prelude::FluentBuilder;
use gpui::*;
use crate::theme::TdesktopThemePalette;

/// Configurable Bot Menu Button mode (`setChatMenuButton`: `default` / `commands` / `web_app`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BotMenuButtonMode {
    #[default]
    Hidden,
    Commands,
    WebApp,
}

/// Authentic bot menu button model and GPUI component
pub struct HistoryViewBotMenuButtonViewControls {
    pub text: String,
    pub is_small: bool,
    pub is_inline_toolbar: bool,
    pub is_active: bool,
    pub mode: BotMenuButtonMode,
    pub width_px: f32,
    pub emoji_id: Option<u64>,
    pub bot_id: u64,
    pub bot_username: String,
    pub menu_url: String,
    pub accent_color: u32,
    pub pending_launch: Option<(u64, String, String, String)>,
    pub pending_toggle_commands: bool,
}

impl HistoryViewBotMenuButtonViewControls {
    pub fn new() -> Self {
        Self {
            text: "Menu".to_string(),
            is_small: false,
            is_inline_toolbar: false,
            is_active: false,
            mode: BotMenuButtonMode::Hidden,
            width_px: 80.0,
            emoji_id: None,
            bot_id: 0,
            bot_username: String::new(),
            menu_url: String::new(),
            accent_color: 0x2481cc,
            pending_launch: None,
            pending_toggle_commands: false,
        }
    }

    /// Refresh button text and small flag, recalculating animated width
    /// Upstream: `BotMenuButton::refresh` (`history_view_bot_menu_button.cpp:L70-85`)
    pub fn refresh(&mut self, text: impl Into<String>, small: bool) -> bool {
        let new_text = text.into();
        let changed = self.text != new_text || self.is_small != small;
        self.text = new_text;
        self.is_small = small;
        self.width_px = if small { 36.0 } else { 24.0 + (self.text.len() as f32 * 8.0).max(48.0) };
        changed
    }

    pub fn set_active(&mut self, active: bool) {
        self.is_active = active;
        if !active {
            self.mode = BotMenuButtonMode::Hidden;
        }
    }

    /// Binds this control to a concrete bot's WebApp menu entry (`[☰ 打开小程序 / Open App]`).
    pub fn set_bot_menu(
        &mut self,
        bot_id: u64,
        bot_username: impl Into<String>,
        text: impl Into<String>,
        menu_url: impl Into<String>,
    ) {
        self.bot_id = bot_id;
        self.bot_username = bot_username.into();
        self.menu_url = menu_url.into();
        self.is_active = !self.menu_url.trim().is_empty();
        self.mode = if self.is_active {
            BotMenuButtonMode::WebApp
        } else {
            BotMenuButtonMode::Hidden
        };
        self.pending_toggle_commands = false;
        let label = text.into();
        self.refresh(if label.trim().is_empty() { "Open App".to_string() } else { label }, false);
    }

    /// Binds this control to toggle the bot's slash-commands popup (`[☰ Menu / 菜单]`).
    pub fn set_commands_menu(
        &mut self,
        bot_id: u64,
        bot_username: impl Into<String>,
        text: impl Into<String>,
    ) {
        self.bot_id = bot_id;
        self.bot_username = bot_username.into();
        self.menu_url.clear();
        self.is_active = true;
        self.mode = BotMenuButtonMode::Commands;
        self.pending_launch = None;
        let label = text.into();
        self.refresh(if label.trim().is_empty() { "Menu".to_string() } else { label }, false);
    }

    pub fn clear_bot_menu(&mut self) {
        self.bot_id = 0;
        self.bot_username.clear();
        self.menu_url.clear();
        self.is_active = false;
        self.mode = BotMenuButtonMode::Hidden;
        self.pending_launch = None;
        self.pending_toggle_commands = false;
    }

    pub fn take_launch(&mut self) -> Option<(u64, String, String, String)> {
        self.pending_launch.take()
    }

    pub fn take_toggle_commands(&mut self) -> bool {
        std::mem::take(&mut self.pending_toggle_commands)
    }
}

impl Default for HistoryViewBotMenuButtonViewControls {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for HistoryViewBotMenuButtonViewControls {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_small = self.is_small;
        let is_inline = self.is_inline_toolbar;
        let text = self.text.clone();
        let accent = if self.accent_color != 0 { self.accent_color } else { 0x0A84FF };
        let soft_bg = TdesktopThemePalette::rgba_with_alpha(accent, 0.14);
        let soft_hover = TdesktopThemePalette::rgba_with_alpha(accent, 0.22);
        let soft_border = TdesktopThemePalette::rgba_with_alpha(accent, 0.24);
        let bid = self.bot_id;
        let buser = self.bot_username.clone();
        let btitle = self.text.clone();
        let burl = self.menu_url.clone();
        let mode = self.mode;

        let mut inner = div()
            .flex()
            .items_center()
            .min_w(px(0.0))
            .gap(px(if is_inline { 3.5 } else { 4.0 }))
            .child("☰");

        if !is_small {
            inner = inner.child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .child(text),
            );
        }

        let btn_h = if is_inline { 26.0 } else { 36.0 };
        let btn_max_w = if is_inline { 112.0 } else { 180.0 };
        let btn_px = if is_inline { 8.5 } else { 12.0 };
        let btn_font = if is_inline { 11.5 } else { 12.0 };

        div()
            .id("composer-bot-menu-btn")
            .cursor_pointer()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .h(px(btn_h))
            .when(is_small, |d| d.w(px(btn_h)).px(px(0.0)))
            .when(!is_small, |d| d.max_w(px(btn_max_w)).px(px(btn_px)))
            .rounded_full()
            .bg(soft_bg)
            .border_1()
            .border_color(soft_border)
            .text_size(px(btn_font))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(accent))
            .hover(move |s| s.bg(soft_hover))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _ev, _w, cx| {
                cx.stop_propagation();
                if mode == BotMenuButtonMode::Commands {
                    this.pending_toggle_commands = true;
                    cx.notify();
                } else if !burl.trim().is_empty() || !buser.trim().is_empty() {
                    this.pending_launch = Some((bid, buser.clone(), btitle.clone(), burl.clone()));
                    cx.notify();
                }
            }))
            .child(inner)
    }
}
