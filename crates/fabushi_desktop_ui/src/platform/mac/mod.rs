//! Module definitions for `crates/fabushi_desktop/src/platform/mac`

pub mod file_dialog_mac;
pub mod macos_permissions_drag;
pub mod notifications_manager_mac_un;
pub mod tray_mac;
pub mod webauthn_mac;

pub use notifications_manager_mac_un::{
    MacNotificationPayload, NotificationsManagerMacUnMac, UNInFlightRequest, UNNotificationAction,
    UNNotificationParsed,
};
pub type MacNotificationManager = NotificationsManagerMacUnMac;
pub use tray_mac::TrayMacMac;
pub use webauthn_mac::WebauthnMacMac;
