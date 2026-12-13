//! Module definitions for `crates/gpui_telegram_desktop/src/views/settings/sections`

pub mod openbot_providers_catalog;
pub mod settings_active_sessions;
pub mod settings_advanced;
pub mod settings_ai_providers;
pub mod settings_billing;
pub mod settings_blocked_peers;
pub mod settings_browser;
pub mod settings_browser_profiles;
pub mod settings_business;
pub mod settings_calls;
pub mod settings_chat;
pub mod settings_computers;
pub mod settings_credits;
pub mod settings_folders;
pub mod settings_global_ttl;
pub mod settings_information;
pub mod settings_local_passcode;
pub mod settings_local_storage;
pub mod settings_main;
pub mod settings_notifications;
pub mod settings_notifications_reactions;
pub mod settings_notifications_type;
pub mod settings_passkeys;
pub mod settings_plugins;
pub mod settings_premium;
pub mod settings_privacy_security;
pub mod settings_shortcuts;
pub mod settings_websites;

pub use settings_active_sessions::SettingsActiveSessionsSections;
pub use settings_advanced::SettingsAdvancedSections;
pub use settings_ai_providers::{
    AiPresetCategory, AiProviderField, AiProvidersTab, SettingsAiProvidersEvent,
    SettingsAiProvidersSections,
};
pub use settings_billing::{
    BillingCenterEvent, BillingCenterTab, SettingsBillingSections,
};
pub use settings_blocked_peers::SettingsBlockedPeersSections;
pub use settings_browser::{
    BrowserSettingsSnapshot, BrowserSyncStatusSnapshot, SettingsBrowserEvent,
    SettingsBrowserInputField, SettingsBrowserSections,
};
pub use settings_business::SettingsBusinessSections;
pub use settings_calls::SettingsCallsSections;
pub use settings_chat::SettingsChatSections;
pub use settings_computers::{
    AssistInputField, CloudFormField, McpClientPreset, SettingsComputersEvent,
    SettingsComputersPage, SettingsComputersSections, SettingsComputersTab,
    build_mcp_client_config_json, format_assist_id_display, is_valid_custom_assist_code,
};
pub use settings_credits::SettingsCreditsSections;
pub use settings_folders::SettingsFoldersSections;
pub use settings_global_ttl::SettingsGlobalTtlSections;
pub use settings_information::SettingsInformationSections;
pub use settings_local_passcode::SettingsLocalPasscodeSections;
pub use settings_local_storage::SettingsLocalStorageSections;
pub use settings_main::SettingsMainSections;
pub use settings_notifications::SettingsNotificationsSections;
pub use settings_notifications_reactions::SettingsNotificationsReactionsSections;
pub use settings_notifications_type::SettingsNotificationsTypeSections;
pub use settings_passkeys::{
    PasskeyRegisterRequest, PasskeySettingsInputField, PasskeyUpgradeRequest,
    SettingsPasskeysSections,
};
pub use settings_plugins::{
    SettingsAppItem, SettingsAssistantItem, SettingsMcpItem, SettingsPluginItem,
    SettingsPluginsEvent, SettingsPluginsSections, SettingsPluginsSnapshot, SettingsSkillItem,
};
pub use settings_premium::SettingsPremiumSections;
pub use settings_privacy_security::{
    PendingDeviceSyncRow, SettingsPrivacySecuritySections, SettingsVaultAction, VaultCustodyStatus,
};
pub use settings_shortcuts::{PointAndChatSettingsEvent, SettingsShortcutsSections};
pub use settings_websites::SettingsWebsitesSections;
pub use settings_chat::ChatThemePreset;
pub use settings_notifications::BadgeCountType;
pub use settings_notifications_reactions::ReactionsNotifySource;
