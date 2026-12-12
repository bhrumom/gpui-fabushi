//! Windows System Tray Icon & Shell Notify Bridge (`Shell_NotifyIconW` + Popup Menu)
//! Upstream: Telegram/SourceFiles/platform/win/tray_win.h, Telegram/SourceFiles/platform/win/tray_win.cpp
//! Subsystem: platform | Feature ID: TCG-N46 | Disposition: rust_domain_or_server_1to1

use crate::platform::mac::tray_mac::{TrayQuickDevice, tray_action_ids};
use gpui::*;
use gpui_telegram_core::error::Result;
use serde::{Deserialize, Serialize};

/// Action entry on Windows notification area tray menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinTrayAction {
    pub id: String,
    pub title: String,
    pub is_separator: bool,
    pub is_enabled: bool,
}

#[derive(Debug, Clone)]
pub struct TrayWinWin {
    pub is_registered: bool,
    pub unread_counter: u32,
    pub tooltip: String,
    pub icon_clicks_count: usize,
    pub show_requests_count: usize,
    pub is_supported: bool,
    pub is_enabled: bool,
    pub platform_name: String,
    pub actions: Vec<WinTrayAction>,
    pub last_action_triggered: Option<String>,
    pub is_online: bool,
    pub controlled_count: usize,
    pub controlled_by_ai: bool,
    pub allow_remote_control: bool,
    pub assist_id: String,
    pub assist_code: Option<String>,
    pub language_id: String,
    pub online_devices: Vec<TrayQuickDevice>,
    pub point_and_chat_hotkey_label: Option<String>,
}

fn format_assist_id(raw: &str) -> String {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 9 {
        format!("{} {} {}", &digits[0..3], &digits[3..6], &digits[6..9])
    } else if !raw.trim().is_empty() {
        raw.trim().to_string()
    } else {
        "--- --- ---".to_string()
    }
}

impl TrayWinWin {
    pub fn new() -> Self {
        Self {
            is_registered: true,
            unread_counter: 0,
            tooltip: "Fabushi".into(),
            icon_clicks_count: 0,
            show_requests_count: 0,
            is_supported: true,
            is_enabled: true,
            platform_name: "WindowsTrayNotify".into(),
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

    /// Upstream method: `Window::LogoNoMargin`
    pub fn logo_no_margin(&mut self) -> Result<()> {
        Ok(())
    }

    /// Upstream method: `Tray::Tray`
    pub fn tray(&mut self) -> Result<()> {
        self.is_registered = true;
        self.sync_native_state();
        Ok(())
    }

    /// Upstream method: `rpl::iconClicks`
    pub fn icon_clicks(&mut self) -> Result<()> {
        self.icon_clicks_count += 1;
        Ok(())
    }

    /// Upstream method: `rpl::showFromTrayRequests`
    pub fn show_from_tray_requests(&mut self) -> Result<()> {
        self.show_requests_count += 1;
        Ok(())
    }

    /// Upstream method: `createIcon`
    pub fn create_icon(&mut self) -> Result<()> {
        self.is_registered = true;
        self.sync_native_state();
        Ok(())
    }

    /// Upstream method: `Core::TrayIconToolTip`
    pub fn tray_icon_tool_tip(&mut self) -> Result<()> {
        let is_zh = self.language_id.starts_with("zh");
        if self.controlled_count > 0 {
            self.tooltip = if is_zh {
                format!(
                    "Fabushi - 本机正在被 {} 个远程会话控制",
                    self.controlled_count
                )
            } else {
                format!(
                    "Fabushi - Controlled by {} active session(s)",
                    self.controlled_count
                )
            };
        } else if !self.allow_remote_control {
            self.tooltip = if is_zh {
                "Fabushi - 远控已暂停".into()
            } else {
                "Fabushi - Remote Paused".into()
            };
        } else if self.unread_counter > 0 {
            self.tooltip = format!("Fabushi ({} unread)", self.unread_counter);
        } else {
            self.tooltip = "Fabushi".into();
        }
        self.sync_native_state();
        Ok(())
    }

    pub fn set_unread_counter(&mut self, counter: u32) {
        self.unread_counter = counter;
        let _ = self.tray_icon_tool_tip();
    }

    pub fn add_action(&mut self, id: impl Into<String>, title: impl Into<String>) {
        self.actions.push(WinTrayAction {
            id: id.into(),
            title: title.into(),
            is_separator: false,
            is_enabled: true,
        });
        self.sync_native_state();
    }

    pub fn add_separator(&mut self) {
        self.actions.push(WinTrayAction {
            id: String::new(),
            title: String::new(),
            is_separator: true,
            is_enabled: false,
        });
        self.sync_native_state();
    }

    pub fn trigger_action(&mut self, id: &str) -> bool {
        if let Some(act) = self.actions.iter().find(|a| a.id == id && a.is_enabled) {
            self.last_action_triggered = Some(act.id.clone());
            return true;
        }
        if let Some(node_id) = id.strip_prefix(tray_action_ids::CONNECT_DEVICE_PREFIX) {
            if self.online_devices.iter().any(|d| d.node_id == node_id) {
                self.last_action_triggered = Some(id.to_string());
                return true;
            }
        }
        false
    }

    /// Updates online devices shown in the Quick Connect popup submenu only when changed.
    pub fn set_online_quick_devices(&mut self, devices: Vec<TrayQuickDevice>) {
        if self.online_devices == devices {
            return;
        }
        self.online_devices = devices;
        let lang = self.language_id.clone();
        self.configure_fabushi_remote_menu(&lang);
    }

    /// Formats the clipboard string for "Copy Assist ID & Code".
    pub fn formatted_assist_clipboard_text(&self) -> String {
        let id = format_assist_id(&self.assist_id);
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

    /// Updates the displayed Point and Chat global hotkey badge in the Windows tray menu.
    pub fn set_point_and_chat_hotkey_label(&mut self, label: Option<String>) {
        let normalized = label.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if self.point_and_chat_hotkey_label == normalized {
            return;
        }
        self.point_and_chat_hotkey_label = normalized;
        let lang = self.language_id.clone();
        self.configure_fabushi_remote_menu(&lang);
    }

    /// Rebuilds the Windows notification-area context menu for Fabushi remote control.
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

        self.actions.push(WinTrayAction {
            id: "status_indicator".to_string(),
            title: status_title,
            is_separator: false,
            is_enabled: false,
        });
        self.actions.push(WinTrayAction {
            id: String::new(),
            title: String::new(),
            is_separator: true,
            is_enabled: false,
        });
        let pac_hotkey = self
            .point_and_chat_hotkey_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Alt+Shift+Space");
        self.actions.push(WinTrayAction {
            id: tray_action_ids::POINT_AND_CHAT.to_string(),
            title: if is_zh {
                format!("指向提问\t{pac_hotkey}")
            } else {
                format!("Point and Chat\t{pac_hotkey}")
            },
            is_separator: false,
            is_enabled: true,
        });
        self.actions.push(WinTrayAction {
            id: tray_action_ids::SHOW_FABUSHI.to_string(),
            title: if is_zh {
                "显示 Fabushi 主窗口".to_string()
            } else {
                "Show Fabushi".to_string()
            },
            is_separator: false,
            is_enabled: true,
        });
        self.actions.push(WinTrayAction {
            id: tray_action_ids::OPEN_REMOTE_COMPUTERS.to_string(),
            title: if is_zh {
                "打开 Fabushi 远程控制".to_string()
            } else {
                "Open Fabushi Remote".to_string()
            },
            is_separator: false,
            is_enabled: true,
        });
        self.actions.push(WinTrayAction {
            id: tray_action_ids::DISCONNECT_ALL.to_string(),
            title: if is_zh {
                "断开所有远控".to_string()
            } else {
                "Disconnect All Remote Control".to_string()
            },
            is_separator: false,
            is_enabled: self.controlled_count > 0,
        });
        self.actions.push(WinTrayAction {
            id: String::new(),
            title: String::new(),
            is_separator: true,
            is_enabled: false,
        });
        self.actions.push(WinTrayAction {
            id: tray_action_ids::TOGGLE_ALLOW_REMOTE.to_string(),
            title: if is_zh {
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
            is_separator: false,
            is_enabled: true,
        });
        let formatted_id = format_assist_id(&self.assist_id);
        self.actions.push(WinTrayAction {
            id: tray_action_ids::COPY_ASSIST.to_string(),
            title: if is_zh {
                format!("复制协助码 ({formatted_id})")
            } else {
                format!("Copy Assist ID & Code ({formatted_id})")
            },
            is_separator: false,
            is_enabled: !self.assist_id.trim().is_empty(),
        });
        self.actions.push(WinTrayAction {
            id: String::new(),
            title: String::new(),
            is_separator: true,
            is_enabled: false,
        });
        self.actions.push(WinTrayAction {
            id: tray_action_ids::QUIT.to_string(),
            title: if is_zh {
                "退出 Fabushi".to_string()
            } else {
                "Quit Fabushi".to_string()
            },
            is_separator: false,
            is_enabled: true,
        });
        self.sync_native_state();
    }

    pub fn action_notify() -> std::sync::Arc<tokio::sync::Notify> {
        static NOTIFY: std::sync::OnceLock<std::sync::Arc<tokio::sync::Notify>> =
            std::sync::OnceLock::new();
        std::sync::Arc::clone(
            NOTIFY.get_or_init(|| std::sync::Arc::new(tokio::sync::Notify::new())),
        )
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
        let _ = self.tray_icon_tool_tip();
    }

    pub fn poll_native_action(&mut self) -> Option<String> {
        #[cfg(windows)]
        {
            if let Some(id) = win_native::pop_pending_action() {
                self.last_action_triggered = Some(id.clone());
                return Some(id);
            }
        }
        None
    }

    fn sync_native_state(&self) {
        #[cfg(windows)]
        {
            win_native::sync_menu_snapshot(
                &self.actions,
                &self.online_devices,
                self.language_id.starts_with("zh"),
            );
            win_native::sync_notify_icon(&self.tooltip, self.is_registered);
        }
    }
}

impl Default for TrayWinWin {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for TrayWinWin {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .p(px(6.0))
            .gap(px(6.0))
            .bg(rgb(0xFFFFFF))
            .border_1()
            .border_color(rgb(0xE0E0E0))
            .rounded_md()
            .child(
                div()
                    .w(px(20.0))
                    .h(px(20.0))
                    .rounded_md()
                    .bg(rgb(0x2563EB))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(0xFFFFFF))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::BOLD)
                    .child("F"),
            )
            .child(div().text_size(px(11.0)).child(format!(
                "WinTray: Unread={}, Ctrl={}, Clicks={}",
                self.unread_counter, self.controlled_count, self.icon_clicks_count
            )))
    }
}

#[cfg(windows)]
mod win_native {
    use super::{TrayQuickDevice, WinTrayAction, tray_action_ids};
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::sync::Once;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    static REGISTERED: AtomicBool = AtomicBool::new(false);
    static CLASS_INIT: Once = Once::new();
    static TRAY_HWND: AtomicUsize = AtomicUsize::new(0);
    static PENDING_ACTIONS: Mutex<Option<VecDeque<String>>> = Mutex::new(None);
    static MENU_SNAPSHOT: Mutex<(Vec<WinTrayAction>, Vec<TrayQuickDevice>, bool)> =
        Mutex::new((Vec::new(), Vec::new(), false));

    const NIM_ADD: u32 = 0x0000_0000;
    const NIM_MODIFY: u32 = 0x0000_0001;
    const NIM_DELETE: u32 = 0x0000_0002;
    const NIF_MESSAGE: u32 = 0x0000_0001;
    const NIF_ICON: u32 = 0x0000_0002;
    const NIF_TIP: u32 = 0x0000_0004;
    const WM_APP: u32 = 0x8000;
    const WM_TRAY_CALLBACK: u32 = WM_APP + 42;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_CONTEXTMENU: u32 = 0x007B;
    const TRAY_UID: u32 = 0x4642_5348;

    const MF_STRING: u32 = 0x0000_0000;
    const MF_GRAYED: u32 = 0x0000_0001;
    const MF_POPUP: u32 = 0x0000_0010;
    const MF_SEPARATOR: u32 = 0x0000_0800;
    const TPM_RIGHTBUTTON: u32 = 0x0002;
    const TPM_RETURNCMD: u32 = 0x0100;
    const IDI_APPLICATION: usize = 32512;

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: *mut c_void,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        hbr_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: *mut c_void,
    }

    #[repr(C)]
    struct NotifyIconDataW {
        cb_size: u32,
        hwnd: *mut c_void,
        uid: u32,
        u_flags: u32,
        u_callback_message: u32,
        h_icon: *mut c_void,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_version_or_timeout: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: Guid,
        h_balloon_icon: *mut c_void,
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn Shell_NotifyIconW(dw_message: u32, lp_data: *mut NotifyIconDataW) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            hwnd_parent: *mut c_void,
            h_menu: *mut c_void,
            h_instance: *mut c_void,
            lp_param: *mut c_void,
        ) -> *mut c_void;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn LoadIconW(h_instance: *mut c_void, lp_icon_name: *const u16) -> *mut c_void;
        fn CreatePopupMenu() -> *mut c_void;
        fn AppendMenuW(
            h_menu: *mut c_void,
            u_flags: u32,
            u_id_new_item: usize,
            lp_new_item: *const u16,
        ) -> i32;
        fn TrackPopupMenuEx(
            h_menu: *mut c_void,
            u_flags: u32,
            x: i32,
            y: i32,
            hwnd: *mut c_void,
            lptpm: *mut c_void,
        ) -> i32;
        fn DestroyMenu(h_menu: *mut c_void) -> i32;
        fn GetCursorPos(lp_point: *mut Point) -> i32;
        fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
        fn PostMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
    }

    fn native_allowed() -> bool {
        !cfg!(test) && std::env::var_os("GPUI_OFFLINE_TEST").is_none()
    }

    fn utf16_z(s: &str) -> Vec<u16> {
        let mut out: Vec<u16> = s.encode_utf16().collect();
        out.push(0);
        out
    }

    fn push_action(id: String) {
        let mut guard = PENDING_ACTIONS.lock();
        guard.get_or_insert_with(VecDeque::new).push_back(id);
        drop(guard);
        super::TrayWinWin::action_notify().notify_one();
    }

    unsafe fn show_popup_menu(hwnd: *mut c_void) {
        let (actions, devices, is_zh) = MENU_SNAPSHOT.lock().clone();
        if actions.is_empty() {
            return;
        }
        let mut cmd_map: Vec<String> = Vec::with_capacity(actions.len() + devices.len());
        let selected = unsafe {
            let hmenu = CreatePopupMenu();
            if hmenu.is_null() {
                return;
            }

            let mut inserted_devices = false;

            for act in &actions {
                if act.is_separator {
                    let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, std::ptr::null());
                    continue;
                }
                let cmd_id = cmd_map.len() + 1;
                cmd_map.push(act.id.clone());
                let title_w = utf16_z(&act.title);
                let flags = if act.is_enabled {
                    MF_STRING
                } else {
                    MF_STRING | MF_GRAYED
                };
                let _ = AppendMenuW(hmenu, flags, cmd_id, title_w.as_ptr());

                if !inserted_devices
                    && act.id == tray_action_ids::OPEN_REMOTE_COMPUTERS
                    && !devices.is_empty()
                {
                    inserted_devices = true;
                    let submenu = CreatePopupMenu();
                    if !submenu.is_null() {
                        for dev in &devices {
                            let dev_cmd = cmd_map.len() + 1;
                            cmd_map.push(format!(
                                "{}{}",
                                tray_action_ids::CONNECT_DEVICE_PREFIX,
                                dev.node_id
                            ));
                            let label = if dev.transport_label.trim().is_empty() {
                                format!("● {}", dev.display_name)
                            } else {
                                format!("● {} ({})", dev.display_name, dev.transport_label)
                            };
                            let label_w = utf16_z(&label);
                            let _ = AppendMenuW(submenu, MF_STRING, dev_cmd, label_w.as_ptr());
                        }
                        let sub_title_w = utf16_z(if is_zh {
                            "快速连接在线设备"
                        } else {
                            "Quick Connect Devices"
                        });
                        let _ = AppendMenuW(hmenu, MF_POPUP, submenu as usize, sub_title_w.as_ptr());
                    }
                }
            }

            let mut pt = Point { x: 0, y: 0 };
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let selected = TrackPopupMenuEx(
                hmenu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                hwnd,
                std::ptr::null_mut(),
            );
            let _ = PostMessageW(hwnd, 0, 0, 0);
            let _ = DestroyMenu(hmenu);
            selected
        };

        if selected > 0 {
            let idx = (selected as usize).saturating_sub(1);
            if let Some(action_id) = cmd_map.get(idx).cloned() {
                push_action(action_id);
            }
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        if msg == WM_TRAY_CALLBACK {
            let event = (lparam as u32) & 0xFFFF;
            match event {
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    unsafe {
                        show_popup_menu(hwnd);
                    }
                    return 0;
                }
                WM_LBUTTONDBLCLK => {
                    push_action(tray_action_ids::SHOW_FABUSHI.to_string());
                    return 0;
                }
                _ => {}
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    unsafe fn ensure_tray_hwnd() -> *mut c_void {
        let existing = TRAY_HWND.load(Ordering::SeqCst);
        if existing != 0 {
            return existing as *mut c_void;
        }
        let class_name = utf16_z("FabushiWinTrayHostWnd");
        let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
        CLASS_INIT.call_once(|| {
            let wc = WndClassExW {
                cb_size: std::mem::size_of::<WndClassExW>() as u32,
                style: 0,
                lpfn_wnd_proc: tray_wnd_proc,
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: hinst,
                h_icon: std::ptr::null_mut(),
                h_cursor: std::ptr::null_mut(),
                hbr_background: std::ptr::null_mut(),
                lpsz_menu_name: std::ptr::null(),
                lpsz_class_name: class_name.as_ptr(),
                h_icon_sm: std::ptr::null_mut(),
            };
            unsafe {
                let _ = RegisterClassExW(&wc);
            }
        });
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                (-3isize) as *mut c_void, // HWND_MESSAGE
                std::ptr::null_mut(),
                hinst,
                std::ptr::null_mut(),
            )
        };
        if !hwnd.is_null() {
            TRAY_HWND.store(hwnd as usize, Ordering::SeqCst);
        }
        hwnd
    }

    pub fn sync_menu_snapshot(
        actions: &[WinTrayAction],
        devices: &[TrayQuickDevice],
        is_zh: bool,
    ) {
        let mut guard = MENU_SNAPSHOT.lock();
        *guard = (actions.to_vec(), devices.to_vec(), is_zh);
    }

    pub fn sync_notify_icon(tooltip: &str, visible: bool) {
        if !native_allowed() {
            return;
        }
        unsafe {
            let hwnd = ensure_tray_hwnd();
            if hwnd.is_null() {
                return;
            }
            let mut tip_buf = [0u16; 128];
            for (idx, code_unit) in tooltip.encode_utf16().take(127).enumerate() {
                tip_buf[idx] = code_unit;
            }
            let h_icon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION as *const u16);
            let mut nid = NotifyIconDataW {
                cb_size: std::mem::size_of::<NotifyIconDataW>() as u32,
                hwnd,
                uid: TRAY_UID,
                u_flags: NIF_MESSAGE | NIF_TIP | NIF_ICON,
                u_callback_message: WM_TRAY_CALLBACK,
                h_icon,
                sz_tip: tip_buf,
                dw_state: 0,
                dw_state_mask: 0,
                sz_info: [0u16; 256],
                u_version_or_timeout: 4,
                sz_info_title: [0u16; 64],
                dw_info_flags: 0,
                guid_item: Guid {
                    data1: 0,
                    data2: 0,
                    data3: 0,
                    data4: [0; 8],
                },
                h_balloon_icon: std::ptr::null_mut(),
            };
            if !visible {
                if REGISTERED.swap(false, Ordering::SeqCst) {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &mut nid);
                }
                return;
            }
            let msg = if REGISTERED.swap(true, Ordering::SeqCst) {
                NIM_MODIFY
            } else {
                NIM_ADD
            };
            let _ = Shell_NotifyIconW(msg, &mut nid);
        }
    }

    pub fn pop_pending_action() -> Option<String> {
        if !native_allowed() {
            return None;
        }
        PENDING_ACTIONS.lock().as_mut().and_then(|q| q.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn test_tray_win_paused_status_open_remote_and_clipboard_text() {
        let mut tray = TrayWinWin::new();
        tray.set_remote_control_status(
            true,
            0,
            false,
            false,
            "987654321",
            Some("WinPass88".to_string()),
            "en",
        );
        assert!(tray.actions.iter().any(|a| a.title.contains("Remote Paused")));
        assert!(tray
            .actions
            .iter()
            .any(|a| a.id == tray_action_ids::POINT_AND_CHAT
                && a.is_enabled
                && a.title.contains("Point and Chat")));
        assert!(tray.trigger_action(tray_action_ids::POINT_AND_CHAT));
        assert!(tray
            .actions
            .iter()
            .any(|a| a.id == tray_action_ids::OPEN_REMOTE_COMPUTERS && a.is_enabled));
        let clip = tray.formatted_assist_clipboard_text();
        assert!(clip.contains("987 654 321") && clip.contains("WinPass88"));

        tray.set_online_quick_devices(vec![TrayQuickDevice {
            node_id: "cloud:1:prod".to_string(),
            display_name: "Prod Linux".to_string(),
            transport_label: "DERP 22ms".to_string(),
        }]);
        assert!(tray.trigger_action("connect_device:cloud:1:prod"));
    }
}
