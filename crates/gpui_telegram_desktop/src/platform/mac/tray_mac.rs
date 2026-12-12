//! macOS Menu Bar Status Item Tray (`NSStatusBar` + `NSStatusItem` + `NSMenu`)
//! Upstream Source: Telegram/SourceFiles/platform/mac/tray_mac.h, Telegram/SourceFiles/platform/mac/tray_mac.mm
//! Subsystem: platform | Feature ID: TCG-N46 | Disposition: rust_domain_or_server_1to1

use gpui_telegram_core::error::Result;
use serde::{Deserialize, Serialize};

/// Canonical tray action identifiers shared across macOS/Windows/Linux system trays and `AppShell`.
pub mod tray_action_ids {
    pub const POINT_AND_CHAT: &str = "point_and_chat";
    pub const SHOW_FABUSHI: &str = "show_fabushi";
    pub const OPEN_REMOTE_COMPUTERS: &str = "open_remote_computers";
    pub const OPEN_ALIAS: &str = "open";
    pub const DISCONNECT_ALL: &str = "disconnect_all";
    pub const TOGGLE_ALLOW_REMOTE: &str = "toggle_allow_remote";
    pub const COPY_ASSIST: &str = "copy_assist";
    pub const CONNECT_DEVICE_PREFIX: &str = "connect_device:";
    pub const QUIT: &str = "quit";
}

/// Online device summary surfaced in the system tray Quick Connect submenu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayQuickDevice {
    pub node_id: String,
    pub display_name: String,
    pub transport_label: String,
}

/// Action item on macOS system menu bar tray.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacTrayAction {
    pub id: String,
    pub title: String,
    pub is_separator: bool,
    pub is_enabled: bool,
}

/// macOS Status Item system tray implementation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrayMacMac {
    pub has_icon: bool,
    pub is_dark_appearance: bool,
    pub unread_count: u32,
    pub actions: Vec<MacTrayAction>,
    pub last_action_triggered: Option<String>,
    #[serde(default)]
    pub is_online: bool,
    #[serde(default)]
    pub controlled_count: usize,
    #[serde(default)]
    pub controlled_by_ai: bool,
    #[serde(default = "default_allow_remote")]
    pub allow_remote_control: bool,
    #[serde(default)]
    pub assist_id: String,
    #[serde(default)]
    pub assist_code: Option<String>,
    #[serde(default = "default_lang_en")]
    pub language_id: String,
    #[serde(default)]
    pub online_devices: Vec<TrayQuickDevice>,
    #[serde(default)]
    pub point_and_chat_hotkey_label: Option<String>,
    #[cfg(target_os = "macos")]
    #[serde(skip)]
    native_slot_id: u64,
    #[cfg(target_os = "macos")]
    #[serde(skip)]
    last_native_sync_fingerprint: Option<u64>,
}

fn default_allow_remote() -> bool {
    true
}

fn default_lang_en() -> String {
    "en".to_string()
}

fn format_assist_id_display(raw: &str) -> String {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 9 {
        format!("{} {} {}", &digits[0..3], &digits[3..6], &digits[6..9])
    } else if !raw.trim().is_empty() {
        raw.trim().to_string()
    } else {
        "--- --- ---".to_string()
    }
}

impl TrayMacMac {
    pub fn new() -> Self {
        Self {
            has_icon: false,
            is_dark_appearance: true,
            unread_count: 0,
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
            #[cfg(target_os = "macos")]
            native_slot_id: 0,
            #[cfg(target_os = "macos")]
            last_native_sync_fingerprint: None,
        }
    }

    pub fn create_icon(&mut self) -> Result<()> {
        self.has_icon = true;
        self.sync_native_tray();
        Ok(())
    }

    pub fn destroy_icon(&mut self) -> Result<()> {
        self.has_icon = false;
        #[cfg(target_os = "macos")]
        {
            self.last_native_sync_fingerprint = None;
            mac_native::destroy_status_item(&mut self.native_slot_id);
        }
        Ok(())
    }

    pub fn update_appearance(&mut self, is_dark: bool) -> Result<()> {
        if self.is_dark_appearance == is_dark {
            return Ok(());
        }
        self.is_dark_appearance = is_dark;
        if self.has_icon {
            self.sync_native_tray();
        }
        Ok(())
    }

    pub fn set_unread_count(&mut self, count: u32) -> Result<()> {
        if self.unread_count == count {
            return Ok(());
        }
        self.unread_count = count;
        if self.has_icon {
            self.sync_native_tray();
        }
        Ok(())
    }

    pub fn add_action(&mut self, id: impl Into<String>, title: impl Into<String>) -> Result<()> {
        self.actions.push(MacTrayAction {
            id: id.into(),
            title: title.into(),
            is_separator: false,
            is_enabled: true,
        });
        if self.has_icon {
            self.sync_native_tray();
        }
        Ok(())
    }

    pub fn add_separator(&mut self) -> Result<()> {
        self.actions.push(MacTrayAction {
            id: String::new(),
            title: String::new(),
            is_separator: true,
            is_enabled: false,
        });
        if self.has_icon {
            self.sync_native_tray();
        }
        Ok(())
    }

    pub fn trigger_action(&mut self, id: &str) -> Result<bool> {
        if let Some(pos) = self.actions.iter().position(|a| a.id == id && a.is_enabled) {
            let act_id = self.actions[pos].id.clone();
            self.last_action_triggered = Some(act_id);
            return Ok(true);
        }
        if let Some(node_id) = id.strip_prefix(tray_action_ids::CONNECT_DEVICE_PREFIX) {
            if self.online_devices.iter().any(|d| d.node_id == node_id) {
                self.last_action_triggered = Some(id.to_string());
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Updates online devices shown in the Quick Connect submenu only when changed.
    pub fn set_online_quick_devices(&mut self, devices: Vec<TrayQuickDevice>) {
        if self.online_devices == devices {
            return;
        }
        self.online_devices = devices;
        let lang = self.language_id.clone();
        self.configure_fabushi_remote_menu(&lang);
    }

    /// Updates the displayed Point and Chat global hotkey badge in the menu bar item.
    pub fn set_point_and_chat_hotkey_label(&mut self, label: Option<String>) {
        let normalized = label.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if self.point_and_chat_hotkey_label == normalized {
            return;
        }
        self.point_and_chat_hotkey_label = normalized;
        let lang = self.language_id.clone();
        self.configure_fabushi_remote_menu(&lang);
    }

    /// Rebuilds the standard Fabushi remote-control & app tray menu in `lang`.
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

        self.actions.push(MacTrayAction {
            id: "status_indicator".to_string(),
            title: status_title,
            is_separator: false,
            is_enabled: false,
        });
        self.actions.push(MacTrayAction {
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
            .unwrap_or("⌥Space");
        self.actions.push(MacTrayAction {
            id: tray_action_ids::POINT_AND_CHAT.to_string(),
            title: if is_zh {
                format!("指向提问   {pac_hotkey}")
            } else {
                format!("Point and Chat   {pac_hotkey}")
            },
            is_separator: false,
            is_enabled: true,
        });
        self.actions.push(MacTrayAction {
            id: tray_action_ids::SHOW_FABUSHI.to_string(),
            title: if is_zh {
                "显示 Fabushi 主窗口".to_string()
            } else {
                "Show Fabushi".to_string()
            },
            is_separator: false,
            is_enabled: true,
        });
        self.actions.push(MacTrayAction {
            id: tray_action_ids::OPEN_REMOTE_COMPUTERS.to_string(),
            title: if is_zh {
                "打开 Fabushi 远程控制".to_string()
            } else {
                "Open Fabushi Remote".to_string()
            },
            is_separator: false,
            is_enabled: true,
        });
        self.actions.push(MacTrayAction {
            id: tray_action_ids::DISCONNECT_ALL.to_string(),
            title: if is_zh {
                "断开所有远控".to_string()
            } else {
                "Disconnect All Remote Control".to_string()
            },
            is_separator: false,
            is_enabled: self.controlled_count > 0,
        });
        self.actions.push(MacTrayAction {
            id: String::new(),
            title: String::new(),
            is_separator: true,
            is_enabled: false,
        });
        self.actions.push(MacTrayAction {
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

        let formatted_id = format_assist_id_display(&self.assist_id);
        let assist_label = if is_zh {
            format!("复制协助码 ({formatted_id})")
        } else {
            format!("Copy Assist ID & Code ({formatted_id})")
        };
        self.actions.push(MacTrayAction {
            id: tray_action_ids::COPY_ASSIST.to_string(),
            title: assist_label,
            is_separator: false,
            is_enabled: !self.assist_id.trim().is_empty(),
        });
        self.actions.push(MacTrayAction {
            id: String::new(),
            title: String::new(),
            is_separator: true,
            is_enabled: false,
        });
        self.actions.push(MacTrayAction {
            id: tray_action_ids::QUIT.to_string(),
            title: if is_zh {
                "退出 Fabushi".to_string()
            } else {
                "Quit Fabushi".to_string()
            },
            is_separator: false,
            is_enabled: true,
        });

        if self.has_icon {
            self.sync_native_tray();
        }
    }

    /// Returns a process-wide notifier woken whenever a native macOS tray menu item is clicked.
    pub fn action_notify() -> std::sync::Arc<tokio::sync::Notify> {
        static NOTIFY: std::sync::OnceLock<std::sync::Arc<tokio::sync::Notify>> =
            std::sync::OnceLock::new();
        std::sync::Arc::clone(
            NOTIFY.get_or_init(|| std::sync::Arc::new(tokio::sync::Notify::new())),
        )
    }

    /// Atomically updates both remote-control status and Quick Connect online devices,
    /// rebuilding the menu and syncing native AppKit `NSStatusItem` at most once when changed.
    #[allow(clippy::too_many_arguments)]
    pub fn set_remote_control_state_and_devices(
        &mut self,
        is_online: bool,
        controlled_count: usize,
        controlled_by_ai: bool,
        allow_remote_control: bool,
        assist_id: impl Into<String>,
        assist_code: Option<String>,
        lang: &str,
        devices: Vec<TrayQuickDevice>,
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
            && self.online_devices == devices
        {
            return;
        }
        self.is_online = is_online;
        self.controlled_count = controlled_count;
        self.controlled_by_ai = controlled_by_ai;
        self.allow_remote_control = allow_remote_control;
        self.assist_id = assist_id;
        self.assist_code = assist_code;
        self.online_devices = devices;
        self.configure_fabushi_remote_menu(lang);
    }

    /// Updates online/controlled/assist telemetry and refreshes native macOS status bar item + menu
    /// only when state actually changed (or menu has not yet been populated).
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

    /// Computes concise status bar title and tooltip reflecting online/controlled/paused/unread state.
    pub fn status_bar_title_and_tooltip(&self) -> (String, String) {
        let is_zh = self.language_id.starts_with("zh");
        let title = if self.controlled_count > 0 {
            if self.controlled_by_ai {
                if is_zh {
                    format!("AI被控({})", self.controlled_count)
                } else {
                    format!("AI Ctrl({})", self.controlled_count)
                }
            } else if is_zh {
                format!("被控({})", self.controlled_count)
            } else {
                format!("Ctrl({})", self.controlled_count)
            }
        } else if self.unread_count > 0 {
            format!("{}", self.unread_count)
        } else {
            String::new()
        };

        let tooltip = if self.controlled_count > 0 {
            if is_zh {
                format!(
                    "Fabushi - 本机正在被 {} 个远程会话控制",
                    self.controlled_count
                )
            } else {
                format!(
                    "Fabushi - Controlled by {} active session(s)",
                    self.controlled_count
                )
            }
        } else if !self.allow_remote_control {
            if is_zh {
                "Fabushi - 远控已暂停".to_string()
            } else {
                "Fabushi - Remote Paused".to_string()
            }
        } else if self.is_online {
            if is_zh {
                "Fabushi - 在线 · 远控服务就绪".to_string()
            } else {
                "Fabushi - Online · Remote Ready".to_string()
            }
        } else if is_zh {
            "Fabushi - 离线".to_string()
        } else {
            "Fabushi - Offline".to_string()
        };

        (title, tooltip)
    }

    /// Formats the clipboard string for "Copy Assist ID & Code".
    pub fn formatted_assist_clipboard_text(&self) -> String {
        let id = format_assist_id_display(&self.assist_id);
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

    /// Polls any queued action triggered from the native macOS `NSMenuItem` callback.
    pub fn poll_native_action(&mut self) -> Option<String> {
        #[cfg(target_os = "macos")]
        {
            if let Some(id) = mac_native::pop_pending_action() {
                self.last_action_triggered = Some(id.clone());
                return Some(id);
            }
        }
        None
    }

    fn sync_native_tray(&mut self) {
        #[cfg(target_os = "macos")]
        {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};

            let (title, tooltip) = self.status_bar_title_and_tooltip();
            let is_zh = self.language_id.starts_with("zh");
            let controlled = self.controlled_count > 0;
            let ready = self.allow_remote_control && self.is_online;

            let mut h = DefaultHasher::new();
            title.hash(&mut h);
            tooltip.hash(&mut h);
            controlled.hash(&mut h);
            ready.hash(&mut h);
            is_zh.hash(&mut h);
            self.actions.len().hash(&mut h);
            for act in &self.actions {
                act.id.hash(&mut h);
                act.title.hash(&mut h);
                act.is_separator.hash(&mut h);
                act.is_enabled.hash(&mut h);
            }
            self.online_devices.len().hash(&mut h);
            for dev in &self.online_devices {
                dev.node_id.hash(&mut h);
                dev.display_name.hash(&mut h);
                dev.transport_label.hash(&mut h);
            }
            let fp = h.finish();
            if self.native_slot_id != 0 && self.last_native_sync_fingerprint == Some(fp) {
                return;
            }
            self.last_native_sync_fingerprint = Some(fp);
            mac_native::sync_status_item(
                &mut self.native_slot_id,
                &title,
                &tooltip,
                controlled,
                ready,
                is_zh,
                &self.actions,
                &self.online_devices,
            );
        }
    }
}

impl Default for TrayMacMac {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
mod mac_native {
    use super::{MacTrayAction, TrayQuickDevice, tray_action_ids};
    use objc::declare::ClassDecl;
    use objc::rc::autoreleasepool;
    use objc::runtime::{BOOL, Class, NO, Object, Sel, YES};
    use objc::{msg_send, sel, sel_impl};
    use parking_lot::Mutex;
    use std::collections::{HashMap, VecDeque};
    use std::ffi::c_void;
    use std::sync::Once;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    static NEXT_SLOT_ID: AtomicU64 = AtomicU64::new(1);
    static INIT_TARGET_CLASS: Once = Once::new();
    static TARGET_INSTANCE_PTR: AtomicU64 = AtomicU64::new(0);
    static STATUS_ITEMS: Mutex<Option<HashMap<u64, usize>>> = Mutex::new(None);
    static TAG_TO_ACTION: Mutex<Option<Vec<String>>> = Mutex::new(None);
    static PENDING_ACTIONS: Mutex<Option<VecDeque<String>>> = Mutex::new(None);

    fn native_allowed() -> bool {
        !cfg!(test) && std::env::var_os("GPUI_OFFLINE_TEST").is_none()
    }

    extern "C" fn on_tray_menu_item(_this: &Object, _cmd: Sel, sender: *mut Object) {
        if sender.is_null() {
            return;
        }
        unsafe {
            let tag: isize = msg_send![sender, tag];
            if tag < 0 {
                return;
            }
            let idx = tag as usize;
            let action_id = {
                let guard = TAG_TO_ACTION.lock();
                guard.as_ref().and_then(|v| v.get(idx).cloned())
            };
            if let Some(id) = action_id {
                let mut q = PENDING_ACTIONS.lock();
                q.get_or_insert_with(VecDeque::new).push_back(id);
                drop(q);
                super::TrayMacMac::action_notify().notify_one();
            }
        }
    }

    unsafe fn ensure_target_instance() -> *mut Object {
        INIT_TARGET_CLASS.call_once(|| unsafe {
            if let Some(ns_object) = Class::get("NSObject") {
                if let Some(mut decl) = ClassDecl::new("FabushiTrayMenuTarget", ns_object) {
                    decl.add_method(
                        sel!(onTrayMenuItem:),
                        on_tray_menu_item as extern "C" fn(&Object, Sel, *mut Object),
                    );
                    let cls = decl.register();
                    let inst: *mut Object = msg_send![cls, new];
                    TARGET_INSTANCE_PTR.store(inst as usize as u64, Ordering::SeqCst);
                } else if let Some(existing) = Class::get("FabushiTrayMenuTarget") {
                    let inst: *mut Object = msg_send![existing, new];
                    TARGET_INSTANCE_PTR.store(inst as usize as u64, Ordering::SeqCst);
                }
            }
        });
        TARGET_INSTANCE_PTR.load(Ordering::SeqCst) as usize as *mut Object
    }

    unsafe fn ns_string(s: &str) -> *mut Object {
        let Some(cls) = Class::get("NSString") else {
            return std::ptr::null_mut();
        };
        unsafe {
            let alloc: *mut Object = msg_send![cls, alloc];
            if alloc.is_null() {
                return std::ptr::null_mut();
            }
            let bytes = s.as_ptr() as *const c_void;
            let obj: *mut Object =
                msg_send![alloc, initWithBytes:bytes length:s.len() encoding:4usize];
            let _: *mut Object = msg_send![obj, autorelease];
            obj
        }
    }

    unsafe fn make_template_status_image(controlled: bool, ready: bool) -> *mut Object {
        let Some(ns_image) = Class::get("NSImage") else {
            return std::ptr::null_mut();
        };
        unsafe {
            let responds: BOOL = msg_send![
                ns_image,
                respondsToSelector: sel!(imageWithSystemSymbolName:accessibilityDescription:)
            ];
            if responds == NO {
                return std::ptr::null_mut();
            }
            let symbol_name = if controlled {
                "dot.radiowaves.left.and.right"
            } else if ready {
                "desktopcomputer"
            } else {
                "desktopcomputer.trianglebadge.exclamationmark"
            };
            let ns_sym = ns_string(symbol_name);
            let ns_desc = ns_string("Fabushi Remote");
            let mut img: *mut Object = msg_send![
                ns_image,
                imageWithSystemSymbolName: ns_sym
                accessibilityDescription: ns_desc
            ];
            if img.is_null() {
                let fallback = ns_string("desktopcomputer");
                img = msg_send![
                    ns_image,
                    imageWithSystemSymbolName: fallback
                    accessibilityDescription: ns_desc
                ];
            }
            if !img.is_null() {
                let _: () = msg_send![img, setTemplate: YES];
            }
            img
        }
    }

    unsafe fn is_main_thread_with_appkit() -> bool {
        let Some(ns_thread) = Class::get("NSThread") else {
            return false;
        };
        unsafe {
            let is_main: BOOL = msg_send![ns_thread, isMainThread];
            if is_main == NO {
                return false;
            }
            let Some(ns_app) = Class::get("NSApplication") else {
                return false;
            };
            let shared: *mut Object = msg_send![ns_app, sharedApplication];
            !shared.is_null()
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync_status_item(
        slot_id: &mut u64,
        compact_badge: &str,
        tooltip: &str,
        controlled: bool,
        ready: bool,
        is_zh: bool,
        actions: &[MacTrayAction],
        online_devices: &[TrayQuickDevice],
    ) {
        if !native_allowed() {
            return;
        }
        unsafe {
            if !is_main_thread_with_appkit() {
                return;
            }
            autoreleasepool(|| {
                let Some(ns_status_bar) = Class::get("NSStatusBar") else {
                    return;
                };
                let bar: *mut Object = msg_send![ns_status_bar, systemStatusBar];
                if bar.is_null() {
                    return;
                }

                let item_ptr: *mut Object = {
                    let mut map_guard = STATUS_ITEMS.lock();
                    let map = map_guard.get_or_insert_with(HashMap::new);
                    if *slot_id != 0 {
                        if let Some(&ptr) = map.get(slot_id) {
                            ptr as *mut Object
                        } else {
                            let item: *mut Object = msg_send![bar, statusItemWithLength: -1.0f64];
                            if item.is_null() {
                                return;
                            }
                            let _: *mut Object = msg_send![item, retain];
                            map.insert(*slot_id, item as usize);
                            item
                        }
                    } else {
                        let new_id = NEXT_SLOT_ID.fetch_add(1, Ordering::Relaxed);
                        let item: *mut Object = msg_send![bar, statusItemWithLength: -1.0f64];
                        if item.is_null() {
                            return;
                        }
                        let _: *mut Object = msg_send![item, retain];
                        *slot_id = new_id;
                        map.insert(new_id, item as usize);
                        item
                    }
                };

                let button: *mut Object = msg_send![item_ptr, button];
                if !button.is_null() {
                    let template_img = make_template_status_image(controlled, ready);
                    if !template_img.is_null() {
                        let _: () = msg_send![button, setImage: template_img];
                        let title_text = if compact_badge.is_empty() {
                            String::new()
                        } else {
                            format!(" {compact_badge}")
                        };
                        let ns_title = ns_string(&title_text);
                        if !ns_title.is_null() {
                            let _: () = msg_send![button, setTitle: ns_title];
                        }
                        // NSImageOnly (1) when no badge text, NSImageLeft (2) when compact badge is shown.
                        let pos: usize = if compact_badge.is_empty() { 1 } else { 2 };
                        let _: () = msg_send![button, setImagePosition: pos];
                    } else {
                        let fallback_title = if compact_badge.is_empty() {
                            "Fabushi".to_string()
                        } else {
                            format!("Fabushi · {compact_badge}")
                        };
                        let ns_title = ns_string(&fallback_title);
                        if !ns_title.is_null() {
                            let _: () = msg_send![button, setTitle: ns_title];
                        }
                    }
                    let ns_tip = ns_string(tooltip);
                    if !ns_tip.is_null() {
                        let _: () = msg_send![button, setToolTip: ns_tip];
                    }
                }

                let Some(ns_menu_cls) = Class::get("NSMenu") else {
                    return;
                };
                let Some(ns_item_cls) = Class::get("NSMenuItem") else {
                    return;
                };

                let menu: *mut Object = msg_send![ns_menu_cls, new];
                if menu.is_null() {
                    return;
                }
                let _: () = msg_send![menu, setAutoenablesItems: NO];

                let target = ensure_target_instance();
                let mut tag_map = Vec::with_capacity(actions.len() + online_devices.len());
                let mut inserted_devices_submenu = false;

                for act in actions {
                    if act.is_separator {
                        let sep: *mut Object = msg_send![ns_item_cls, separatorItem];
                        if !sep.is_null() {
                            let _: () = msg_send![menu, addItem: sep];
                        }
                        continue;
                    }
                    let tag_idx = tag_map.len();
                    tag_map.push(act.id.clone());

                    let item_title = ns_string(&act.title);
                    let empty_key = ns_string("");
                    let mi: *mut Object = msg_send![ns_item_cls, alloc];
                    let mi: *mut Object = msg_send![
                        mi,
                        initWithTitle: item_title
                        action: sel!(onTrayMenuItem:)
                        keyEquivalent: empty_key
                    ];
                    if !mi.is_null() {
                        if !target.is_null() {
                            let _: () = msg_send![mi, setTarget: target];
                        }
                        let _: () = msg_send![mi, setTag: tag_idx as isize];
                        let enabled_flag: BOOL = if act.is_enabled { YES } else { NO };
                        let _: () = msg_send![mi, setEnabled: enabled_flag];
                        let _: () = msg_send![menu, addItem: mi];
                        let _: () = msg_send![mi, release];
                    }

                    // Insert Quick Connect online devices submenu right after Open Fabushi Remote.
                    if !inserted_devices_submenu
                        && act.id == tray_action_ids::OPEN_REMOTE_COMPUTERS
                        && !online_devices.is_empty()
                    {
                        inserted_devices_submenu = true;
                        let sub_title = ns_string(if is_zh {
                            "快速连接在线设备"
                        } else {
                            "Quick Connect Devices"
                        });
                        let empty_k = ns_string("");
                        let parent_mi: *mut Object = msg_send![ns_item_cls, alloc];
                        let parent_mi: *mut Object = msg_send![
                            parent_mi,
                            initWithTitle: sub_title
                            action: Sel::from_ptr(std::ptr::null())
                            keyEquivalent: empty_k
                        ];
                        let submenu: *mut Object = msg_send![ns_menu_cls, new];
                        if !parent_mi.is_null() && !submenu.is_null() {
                            let _: () = msg_send![submenu, setAutoenablesItems: NO];
                            for dev in online_devices {
                                let dev_tag = tag_map.len();
                                tag_map.push(format!(
                                    "{}{}",
                                    tray_action_ids::CONNECT_DEVICE_PREFIX,
                                    dev.node_id
                                ));
                                let label = if dev.transport_label.trim().is_empty() {
                                    format!("● {}", dev.display_name)
                                } else {
                                    format!("● {} ({})", dev.display_name, dev.transport_label)
                                };
                                let ns_lbl = ns_string(&label);
                                let dev_mi: *mut Object = msg_send![ns_item_cls, alloc];
                                let dev_mi: *mut Object = msg_send![
                                    dev_mi,
                                    initWithTitle: ns_lbl
                                    action: sel!(onTrayMenuItem:)
                                    keyEquivalent: empty_k
                                ];
                                if !dev_mi.is_null() {
                                    if !target.is_null() {
                                        let _: () = msg_send![dev_mi, setTarget: target];
                                    }
                                    let _: () = msg_send![dev_mi, setTag: dev_tag as isize];
                                    let _: () = msg_send![dev_mi, setEnabled: YES];
                                    let _: () = msg_send![submenu, addItem: dev_mi];
                                    let _: () = msg_send![dev_mi, release];
                                }
                            }
                            let _: () = msg_send![parent_mi, setSubmenu: submenu];
                            let _: () = msg_send![menu, addItem: parent_mi];
                            let _: () = msg_send![submenu, release];
                            let _: () = msg_send![parent_mi, release];
                        }
                    }
                }

                *TAG_TO_ACTION.lock() = Some(tag_map);
                let _: () = msg_send![item_ptr, setMenu: menu];
                let _: () = msg_send![menu, release];
            });
        }
    }

    pub fn destroy_status_item(slot_id: &mut u64) {
        let id = *slot_id;
        *slot_id = 0;
        if id == 0 || !native_allowed() {
            return;
        }
        let ptr_opt = {
            let mut guard = STATUS_ITEMS.lock();
            guard.as_mut().and_then(|map| map.remove(&id))
        };
        let Some(ptr_val) = ptr_opt else {
            return;
        };
        unsafe {
            if !is_main_thread_with_appkit() {
                return;
            }
            autoreleasepool(|| {
                if let Some(ns_status_bar) = Class::get("NSStatusBar") {
                    let bar: *mut Object = msg_send![ns_status_bar, systemStatusBar];
                    let item = ptr_val as *mut Object;
                    if !bar.is_null() && !item.is_null() {
                        let _: () = msg_send![bar, removeStatusItem: item];
                        let _: () = msg_send![item, release];
                    }
                }
            });
        }
    }

    pub fn pop_pending_action() -> Option<String> {
        if !native_allowed() {
            return None;
        }
        let mut guard = PENDING_ACTIONS.lock();
        guard.as_mut().and_then(|q| q.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tray_mac_paused_status_open_remote_and_quick_connect_devices() {
        let mut tray = TrayMacMac::new();
        tray.set_remote_control_status(
            true,
            0,
            false,
            false,
            "482910375",
            Some("Pass2026".to_string()),
            "zh-CN",
        );
        assert!(tray.actions.iter().any(|a| a.title.contains("远控已暂停")));
        assert!(tray
            .actions
            .iter()
            .any(|a| a.id == tray_action_ids::POINT_AND_CHAT
                && a.is_enabled
                && a.title.contains("指向提问")
                && a.title.contains("⌥Space")));
        assert!(tray.trigger_action(tray_action_ids::POINT_AND_CHAT).unwrap());
        assert!(tray
            .actions
            .iter()
            .any(|a| a.id == tray_action_ids::OPEN_REMOTE_COMPUTERS && a.is_enabled));
        let (badge, tooltip) = tray.status_bar_title_and_tooltip();
        assert!(badge.is_empty());
        assert!(tooltip.contains("远控已暂停"));

        tray.set_online_quick_devices(vec![TrayQuickDevice {
            node_id: "local:1:studio".to_string(),
            display_name: "Studio Mac".to_string(),
            transport_label: "P2P 8ms".to_string(),
        }]);
        assert!(tray.trigger_action("connect_device:local:1:studio").unwrap());
        assert_eq!(
            tray.last_action_triggered.as_deref(),
            Some("connect_device:local:1:studio")
        );
    }
}
