//! Module definitions for `crates/fabushi_desktop/src/views/settings`

pub mod sections;
pub mod settings_power_saving;
pub mod settings_router;
pub mod settings_router_observers;
pub mod settings_router_render;
pub mod settings_search;
pub mod settings_theme_ui;
pub mod settings_type;
pub mod workspace_pages_a;
pub mod workspace_pages_b;
pub mod workspace_pages_c;

pub use settings_power_saving::SettingsPowerSaving;
pub use settings_router::{SettingsRouter, SettingsRouterEvent};
pub use settings_search::SettingsSearch;
pub use settings_type::SettingsType;
pub use settings_type::SettingsSectionType;
pub use settings_type::SettingsPluginsTab;
pub use sections::{
    SettingsAppItem, SettingsAssistantItem, SettingsMcpItem, SettingsPluginItem,
    SettingsPluginsEvent, SettingsPluginsSections, SettingsPluginsSnapshot, SettingsSkillItem,
};
