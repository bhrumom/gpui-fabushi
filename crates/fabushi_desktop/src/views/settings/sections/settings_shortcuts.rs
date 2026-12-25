use fabushi_remote_engine::{PointPermissionStatus, probe_point_permissions};
use fabushi_ui_specs::point_and_chat::HotkeySpec;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::platform::global_hotkey::GlobalHotkeyStatus;
use crate::theme::assets::IconName;
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::settings::settings_theme_ui::{
    settings_action_row_desc, settings_container, settings_group_card, settings_section_block,
    settings_toggle_row,
};

/// Action emitted by the **Point and Chat (指向提问)** section in Settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PointAndChatSettingsEvent {
    SetEnabled(bool),
    SetHotkey(String),
    SetIncludeSurroundingContext(bool),
    SetEnableLocalOcr(bool),
    SetCapturePaddingPx(u32),
    SetMaxLongEdgePx(u32),
    SetPinPopoverByDefault(bool),
    OpenPermissionSettings { screen_recording: bool },
    RefreshPermissions,
    TriggerNow,
    CopyWaylandCliCommand,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutEntry {
    pub command_id: String,
    pub description: String,
    pub key_sequence: String,
}

/// Platform-appropriate preset choices for the Point and Chat global hotkey picker.
pub fn point_and_chat_hotkey_presets(os: &str) -> &'static [(&'static str, &'static str, &'static str)] {
    if os.trim().eq_ignore_ascii_case("macos") {
        &[
            ("Alt+Space", "⌥Space", "推荐 / Recommended"),
            ("Alt+Shift+Space", "⌥⇧Space", "无冲突备选 / Alt"),
            ("Meta+Shift+.", "⌘⇧.", "单手组合 / Compact"),
            ("Ctrl+Alt+Space", "⌃⌥Space", "控制键 / Control"),
        ]
    } else {
        &[
            ("Alt+Shift+Space", "Alt+Shift+Space", "推荐 / Recommended"),
            ("Ctrl+Alt+Space", "Ctrl+Alt+Space", "备选 / Alternative"),
            ("Alt+Space", "Alt+Space", "经典 / Classic"),
            ("Ctrl+Shift+.", "Ctrl+Shift+.", "单手组合 / Compact"),
        ]
    }
}

pub struct SettingsShortcutsSections {
    pub shortcuts: Vec<ShortcutEntry>,
    pub shortcuts_enabled: bool,
    pub search_query: String,
    pub is_visible: bool,
    pub pending_sync: bool,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub selected_filter: Option<&'static str>,
    pub point_and_chat_enabled: bool,
    pub point_and_chat_hotkey: String,
    pub point_and_chat_include_context_image: bool,
    pub point_and_chat_enable_local_ocr: bool,
    pub point_and_chat_capture_padding_px: u32,
    pub point_and_chat_max_long_edge_px: u32,
    pub point_and_chat_pin_popover_by_default: bool,
    pub recording_point_and_chat_hotkey: bool,
    pub recording_hotkey_feedback: Option<String>,
    pub point_and_chat_hotkey_status: GlobalHotkeyStatus,
    pub point_and_chat_permissions: PointPermissionStatus,
    pub pending_point_and_chat_events: Vec<PointAndChatSettingsEvent>,
}

impl SettingsShortcutsSections {
    pub fn new() -> Self {
        let default_status = GlobalHotkeyStatus::default();
        let default_hotkey = default_status.active_spec.clone();
        let default_label = default_status.display_label.clone();
        Self {
            shortcuts: vec![
                ShortcutEntry { command_id: "point_and_chat".into(), description: "Point and Chat (Screen Ask)".into(), key_sequence: default_label },
                ShortcutEntry { command_id: "chat_first".into(), description: "Jump to First Chat".into(), key_sequence: "Cmd+1 / Ctrl+1".into() },
                ShortcutEntry { command_id: "chat_last".into(), description: "Jump to Last Chat".into(), key_sequence: "Cmd+9 / Ctrl+9".into() },
                ShortcutEntry { command_id: "search".into(), description: "Search Messages".into(), key_sequence: "Cmd+F / Ctrl+F".into() },
                ShortcutEntry { command_id: "lock".into(), description: "Lock App".into(), key_sequence: "Cmd+Shift+L".into() },
                ShortcutEntry { command_id: "settings".into(), description: "Open Settings".into(), key_sequence: "Cmd+, / Ctrl+,".into() },
                ShortcutEntry { command_id: "close".into(), description: "Close Modal / Exit Select".into(), key_sequence: "Esc".into() },
            ],
            shortcuts_enabled: true,
            search_query: String::new(),
            is_visible: false,
            pending_sync: false,
            palette: TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3390ec, 14, 12),
            language_id: "en".into(),
            selected_filter: None,
            point_and_chat_enabled: true,
            point_and_chat_hotkey: default_hotkey,
            point_and_chat_include_context_image: true,
            point_and_chat_enable_local_ocr: true,
            point_and_chat_capture_padding_px: 12,
            point_and_chat_max_long_edge_px: 1568,
            point_and_chat_pin_popover_by_default: false,
            recording_point_and_chat_hotkey: false,
            recording_hotkey_feedback: None,
            point_and_chat_hotkey_status: default_status,
            point_and_chat_permissions: probe_point_permissions(),
            pending_point_and_chat_events: Vec::new(),
        }
    }

    pub fn new_live(palette: TdesktopThemePalette, language_id: &str) -> Self {
        let mut s = Self::new();
        s.palette = palette;
        s.language_id = language_id.into();
        s.is_visible = true;
        s
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) { self.palette = palette; }
    pub fn set_language(&mut self, language_id: impl Into<String>) { self.language_id = language_id.into(); }
    pub fn toggle_visibility(&mut self) { self.is_visible = !self.is_visible; }
    pub fn toggle_shortcuts_enabled(&mut self) { self.shortcuts_enabled = !self.shortcuts_enabled; self.pending_sync = true; }
    pub fn lng_shortcuts_minimize(&self) -> &'static str { "Minimize Window" }
    pub fn lng_shortcuts_chat_last(&self) -> &'static str { "Jump to Last Chat" }
    pub fn lng_shortcuts_lock(&self) -> &'static str { "Lock App" }
    pub fn lng_shortcuts_chat_first(&self) -> &'static str { "Jump to First Chat" }
    pub fn lng_shortcuts_close(&self) -> &'static str { "Close Window" }
    pub fn lng_shortcuts_search(&self) -> &'static str { "Search" }

    /// Synchronizes live global hotkey registration status and OS privacy permissions into this view.
    pub fn sync_point_and_chat_status(
        &mut self,
        status: GlobalHotkeyStatus,
        permissions: PointPermissionStatus,
    ) {
        if let Some(entry) = self
            .shortcuts
            .iter_mut()
            .find(|s| s.command_id == "point_and_chat")
        {
            entry.key_sequence = status.display_label.clone();
        }
        self.point_and_chat_hotkey_status = status;
        self.point_and_chat_permissions = permissions;
    }

    /// Drains queued Point and Chat settings mutations for `SettingsRouter` / `AppShell`.
    pub fn drain_point_and_chat_events(&mut self) -> Vec<PointAndChatSettingsEvent> {
        std::mem::take(&mut self.pending_point_and_chat_events)
    }

    /// Cancels interactive custom shortcut recording if currently active.
    pub fn cancel_hotkey_recording(&mut self) {
        self.recording_point_and_chat_hotkey = false;
        self.recording_hotkey_feedback = None;
    }

    /// Captures a live keyboard shortcut while custom hotkey recording is active.
    /// Returns `true` when the keystroke was consumed.
    pub fn handle_hotkey_recording_keydown(&mut self, key: &str, mods: Modifiers) -> bool {
        if !self.recording_point_and_chat_hotkey {
            return false;
        }
        let lower = key.trim().to_ascii_lowercase();
        if lower.is_empty()
            || matches!(
                lower.as_str(),
                "shift"
                    | "control"
                    | "ctrl"
                    | "alt"
                    | "option"
                    | "meta"
                    | "platform"
                    | "command"
                    | "cmd"
                    | "super"
                    | "win"
                    | "windows"
                    | "capslock"
                    | "fn"
            )
        {
            return true;
        }

        if lower == "escape" || lower == "esc" {
            self.cancel_hotkey_recording();
            return true;
        }

        let is_zh = self.language_id.starts_with("zh");
        let has_modifier = mods.control || mods.alt || mods.shift || mods.platform;
        if !has_modifier {
            self.recording_hotkey_feedback = Some(
                if is_zh {
                    "请同时按下至少一个修饰键（Ctrl / Alt / Option / Shift / Cmd），或按 Esc 取消。"
                } else {
                    "Combine with at least one modifier (Ctrl / Alt / Shift / Cmd), or press Esc to cancel."
                }
                .to_string(),
            );
            return true;
        }

        let mut tokens: Vec<&str> = Vec::with_capacity(5);
        if mods.control {
            tokens.push("Ctrl");
        }
        if mods.alt {
            tokens.push("Alt");
        }
        if mods.shift {
            tokens.push("Shift");
        }
        if mods.platform {
            tokens.push("Meta");
        }
        let primary_token = match lower.as_str() {
            " " | "space" | "spacebar" => "Space",
            _ => key.trim(),
        };
        tokens.push(primary_token);
        let candidate = tokens.join("+");

        match HotkeySpec::parse(&candidate) {
            Ok(spec) => {
                let canonical = spec.to_config_string();
                self.point_and_chat_hotkey = canonical.clone();
                self.recording_point_and_chat_hotkey = false;
                self.recording_hotkey_feedback = None;
                self.pending_point_and_chat_events
                    .push(PointAndChatSettingsEvent::SetHotkey(canonical));
            }
            Err(_) => {
                self.recording_hotkey_feedback = Some(if is_zh {
                    format!(
                        "暂不支持将 “{key}” 设为全局快捷键，请改用字母、数字、空格、F1-F12 或常用标点。"
                    )
                } else {
                    format!(
                        "Key \"{key}\" is not supported for global shortcuts. Try A-Z, 0-9, Space, F1-F12, or punctuation."
                    )
                });
            }
        }
        true
    }

    fn toggle_point_and_chat_enabled(&mut self) {
        self.point_and_chat_enabled = !self.point_and_chat_enabled;
        self.pending_point_and_chat_events
            .push(PointAndChatSettingsEvent::SetEnabled(
                self.point_and_chat_enabled,
            ));
    }

    fn toggle_point_and_chat_context_image(&mut self) {
        self.point_and_chat_include_context_image = !self.point_and_chat_include_context_image;
        self.pending_point_and_chat_events
            .push(PointAndChatSettingsEvent::SetIncludeSurroundingContext(
                self.point_and_chat_include_context_image,
            ));
    }

    fn toggle_point_and_chat_local_ocr(&mut self) {
        self.point_and_chat_enable_local_ocr = !self.point_and_chat_enable_local_ocr;
        self.pending_point_and_chat_events
            .push(PointAndChatSettingsEvent::SetEnableLocalOcr(
                self.point_and_chat_enable_local_ocr,
            ));
    }

    fn toggle_point_and_chat_pin_default(&mut self) {
        self.point_and_chat_pin_popover_by_default = !self.point_and_chat_pin_popover_by_default;
        self.pending_point_and_chat_events
            .push(PointAndChatSettingsEvent::SetPinPopoverByDefault(
                self.point_and_chat_pin_popover_by_default,
            ));
    }

    fn localized_description<'a>(sc: &'a ShortcutEntry, lang: &str) -> &'a str {
        if !lang.starts_with("zh") {
            return &sc.description;
        }
        match sc.command_id.as_str() {
            "point_and_chat" => "指向提问 (全局屏幕框选提问)",
            "chat_first" => "跳转到第一个对话",
            "chat_last" => "跳转到最后一个对话",
            "search" => "搜索消息",
            "lock" => "立即锁定应用",
            "settings" => "打开设置弹窗",
            "minimize" => "最小化窗口",
            "close" => "关闭弹窗 / 退出多选",
            _ => &sc.description,
        }
    }

    fn render_macos_permission_row(
        &self,
        id: &'static str,
        label: &str,
        granted: bool,
        missing_label: &str,
        missing_is_warn: bool,
        screen_recording: bool,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let hover_ctrl = ob.bg_control_hover();
        let (badge_bg, badge_fg): (Rgba, Rgba) = if granted {
            (TdesktopThemePalette::rgba_with_alpha(pal.success, 0.16), rgb(pal.success))
        } else if missing_is_warn {
            (rgba(0xF59E0B22), rgb(0xF59E0B))
        } else {
            (rgba(0x0A84FF1C), rgb(pal.accent))
        };
        div()
            .w_full().flex().items_center().justify_between().gap(px(8.0))
            .child(
                div().flex().items_center().gap(px(8.0))
                    .child(div().text_size(px(12.5)).text_color(ob.text_secondary()).child(label.to_string()))
                    .child(
                        div().px(px(7.0)).py(px(1.5)).rounded(px(5.0)).bg(badge_bg)
                            .text_size(px(10.5)).font_weight(FontWeight::MEDIUM).text_color(badge_fg)
                            .child(if granted { tr_str(lang, "已授权", "Granted") } else { missing_label }.to_string()),
                    ),
            )
            .child(
                div()
                    .id(id).cursor_pointer().px(px(9.0)).py(px(4.0)).rounded(px(6.0))
                    .bg(ob.bg_control()).border_1().border_color(ob.border_hairline())
                    .hover(move |s| s.bg(hover_ctrl))
                    .text_size(px(11.5)).text_color(ob.text_primary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.pending_point_and_chat_events.push(
                                PointAndChatSettingsEvent::OpenPermissionSettings { screen_recording },
                            );
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "打开系统设置", "Open System Settings")),
            )
            .into_any_element()
    }

    fn render_point_and_chat_section(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let is_zh = lang.starts_with("zh");
        let is_macos = cfg!(target_os = "macos");
        let is_linux = cfg!(target_os = "linux");
        let hover_ctrl = ob.bg_control_hover();

        let parsed_spec = HotkeySpec::parse(&self.point_and_chat_hotkey).ok();
        let conflict_warning = parsed_spec.as_ref().and_then(|s| s.conflict_warning(std::env::consts::OS));
        let active_badge = if !self.point_and_chat_hotkey_status.display_label.trim().is_empty() {
            self.point_and_chat_hotkey_status.display_label.clone()
        } else if let Some(ref spec) = parsed_spec {
            spec.display_label(is_macos)
        } else {
            self.point_and_chat_hotkey.clone()
        };

        let (status_text, status_bg, status_fg): (&str, Rgba, Rgba) = if !self.point_and_chat_enabled {
            (tr_str(lang, "已关闭", "Disabled"), ob.bg_control(), ob.text_muted())
        } else if self.point_and_chat_hotkey_status.registered {
            (tr_str(lang, "全局热键已生效", "Hotkey Active"), TdesktopThemePalette::rgba_with_alpha(pal.success, 0.16), rgb(pal.success))
        } else {
            (tr_str(lang, "未注册", "Not Registered"), rgba(0xF59E0B22), rgb(0xF59E0B))
        };

        let presets = point_and_chat_hotkey_presets(std::env::consts::OS);
        let current_canonical = parsed_spec
            .as_ref()
            .map(|s| s.to_config_string())
            .unwrap_or_else(|| self.point_and_chat_hotkey.trim().to_string());
        let recording = self.recording_point_and_chat_hotkey;

        let record_btn = div()
            .id("pt-settings-hotkey-record")
            .cursor_pointer()
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(7.0))
            .bg(if recording {
                TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.18)
            } else {
                ob.bg_control()
            })
            .border_1()
            .border_color(if recording {
                rgb(pal.accent)
            } else {
                ob.border_hairline()
            })
            .when(!recording, |el| el.hover(move |s| s.bg(hover_ctrl)))
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if recording {
                rgb(pal.accent)
            } else {
                ob.text_primary()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.recording_point_and_chat_hotkey = !this.recording_point_and_chat_hotkey;
                    this.recording_hotkey_feedback = None;
                    cx.notify();
                }),
            )
            .child(if recording {
                tr_str(lang, "请按下组合键… (Esc 取消)", "Press shortcut… (Esc to cancel)")
            } else {
                tr_str(lang, "录制自定义快捷键", "Record custom shortcut")
            });

        let preset_pills = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .children(presets.iter().map(|&(spec_str, badge, _hint)| {
                let selected = !recording && current_canonical.eq_ignore_ascii_case(spec_str);
                let spec_owned = spec_str.to_string();
                div()
                    .id(SharedString::from(format!("pt-settings-hotkey-{spec_str}")))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(7.0))
                    .bg(if selected { ob.surface_light() } else { ob.bg_control() })
                    .border_1()
                    .border_color(if selected { ob.surface_light() } else { ob.border_hairline() })
                    .when(!selected, |el| el.hover(move |s| s.bg(hover_ctrl)))
                    .text_size(px(12.0))
                    .font_family("monospace")
                    .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                    .text_color(if selected { ob.text_on_light() } else { ob.text_primary() })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.cancel_hotkey_recording();
                            this.point_and_chat_hotkey = spec_owned.clone();
                            this.pending_point_and_chat_events
                                .push(PointAndChatSettingsEvent::SetHotkey(spec_owned.clone()));
                            cx.notify();
                        }),
                    )
                    .child(badge)
            }))
            .child(record_btn);

        let hint_or_error = self
            .recording_hotkey_feedback
            .clone()
            .or_else(|| self.point_and_chat_hotkey_status.error_or_hint.clone())
            .or_else(|| conflict_warning.map(str::to_string));

        let hotkey_picker_row = div()
            .w_full().px(px(16.0)).py(px(12.0)).flex().flex_col().gap(px(8.0))
            .child(
                div().w_full().flex().items_center().justify_between().gap(px(8.0))
                    .child(
                        div().flex().flex_col().gap(px(2.0))
                            .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(ob.text_primary()).child(tr_str(lang, "全局唤醒快捷键", "Global Shortcut")))
                            .child(div().text_size(px(12.0)).text_color(ob.text_muted()).child(tr_str(lang, "无需主界面按钮，在任意应用前台按下此快捷键即可直接指向屏幕提问。", "No main-window clutter — press this shortcut from any app to point and ask."))),
                    )
                    .child(
                        div().flex_shrink_0().flex().items_center().gap(px(6.0))
                            .child(div().px(px(8.0)).py(px(2.5)).rounded(px(6.0)).bg(status_bg).text_size(px(11.0)).font_weight(FontWeight::MEDIUM).text_color(status_fg).child(status_text))
                            .child(div().px(px(8.0)).py(px(2.5)).rounded(px(6.0)).bg(ob.bg_control()).border_1().border_color(ob.border_hairline()).text_size(px(11.5)).font_family("monospace").text_color(ob.text_primary()).child(active_badge.clone())),
                    ),
            )
            .child(preset_pills)
            .when_some(hint_or_error, |col, msg| {
                let is_conflict = self.recording_hotkey_feedback.is_some()
                    || conflict_warning.is_some()
                    || (!self.point_and_chat_hotkey_status.registered && self.point_and_chat_enabled);
                col.child(
                    div()
                        .w_full().px(px(10.0)).py(px(7.0)).rounded(px(8.0))
                        .bg(if is_conflict { rgba(0xF59E0B1A) } else { ob.bg_control() })
                        .border_1().border_color(if is_conflict { rgba(0xF59E0B55) } else { ob.border_hairline() })
                        .text_size(px(11.5)).text_color(ob.text_secondary()).child(msg),
                )
            })
            .into_any_element();

        // Capture padding segmented selector (0px / 12px / 24px)
        let padding_options: &[(u32, &str, &str)] = &[
            (0, "紧贴 (0px)", "Tight (0px)"),
            (12, "标准 (12px)", "Standard (12px)"),
            (24, "宽松 (24px)", "Wide (24px)"),
        ];
        let padding_row = div()
            .w_full()
            .px(px(16.0))
            .py(px(11.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(tr_str(lang, "截取边缘留白", "Capture Edge Padding")),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .child(tr_str(
                                lang,
                                "在悬停或框选区域四周自动扩展的像素边距，避免裁掉控件边框。",
                                "Logical pixel margin added around pointed targets so borders are not clipped.",
                            )),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .p(px(2.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .children(padding_options.iter().map(|&(val, zh, en)| {
                        let selected = self.point_and_chat_capture_padding_px == val;
                        div()
                            .id(SharedString::from(format!("pt-settings-pad-{val}")))
                            .cursor_pointer()
                            .h(px(26.0))
                            .px(px(9.0))
                            .rounded(px(6.0))
                            .when(selected, |el| el.bg(ob.surface_light()))
                            .when(!selected, |el| el.hover(move |s| s.bg(hover_ctrl)))
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(if selected { ob.text_on_light() } else { ob.text_secondary() })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.point_and_chat_capture_padding_px = val;
                                    this.pending_point_and_chat_events
                                        .push(PointAndChatSettingsEvent::SetCapturePaddingPx(val));
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, zh, en))
                    })),
            )
            .into_any_element();

        // Max screenshot long-edge resolution selector (1024px / 1568px / 2048px)
        let res_options: &[(u32, &str, &str)] = &[
            (1024, "省流 (1024px)", "Fast (1024px)"),
            (1568, "均衡 (1568px)", "Balanced (1568px)"),
            (2048, "高清 (2048px)", "Hi-Res (2048px)"),
        ];
        let resolution_row = div()
            .w_full()
            .px(px(16.0))
            .py(px(11.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(tr_str(lang, "截图最大分辨率", "Max Screenshot Resolution")),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .child(tr_str(
                                lang,
                                "限制发送给模型的截图最长边像素；高清更利于识别小字号代码与表格。",
                                "Caps the screenshot long edge sent to the model; higher preserves fine text.",
                            )),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .p(px(2.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .children(res_options.iter().map(|&(val, zh, en)| {
                        let selected = self.point_and_chat_max_long_edge_px == val;
                        div()
                            .id(SharedString::from(format!("pt-settings-res-{val}")))
                            .cursor_pointer()
                            .h(px(26.0))
                            .px(px(9.0))
                            .rounded(px(6.0))
                            .when(selected, |el| el.bg(ob.surface_light()))
                            .when(!selected, |el| el.hover(move |s| s.bg(hover_ctrl)))
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(if selected { ob.text_on_light() } else { ob.text_secondary() })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.point_and_chat_max_long_edge_px = val;
                                    this.pending_point_and_chat_events
                                        .push(PointAndChatSettingsEvent::SetMaxLongEdgePx(val));
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, zh, en))
                    })),
            )
            .into_any_element();

        let mut rows: Vec<AnyElement> = vec![
            settings_toggle_row(
                IconName::ScreenShare,
                tr_str(lang, "启用指向提问", "Enable Point and Chat"),
                Some(tr_str(lang, "启用后可通过下方全局快捷键在任意应用前台直接指向屏幕并向 Fabushi Bot 提问。", "When enabled, trigger Point and Chat from any app using your global shortcut below.")),
                self.point_and_chat_enabled,
                pal,
                Self::toggle_point_and_chat_enabled,
                cx,
            ),
            hotkey_picker_row,
            settings_toggle_row(
                IconName::ComputerDesktop,
                tr_str(lang, "附带周围窗口上下文", "Include surrounding window context"),
                Some(tr_str(lang, "当选中区域较小时，额外附带缩小后的窗口上下文截图，帮助 Bot 识别表头与上下文。", "When selecting a compact item, attach a downscaled enclosing window crop for surrounding context.")),
                self.point_and_chat_include_context_image,
                pal,
                Self::toggle_point_and_chat_context_image,
                cx,
            ),
            settings_toggle_row(
                IconName::Search,
                tr_str(lang, "启用本地文字识别 (OCR)", "Enable local text recognition (OCR)"),
                Some(tr_str(lang, "截取屏幕后在本机提取文字作为辅助上下文，显著提升小字、报错与表格识别准确度。", "Extract on-device text from the captured region to boost accuracy on code, errors, and tables.")),
                self.point_and_chat_enable_local_ocr,
                pal,
                Self::toggle_point_and_chat_local_ocr,
                cx,
            ),
            padding_row,
            resolution_row,
            settings_toggle_row(
                IconName::Pin,
                tr_str(lang, "默认置顶提问浮窗", "Pin floating popover by default"),
                Some(tr_str(lang, "新发起指向提问时默认保持浮窗置顶，切换其他窗口时不自动收起。", "Keep new Point and Chat popovers pinned on top while you interact with other windows.")),
                self.point_and_chat_pin_popover_by_default,
                pal,
                Self::toggle_point_and_chat_pin_default,
                cx,
            ),
            settings_action_row_desc(
                Some(IconName::HubSparkles),
                tr_str(lang, "测试指向提问", "Test Point and Chat"),
                Some(tr_str(lang, "立即测试当前参数与悬停/框选效果；平时请直接使用全局快捷键呼出。", "Try your current parameters right now; during daily work just press the global shortcut.")),
                &active_badge,
                pal,
                false,
                |this| this.pending_point_and_chat_events.push(PointAndChatSettingsEvent::TriggerNow),
                cx,
            ),
        ];

        if is_macos {
            let perms = self.point_and_chat_permissions;
            let sr_row = self.render_macos_permission_row(
                "pt-settings-open-sr-btn",
                tr_str(lang, "屏幕录制 (必需)", "Screen Recording (Required)"),
                perms.screen_recording_granted,
                tr_str(lang, "未授权", "Missing"),
                true,
                true,
                pal,
                lang,
                cx,
            );
            let ax_row = self.render_macos_permission_row(
                "pt-settings-open-ax-btn",
                tr_str(lang, "辅助功能 (悬停识别控件)", "Accessibility (Smart Element Hover)"),
                perms.accessibility_granted,
                tr_str(lang, "未授权 · 框选可用", "Optional · Drag Works"),
                false,
                false,
                pal,
                lang,
                cx,
            );
            rows.push(
                div()
                    .w_full().px(px(16.0)).py(px(12.0)).flex().flex_col().gap(px(8.0))
                    .child(
                        div().w_full().flex().items_center().justify_between().gap(px(8.0))
                            .child(div().text_size(px(13.0)).font_weight(FontWeight::MEDIUM).text_color(ob.text_primary()).child(tr_str(lang, "macOS 系统权限状态", "macOS System Permissions")))
                            .child(
                                div()
                                    .id("pt-settings-refresh-perms").cursor_pointer().px(px(8.0)).py(px(3.0)).rounded(px(6.0))
                                    .bg(ob.bg_control()).border_1().border_color(ob.border_hairline())
                                    .hover(move |s| s.bg(hover_ctrl)).text_size(px(11.0)).text_color(ob.text_primary())
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        this.point_and_chat_permissions = probe_point_permissions();
                                        this.pending_point_and_chat_events.push(PointAndChatSettingsEvent::RefreshPermissions);
                                        cx.notify();
                                    }))
                                    .child(tr_str(lang, "重新检测", "Re-check")),
                            ),
                    )
                    .child(sr_row)
                    .child(ax_row)
                    .into_any_element(),
            );
        }

        let cli_subtitle = if is_linux {
            if is_zh {
                "在 Linux Wayland 桌面环境中，可将系统自定义快捷键绑定至 `fabushi point-and-chat`（支持 `--bot <BOT_ID>`）。"
            } else {
                "On Linux Wayland, bind your compositor shortcut to `fabushi point-and-chat` (supports optional `--bot <BOT_ID>`)."
            }
        } else if is_zh {
            "也可通过命令行或自动化工具运行 `fabushi point-and-chat` 唤醒指向提问。"
        } else {
            "You can also trigger Point and Chat from CLI or automation via `fabushi point-and-chat`."
        };
        rows.push(settings_action_row_desc(
            Some(IconName::Copy),
            tr_str(
                lang,
                if is_linux { "Wayland / CLI 快捷键命令" } else { "CLI 触发命令" },
                if is_linux { "Linux Wayland / CLI Shortcut Command" } else { "CLI Trigger Command" },
            ),
            Some(cli_subtitle),
            "fabushi point-and-chat",
            pal,
            false,
            |this| this.pending_point_and_chat_events.push(PointAndChatSettingsEvent::CopyWaylandCliCommand),
            cx,
        ));

        settings_section_block(
            tr_str(lang, "指向提问 (Point and Chat)", "Point and Chat"),
            Some(tr_str(
                lang,
                "在此集中配置快捷键、OCR、截图留白、清晰度与浮窗置顶参数；日常使用时直接按下全局快捷键即可。",
                "Configure shortcut, OCR, capture margin, resolution, and default pinning here; invoke anytime via the global shortcut.",
            )),
            pal,
            settings_group_card(pal, rows),
        )
    }
}

impl Default for SettingsShortcutsSections {
    fn default() -> Self { Self::new() }
}

impl Render for SettingsShortcutsSections {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let hover_ctrl = ob.bg_control_hover();
        let q = self.search_query.to_lowercase();
        let shortcuts: Vec<ShortcutEntry> = self.shortcuts.iter()
            .filter(|s| {
                q.is_empty()
                    || s.command_id.to_lowercase().contains(&q)
                    || s.description.to_lowercase().contains(&q)
                    || s.key_sequence.to_lowercase().contains(&q)
            })
            .cloned()
            .collect();

        let filters = [
            ("", tr_str(&lang, "全部", "All"), "All"),
            ("chat", tr_str(&lang, "对话跳转", "Chats"), "Chats"),
            ("cmd", tr_str(&lang, "组合键", "Cmd/Ctrl"), "Ctrl"),
        ];

        let filter_bar = div()
            .p(px(2.0))
            .rounded(px(8.0))
            .bg(ob.bg_control())
            .border_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .gap(px(2.0))
            .children(filters.into_iter().map(|(flt, label, tag)| {
                let active = self.search_query == flt;
                div()
                    .cursor_pointer()
                    .h(px(26.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .when(active, |el| el.bg(ob.surface_light()))
                    .when(!active, |el| el.hover(move |s| s.bg(hover_ctrl)))
                    .flex()
                    .items_center()
                    .text_size(px(12.0))
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { ob.text_on_light() } else { ob.text_secondary() })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.search_query = flt.to_string();
                            this.selected_filter = if flt.is_empty() { None } else { Some(tag) };
                            this.pending_sync = true;
                            cx.notify();
                        }),
                    )
                    .child(label)
            }));

        let binding_rows: Vec<AnyElement> = shortcuts
            .into_iter()
            .map(|sc| {
                let desc = Self::localized_description(&sc, &lang).to_string();
                div()
                    .w_full()
                    .min_h(px(48.0))
                    .px(px(16.0))
                    .py(px(10.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .text_color(if self.shortcuts_enabled {
                                ob.text_primary()
                            } else {
                                ob.text_muted()
                            })
                            .child(desc),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .text_size(px(11.5))
                            .font_family("monospace")
                            .text_color(ob.text_primary())
                            .child(sc.key_sequence),
                    )
                    .into_any_element()
            })
            .collect();

        let point_and_chat_block = self.render_point_and_chat_section(pal, &lang, cx);

        settings_container(pal)
            .child(point_and_chat_block)
            .child(settings_section_block(
                tr_str(&lang, "工作区快捷键", "Workspace Shortcuts"),
                None,
                pal,
                settings_group_card(
                    pal,
                    vec![settings_toggle_row(
                        IconName::TerminalMcp,
                        tr_str(&lang, "启用工作区快捷键", "Enable workspace shortcuts"),
                        Some(tr_str(&lang, "关闭后仅保留系统默认编辑快捷键。", "When off, only standard OS editing keys remain active.")),
                        self.shortcuts_enabled,
                        pal,
                        Self::toggle_shortcuts_enabled,
                        cx,
                    )],
                ),
            ))
            .child(settings_section_block(
                tr_str(&lang, "按键绑定", "Key Bindings"),
                None,
                pal,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(div().flex().justify_start().child(filter_bar))
                    .child(settings_group_card(pal, binding_rows)),
            ))
    }
}
