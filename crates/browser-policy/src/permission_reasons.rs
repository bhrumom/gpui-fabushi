//! Canonical browser permission-prompt and device-chooser reason taxonomy shared across
//! `apps/browser-engine` (CEF), `crates/bot-browser`, `crates/fabushi_harness`, and Desktop UI.
//!
//! Pure, offline, `#![deny(unsafe_code)]`, and `wasm32`-safe. Every one of the 18 variants
//! represents a user-owned browser permission prompt, hardware device chooser, or manual control
//! transfer that an AI agent must NEVER bypass or auto-grant.

use serde::{Deserialize, Serialize};

/// Fine-grained browser permission prompt / hardware device chooser / user-control reason key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserPermissionPromptReason {
    Notifications,
    Location,
    Camera,
    Microphone,
    PanTiltZoomMicrophone,
    Midi,
    Bluetooth,
    Usb,
    Serial,
    Hid,
    ProtocolHandler,
    Clipboard,
    LocalNetworkAccess,
    StorageAccess,
    WindowManagement,
    LocalFonts,
    PermissionPrompt,
    ManualTakeover,
}

impl BrowserPermissionPromptReason {
    /// All 18 canonical browser permission / device-chooser / takeover reason variants.
    pub const ALL: [Self; 18] = [
        Self::Notifications,
        Self::Location,
        Self::Camera,
        Self::Microphone,
        Self::PanTiltZoomMicrophone,
        Self::Midi,
        Self::Bluetooth,
        Self::Usb,
        Self::Serial,
        Self::Hid,
        Self::ProtocolHandler,
        Self::Clipboard,
        Self::LocalNetworkAccess,
        Self::StorageAccess,
        Self::WindowManagement,
        Self::LocalFonts,
        Self::PermissionPrompt,
        Self::ManualTakeover,
    ];

    /// Stable machine-readable snake_case reason key.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Notifications => "notifications",
            Self::Location => "location",
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::PanTiltZoomMicrophone => "pan_tilt_zoom_microphone",
            Self::Midi => "midi",
            Self::Bluetooth => "bluetooth",
            Self::Usb => "usb",
            Self::Serial => "serial",
            Self::Hid => "hid",
            Self::ProtocolHandler => "protocol_handler",
            Self::Clipboard => "clipboard",
            Self::LocalNetworkAccess => "local_network_access",
            Self::StorageAccess => "storage_access",
            Self::WindowManagement => "window_management",
            Self::LocalFonts => "local_fonts",
            Self::PermissionPrompt => "permission_prompt",
            Self::ManualTakeover => "manual_takeover",
        }
    }

    /// Parses one of the 18 canonical snake_case reason keys (trimmed, ASCII case-insensitive).
    pub fn from_key(key: &str) -> Option<Self> {
        let normalized = key.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "notifications" => Some(Self::Notifications),
            "location" => Some(Self::Location),
            "camera" => Some(Self::Camera),
            "microphone" => Some(Self::Microphone),
            "pan_tilt_zoom_microphone" => Some(Self::PanTiltZoomMicrophone),
            "midi" => Some(Self::Midi),
            "bluetooth" => Some(Self::Bluetooth),
            "usb" => Some(Self::Usb),
            "serial" => Some(Self::Serial),
            "hid" => Some(Self::Hid),
            "protocol_handler" => Some(Self::ProtocolHandler),
            "clipboard" => Some(Self::Clipboard),
            "local_network_access" => Some(Self::LocalNetworkAccess),
            "storage_access" => Some(Self::StorageAccess),
            "window_management" => Some(Self::WindowManagement),
            "local_fonts" => Some(Self::LocalFonts),
            "permission_prompt" => Some(Self::PermissionPrompt),
            "manual_takeover" => Some(Self::ManualTakeover),
            _ => None,
        }
    }

    /// Parses either a canonical key or a common W3C / Chromium / CEF permission or device alias
    /// (e.g. `"geolocation"`, `"clipboard-read"`, `"camera-pan-tilt-zoom"`, `"midi-sysex"`,
    /// `"webusb"`, `"webbluetooth"`, `"local-network"`, `"top-level-storage-access"`).
    pub fn from_alias(raw: &str) -> Option<Self> {
        if let Some(exact) = Self::from_key(raw) {
            return Some(exact);
        }
        let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
        if let Some(exact) = Self::from_key(&normalized) {
            return Some(exact);
        }
        match normalized.as_str() {
            "notification" => Some(Self::Notifications),
            "geolocation" => Some(Self::Location),
            "camera_stream" | "mediastream_camera" | "video_capture" => Some(Self::Camera),
            "mic" | "mic_stream" | "mediastream_mic" | "audio_capture" => Some(Self::Microphone),
            "camera_pan_tilt_zoom" | "pan_tilt_zoom" | "ptz" => Some(Self::PanTiltZoomMicrophone),
            "midi_sysex" => Some(Self::Midi),
            "webbluetooth" | "bluetooth_guard" | "bluetooth_scanning" => Some(Self::Bluetooth),
            "webusb" | "usb_guard" => Some(Self::Usb),
            "webserial" | "serial_guard" => Some(Self::Serial),
            "webhid" | "hid_guard" => Some(Self::Hid),
            "register_protocol_handler" | "protocol_handlers" => Some(Self::ProtocolHandler),
            "clipboard_read" | "clipboard_write" | "clipboard_read_write" | "clipboard_sanitized_write" => {
                Some(Self::Clipboard)
            }
            "local_network" | "loopback_network" | "private_network_access" => {
                Some(Self::LocalNetworkAccess)
            }
            "top_level_storage_access" => Some(Self::StorageAccess),
            "window_placement" => Some(Self::WindowManagement),
            "local_font_access" | "fonts" => Some(Self::LocalFonts),
            "user_takeover" | "human_takeover" => Some(Self::ManualTakeover),
            _ => None,
        }
    }

    /// Whether this reason corresponds to a hardware device/port chooser dialog.
    pub const fn is_device_chooser(self) -> bool {
        matches!(self, Self::Bluetooth | Self::Usb | Self::Serial | Self::Hid)
    }

    /// Whether this reason mandates user ownership of the TaskSpace / tab.
    pub const fn requires_user_control(self) -> bool {
        true
    }

    /// Localized concise label for Fabushi Desktop banners and TaskSpace overlays.
    pub const fn display_label(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Notifications, true) => "通知权限",
            (Self::Notifications, false) => "Notifications",
            (Self::Location, true) => "位置信息",
            (Self::Location, false) => "Location access",
            (Self::Camera, true) => "摄像头",
            (Self::Camera, false) => "Camera access",
            (Self::Microphone, true) => "麦克风",
            (Self::Microphone, false) => "Microphone access",
            (Self::PanTiltZoomMicrophone, true) => "摄像头云台与麦克风",
            (Self::PanTiltZoomMicrophone, false) => "Camera PTZ & microphone",
            (Self::Midi, true) => "MIDI 设备",
            (Self::Midi, false) => "MIDI device access",
            (Self::Bluetooth, true) => "蓝牙设备选择",
            (Self::Bluetooth, false) => "Bluetooth device chooser",
            (Self::Usb, true) => "USB 设备选择",
            (Self::Usb, false) => "USB device chooser",
            (Self::Serial, true) => "串口设备选择",
            (Self::Serial, false) => "Serial port chooser",
            (Self::Hid, true) => "HID 设备选择",
            (Self::Hid, false) => "HID device chooser",
            (Self::ProtocolHandler, true) => "协议处理器注册",
            (Self::ProtocolHandler, false) => "Protocol handler registration",
            (Self::Clipboard, true) => "剪贴板权限",
            (Self::Clipboard, false) => "Clipboard access",
            (Self::LocalNetworkAccess, true) => "本地网络访问",
            (Self::LocalNetworkAccess, false) => "Local network access",
            (Self::StorageAccess, true) => "跨站存储访问",
            (Self::StorageAccess, false) => "Storage access",
            (Self::WindowManagement, true) => "窗口管理权限",
            (Self::WindowManagement, false) => "Window management",
            (Self::LocalFonts, true) => "本地字体访问",
            (Self::LocalFonts, false) => "Local font access",
            (Self::PermissionPrompt, true) => "浏览器权限弹窗",
            (Self::PermissionPrompt, false) => "Browser permission prompt",
            (Self::ManualTakeover, true) => "用户手动接管",
            (Self::ManualTakeover, false) => "User in control",
        }
    }

    /// Actionable, neutral agent guidance explaining why control transferred to the user and
    /// how to wait safely for user confirmation before resuming in Fabushi.
    pub const fn agent_guidance(self) -> &'static str {
        match self {
            Self::Notifications => {
                "A browser permission prompt for notifications has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to respond and confirm before resuming."
            }
            Self::Location => {
                "A browser permission prompt for location access has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to respond and confirm before resuming."
            }
            Self::Camera => {
                "A browser permission prompt for camera access has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to respond and confirm before resuming."
            }
            Self::Microphone => {
                "A browser permission prompt for microphone access has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to respond and confirm before resuming."
            }
            Self::PanTiltZoomMicrophone => {
                "A browser permission prompt for camera pan/tilt/zoom control and microphone access has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to respond and confirm before resuming."
            }
            Self::Midi => {
                "A browser permission prompt for MIDI device access has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to respond and confirm before resuming."
            }
            Self::Bluetooth => {
                "A browser device chooser for Bluetooth has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the chooser; wait for the user to select or cancel and confirm before resuming."
            }
            Self::Usb => {
                "A browser device chooser for USB has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the chooser; wait for the user to select or cancel and confirm before resuming."
            }
            Self::Serial => {
                "A browser port chooser for serial access has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the chooser; wait for the user to select or cancel and confirm before resuming."
            }
            Self::Hid => {
                "A browser device chooser for HID has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the chooser; wait for the user to select or cancel and confirm before resuming."
            }
            Self::ProtocolHandler => {
                "A browser permission prompt for protocol handler registration has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to respond and confirm before resuming."
            }
            Self::Clipboard => {
                "A browser permission prompt for clipboard access has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to respond and confirm before resuming."
            }
            Self::LocalNetworkAccess => {
                "A browser permission prompt for local network access has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to respond and confirm before resuming."
            }
            Self::StorageAccess => {
                "A browser permission prompt for storage access has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to respond and confirm before resuming."
            }
            Self::WindowManagement => {
                "A browser permission prompt for window management has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to respond and confirm before resuming."
            }
            Self::LocalFonts => {
                "A browser permission prompt for local font access has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to respond and confirm before resuming."
            }
            Self::PermissionPrompt => {
                "A browser permission prompt or device chooser has appeared. The user now controls this Fabushi TaskSpace. Do not retry or bypass the prompt; wait for the user to handle it and confirm before resuming."
            }
            Self::ManualTakeover => {
                "Control of this Fabushi TaskSpace is currently with the user. This is a hard stop: do not retry browser commands or reclaim control on your own; wait until the user explicitly asks you to resume."
            }
        }
    }
}

impl std::fmt::Display for BrowserPermissionPromptReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_key())
    }
}

impl std::str::FromStr for BrowserPermissionPromptReason {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_key(s)
            .ok_or_else(|| format!("Unknown browser permission prompt reason key: '{s}'"))
    }
}
