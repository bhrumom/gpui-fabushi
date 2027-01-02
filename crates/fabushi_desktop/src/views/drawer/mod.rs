//! Module definitions for `crates/fabushi_desktop/src/views/drawer`

pub mod bot;
pub mod downloads;
pub mod peer_gifts;
pub mod profile;
pub mod settings;
pub mod statistics;
pub mod userpic;


pub mod downloads_manager;
pub use downloads_manager::{
    allocate_unique_download_path, resolve_default_downloads_dir, sanitize_download_filename,
    DownloadsFilterTab, DownloadsManagerAction, DownloadsManagerView, ManagedTransferItem,
    ManagedTransferStatus, TransferDirection,
};
pub mod bot_activity_view;
pub mod bot_computer_inspector;
pub mod inspector_panels;
pub mod inspector_tabs;
pub use inspector_tabs::{
    BotCompanionTab, BotConfigFocusField, BotFusionActivityTopic, BotFusionAskCard,
    BotFusionDollarCandidate, BotFusionMcpItem, BotFusionMemoryItem, BotFusionQueueItem,
    BotFusionQueueSenderKind, BotFusionRoutineItem, BotFusionSkillItem, BotFusionSnapshot,
    BotFusionStepItem, BotFusionWorkflowItem, InspectorAction, InspectorAiModelCatalog,
    InspectorSubpage, InspectorTab, InspectorTabsView, MemberItem, MembersTabModel,
    ProfileTabModel, SharedFileItem, SharedLinkItem, SharedMediaItem, SharedMediaSubTab,
    SharedMediaTabModel, SharedVoiceItem, SettingsTabModel,
};
