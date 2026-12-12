//! Module definitions for `crates/gpui_telegram_desktop/src/views/settings`

pub mod business;
pub mod cloud_password;
pub mod detailed_settings_button;
pub mod network_settings;
pub mod privacy_settings;
pub mod profile_settings;
pub mod sections;
pub mod settings_builder;
pub mod settings_codes;
pub mod settings_common;
pub mod settings_common_session;
pub mod settings_credits_graphics;
pub mod settings_experimental;
pub mod settings_faq_suggestions;
pub mod settings_intro;
pub mod settings_key_navigation;
pub mod settings_notifications_common;
pub mod settings_power_saving;
pub mod settings_privacy_controllers;
pub mod settings_recent_searches;
pub mod settings_router;
pub mod settings_router_observers;
pub mod settings_router_render;
pub mod settings_scale_preview;
pub mod settings_search;
pub mod settings_theme_ui;
pub mod settings_type;
pub mod storage_settings;
pub mod workspace_pages_a;
pub mod workspace_pages_b;
pub mod workspace_pages_c;

pub use detailed_settings_button::DetailedSettingsButton;
pub use settings_builder::SettingsBuilder;
pub use settings_codes::SettingsCodes;
pub use settings_common::SettingsCommon;
pub use settings_common_session::SettingsCommonSession;
pub use settings_credits_graphics::SettingsCreditsGraphics;
pub use settings_experimental::SettingsExperimental;
pub use settings_faq_suggestions::SettingsFaqSuggestions;
pub use settings_intro::SettingsIntro;
pub use settings_key_navigation::SettingsKeyNavigation;
pub use settings_notifications_common::SettingsNotificationsCommon;
pub use settings_power_saving::SettingsPowerSaving;
pub use settings_privacy_controllers::SettingsPrivacyControllers;
pub use settings_recent_searches::SettingsRecentSearches;
pub use settings_router::{SettingsRouter, SettingsRouterEvent};
pub use settings_scale_preview::SettingsScalePreview;
pub use settings_search::SettingsSearch;
pub use settings_type::SettingsType;
pub use network_settings::NetworkSettingsView;
pub use privacy_settings::PrivacySettingsView;
pub use profile_settings::ProfileSettingsView;
pub use storage_settings::StorageSettingsView;
pub use settings_privacy_controllers::{PrivacyKey, PrivacyOption, PrivacyRule};
pub use settings_notifications_common::{ScreenCorner, K_MAX_NOTIFICATIONS_COUNT};
pub use settings_type::SettingsSectionType;
pub use settings_type::SettingsPluginsTab;
pub use sections::{
    SettingsAppItem, SettingsAssistantItem, SettingsMcpItem, SettingsPluginItem,
    SettingsPluginsEvent, SettingsPluginsSections, SettingsPluginsSnapshot, SettingsSkillItem,
};
pub use settings_credits_graphics::SmallBalanceSource;
