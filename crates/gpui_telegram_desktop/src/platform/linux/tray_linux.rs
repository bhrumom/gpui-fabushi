//! Linux System Tray & StatusNotifierItem Integration
//! Upstream: Telegram/SourceFiles/platform/linux/tray_linux.cpp, .h
//! Manages system tray icons, dynamic counter badges, and context menus.

use crate::platform::mac::tray_mac::{TrayQuickDevice, tray_action_ids};
use gpui::*;
use gpui_telegram_core::error::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrayMenuItemLinux {
    pub id: u32,
    pub title: String,
    pub enabled: bool,
    pub is_separator: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinuxTrayAction {
    pub id: String,
    pub title: String,
    pub is_separator: bool,
    pub is_enabled: bool,
}

fn default_allow_remote_linux() -> bool {
    true
}

fn default_lang_linux() -> String {
    "en".to_string()
}

fn format_assist_id_linux(raw: &str) -> String {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 9 {
        format!("{} {} {}", &digits[0..3], &digits[3..6], &digits[6..9])
    } else if !raw.trim().is_empty() {
        raw.trim().to_string()
    } else {
        "--- --- ---".to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrayLinuxLinux {
    pub is_supported: bool,
    pub is_enabled: bool,
    pub platform_name: String,
    pub icon_theme_name: String,
    pub dpr: f32,
    pub unread_count: u32,
    pub is_muted: bool,
    pub is_visible: bool,
    pub menu_items: Vec<TrayMenuItemLinux>,
    pub click_count: u32,
    #[serde(default)]
    pub actions: Vec<LinuxTrayAction>,
    #[serde(default)]
    pub last_action_triggered: Option<String>,
    #[serde(default)]
    pub is_online: bool,
    #[serde(default)]
    pub controlled_count: usize,
    #[serde(default)]
    pub controlled_by_ai: bool,
    #[serde(default = "default_allow_remote_linux")]
    pub allow_remote_control: bool,
    #[serde(default)]
    pub assist_id: String,
    #[serde(default)]
    pub assist_code: Option<String>,
    #[serde(default = "default_lang_linux")]
    pub language_id: String,
    #[serde(default)]
    pub online_devices: Vec<TrayQuickDevice>,
    #[serde(default)]
    pub point_and_chat_hotkey_label: Option<String>,
}

impl TrayLinuxLinux {
    pub fn new() -> Self {
        Self {
            is_supported: true,
            is_enabled: true,
            platform_name: "Linux Tray (SNI/AppIndicator)".into(),
            icon_theme_name: "telegram-panel".into(),
            dpr: 1.0,
            unread_count: 0,
            is_muted: false,
            is_visible: true,
            menu_items: vec![
                TrayMenuItemLinux { id: 1, title: "Point and Chat   Alt+Shift+Space".into(), enabled: true, is_separator: false },
                TrayMenuItemLinux { id: 2, title: "Show Fabushi".into(), enabled: true, is_separator: false },
                TrayMenuItemLinux { id: 3, title: "Open Fabushi Remote".into(), enabled: true, is_separator: false },
                TrayMenuItemLinux { id: 4, title: String::new(), enabled: false, is_separator: true },
                TrayMenuItemLinux { id: 5, title: "Quit Fabushi".into(), enabled: true, is_separator: false },
            ],
            click_count: 0,
            actions: Vec::new(),
            last_action_triggered: None,
            is_online: true,
            controlled_count: 0,
            controlled_by_ai: false,
            allow_remote_control: true,
            assist_id: String::new(),
            assist_code: None,
            language_id: "en".to_string(),
            online_devices: Vec::new(),
            point_and_chat_hotkey_label: None,
        }
    }

    pub fn create_icon(&mut self) -> Result<()> {
        self.is_visible = true;
        Ok(())
    }

    pub fn tray_icon(&self) -> &str {
        &self.icon_theme_name
    }

    pub fn dpr_size(&self) -> f32 {
        22.0 * self.dpr
    }

    pub fn set_dpr(&mut self, dpr: f32) {
        self.dpr = dpr.max(1.0);
    }

    pub fn icon_clicks(&mut self) -> u32 {
        self.click_count += 1;
        self.click_count
    }

    pub fn show_from_tray_requests(&mut self) -> Result<()> {
        self.click_count += 1;
        Ok(())
    }

    pub fn destroy_menu(&mut self) -> Result<()> {
        self.menu_items.clear();
        self.actions.clear();
        Ok(())
    }

    pub fn set_unread_count(&mut self, count: u32, is_muted: bool) {
        self.unread_count = count;
        self.is_muted = is_muted;
    }

    pub fn action_notify() -> std::sync::Arc<tokio::sync::Notify> {
        static NOTIFY: std::sync::OnceLock<std::sync::Arc<tokio::sync::Notify>> =
            std::sync::OnceLock::new();
        std::sync::Arc::clone(
            NOTIFY.get_or_init(|| std::sync::Arc::new(tokio::sync::Notify::new())),
        )
    }

    /// Updates online devices shown in Linux SNI menu only when changed.
    pub fn set_online_quick_devices(&mut self, devices: Vec<TrayQuickDevice>) {
        if self.online_devices == devices {
            return;
        }
        self.online_devices = devices;
        let lang = self.language_id.clone();
        self.configure_fabushi_remote_menu(&lang);
    }

    /// Updates the displayed Point and Chat global hotkey badge in the Linux SNI menu.
    pub fn set_point_and_chat_hotkey_label(&mut self, label: Option<String>) {
        let normalized = label.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if self.point_and_chat_hotkey_label == normalized {
            return;
        }
        self.point_and_chat_hotkey_label = normalized;
        let lang = self.language_id.clone();
        self.configure_fabushi_remote_menu(&lang);
    }

    /// Rebuilds the Fabushi remote control SNI/AppIndicator menu and `menu_items`.
    pub fn configure_fabushi_remote_menu(&mut self, lang: &str) {
        self.language_id = lang.to_string();
        let is_zh = lang.starts_with("zh");
        self.actions.clear();

        let status_title = if self.controlled_count > 0 {
            if self.controlled_by_ai {
                if is_zh {
                    format!("● 本机被控中 · AI Agent ({})", self.controlled_count)
                } else {
                    format!("● Controlled · AI Agent ({})", self.controlled_count)
                }
            } else if is_zh {
                format!("● 本机被控中 · {} 台设备", self.controlled_count)
            } else {
                format!("● Controlled · {} device(s)", self.controlled_count)
            }
        } else if !self.allow_remote_control {
            if is_zh {
                "○ 远控已暂停".to_string()
            } else {
                "○ Remote Paused".to_string()
            }
        } else if self.is_online {
            if is_zh {
                "● 在线 · 远控服务就绪".to_string()
            } else {
                "● Online · Remote Ready".to_string()
            }
        } else if is_zh {
            "○ 离线".to_string()
        } else {
            "○ Offline".to_string()
        };

        let push_item = |actions: &mut Vec<LinuxTrayAction>, id: &str, title: String, is_enabled: bool| {
            actions.push(LinuxTrayAction {
                id: id.to_string(),
                title,
                is_separator: false,
                is_enabled,
            });
        };
        let push_sep = |actions: &mut Vec<LinuxTrayAction>| {
            actions.push(LinuxTrayAction {
                id: String::new(),
                title: String::new(),
                is_separator: true,
                is_enabled: false,
            });
        };

        push_item(&mut self.actions, "status_indicator", status_title, false);
        push_sep(&mut self.actions);
        let pac_hotkey = self
            .point_and_chat_hotkey_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Alt+Shift+Space");
        push_item(
            &mut self.actions,
            tray_action_ids::POINT_AND_CHAT,
            if is_zh {
                format!("指向提问   {pac_hotkey}")
            } else {
                format!("Point and Chat   {pac_hotkey}")
            },
            true,
        );
        push_item(
            &mut self.actions,
            tray_action_ids::SHOW_FABUSHI,
            if is_zh {
                "显示 Fabushi 主窗口".to_string()
            } else {
                "Show Fabushi".to_string()
            },
            true,
        );
        push_item(
            &mut self.actions,
            tray_action_ids::OPEN_REMOTE_COMPUTERS,
            if is_zh {
                "打开 Fabushi 远程控制".to_string()
            } else {
                "Open Fabushi Remote".to_string()
            },
            true,
        );
        for dev in &self.online_devices {
            let act_id = format!("{}{}", tray_action_ids::CONNECT_DEVICE_PREFIX, dev.node_id);
            let title = if dev.transport_label.trim().is_empty() {
                format!("▶ {}", dev.display_name)
            } else {
                format!("▶ {} ({})", dev.display_name, dev.transport_label)
            };
            self.actions.push(LinuxTrayAction {
                id: act_id,
                title,
                is_separator: false,
                is_enabled: true,
            });
        }
        push_item(
            &mut self.actions,
            tray_action_ids::DISCONNECT_ALL,
            if is_zh {
                "断开所有远控".to_string()
            } else {
                "Disconnect All Remote Control".to_string()
            },
            self.controlled_count > 0,
        );
        push_sep(&mut self.actions);
        push_item(
            &mut self.actions,
            tray_action_ids::TOGGLE_ALLOW_REMOTE,
            if is_zh {
                if self.allow_remote_control {
                    "✓ 允许远程控制本机".to_string()
                } else {
                    "  允许远程控制本机".to_string()
                }
            } else if self.allow_remote_control {
                "✓ Allow Remote Control".to_string()
            } else {
                "  Allow Remote Control".to_string()
            },
            true,
        );
        let formatted_id = format_assist_id_linux(&self.assist_id);
        push_item(
            &mut self.actions,
            tray_action_ids::COPY_ASSIST,
            if is_zh {
                format!("复制协助码 ({formatted_id})")
            } else {
                format!("Copy Assist ID & Code ({formatted_id})")
            },
            !self.assist_id.trim().is_empty(),
        );
        push_sep(&mut self.actions);
        push_item(
            &mut self.actions,
            tray_action_ids::QUIT,
            if is_zh {
                "退出 Fabushi".to_string()
            } else {
                "Quit Fabushi".to_string()
            },
            true,
        );

        self.menu_items = self
            .actions
            .iter()
            .enumerate()
            .map(|(idx, act)| TrayMenuItemLinux {
                id: (idx as u32) + 1,
                title: act.title.clone(),
                enabled: act.is_enabled,
                is_separator: act.is_separator,
            })
            .collect();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_remote_control_status(
        &mut self,
        is_online: bool,
        controlled_count: usize,
        controlled_by_ai: bool,
        allow_remote_control: bool,
        assist_id: impl Into<String>,
        assist_code: Option<String>,
        lang: &str,
    ) {
        let assist_id = assist_id.into();
        if !self.actions.is_empty()
            && self.is_online == is_online
            && self.controlled_count == controlled_count
            && self.controlled_by_ai == controlled_by_ai
            && self.allow_remote_control == allow_remote_control
            && self.assist_id == assist_id
            && self.assist_code == assist_code
            && self.language_id == lang
        {
            return;
        }
        self.is_online = is_online;
        self.controlled_count = controlled_count;
        self.controlled_by_ai = controlled_by_ai;
        self.allow_remote_control = allow_remote_control;
        self.assist_id = assist_id;
        self.assist_code = assist_code;
        self.configure_fabushi_remote_menu(lang);
    }

    pub fn trigger_action(&mut self, id: &str) -> bool {
        if let Some(act) = self.actions.iter().find(|a| a.id == id && a.is_enabled) {
            self.last_action_triggered = Some(act.id.clone());
            true
        } else {
            false
        }
    }

    /// Polls any queued action triggered from a native Linux SNI/AppIndicator callback.
    pub fn poll_native_action(&mut self) -> Option<String> {
        static PENDING_ACTIONS: parking_lot::Mutex<Option<std::collections::VecDeque<String>>> =
            parking_lot::Mutex::new(None);
        let id = PENDING_ACTIONS
            .lock()
            .as_mut()
            .and_then(|q| q.pop_front());
        if let Some(ref act) = id {
            self.last_action_triggered = Some(act.clone());
        }
        id
    }

    pub fn formatted_assist_clipboard_text(&self) -> String {
        let id = format_assist_id_linux(&self.assist_id);
        let is_zh = self.language_id.starts_with("zh");
        match self
            .assist_code
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(code) => {
                if is_zh {
                    format!("Fabushi 远程协助 ID: {id}\n验证码: {code}")
                } else {
                    format!("Fabushi Remote Assist ID: {id}\nCode: {code}")
                }
            }
            None => {
                if is_zh {
                    format!("Fabushi 远程协助 ID: {id}")
                } else {
                    format!("Fabushi Remote Assist ID: {id}")
                }
            }
        }
    }
}

impl Default for TrayLinuxLinux {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for TrayLinuxLinux {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let badge_bg = if self.controlled_count > 0 {
            rgb(0xEF4444)
        } else if self.is_muted {
            rgb(0x6B7280)
        } else {
            rgb(0x2563EB)
        };

        let mut root = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .p(px(6.0))
            .rounded(px(6.0))
            .bg(rgb(0x1F2937))
            .child(
                div()
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_full()
                    .bg(rgb(0x374151))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xF3F4F6))
                    .child("F"),
            );

        if self.unread_count > 0 {
            root = root.child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded_full()
                    .bg(badge_bg)
                    .text_size(px(10.0))
                    .text_color(rgb(0xFFFFFF))
                    .child(self.unread_count.to_string()),
            );
        }

        root.child(
            div()
                .text_size(px(11.0))
                .text_color(rgb(0x9CA3AF))
                .child(format!("Menu: {} items", self.menu_items.len())),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn test_tray_linux() {
        let mut tray = TrayLinuxLinux::new();
        assert!(tray.is_visible);
        assert_eq!(tray.tray_icon(), "telegram-panel");
        assert_eq!(tray.dpr_size(), 22.0);

        tray.set_dpr(2.0);
        assert_eq!(tray.dpr_size(), 44.0);

        tray.set_unread_count(12, false);
        assert_eq!(tray.unread_count, 12);
        assert!(!tray.is_muted);

        assert_eq!(tray.icon_clicks(), 1);
        assert_eq!(tray.icon_clicks(), 2);

        tray.set_remote_control_status(
            true,
            0,
            false,
            false,
            "482910375",
            Some("Pass1234".to_string()),
            "zh-CN",
        );
        assert!(tray.actions.iter().any(|a| a.title.contains("远控已暂停")));
        assert!(tray
            .actions
            .iter()
            .any(|a| a.id == tray_action_ids::POINT_AND_CHAT
                && a.is_enabled
                && a.title.contains("指向提问")));
        assert!(tray.trigger_action(tray_action_ids::POINT_AND_CHAT));
        assert!(tray
            .actions
            .iter()
            .any(|a| a.id == tray_action_ids::OPEN_REMOTE_COMPUTERS));

        assert!(tray.destroy_menu().is_ok());
        assert!(tray.menu_items.is_empty());
    }
}
