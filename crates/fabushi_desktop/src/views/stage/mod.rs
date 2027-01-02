//! Module definitions for `crates/fabushi_desktop/src/views/stage`

pub mod history;
pub mod history_drag_area;
pub mod history_streamed_drafts;
pub mod history_translation;
pub mod history_unread_things;
pub mod history_view_highlight_manager;
pub mod history_view_pull_to_next_channel;
pub mod layout;
pub mod view;
pub mod media;
pub use media::*;
pub mod cards;
pub use cards::*;

pub mod history_element;

pub mod pinned_bar;

pub use history_element::*;
pub use pinned_bar::*;
pub mod reactions;
pub use reactions::*;
pub use fabushi_desktop_ui::entities;
pub use entities::*;
pub use fabushi_desktop_ui::rich_meta;
pub use rich_meta::*;
pub use fabushi_desktop_ui::entities_render;
pub use entities_render::*;
pub mod wallpaper;
pub mod document_contact_cards;
pub mod cards_media;
pub mod cards_interactive;
pub mod stage_bars;
pub mod stage_context_menu;
pub mod stage_bubble;
pub mod media_viewer_ui;
pub mod stage_demo_fixtures;
pub mod stage_message_ops;
pub mod stage_action_handlers;
pub use fabushi_desktop_ui::openbot_stage_chrome;
pub mod audio_player_bar;
pub use audio_player_bar::{AudioBarTrack, AudioPlayerBarAction, GlobalAudioPlayerBar};
pub use fabushi_desktop_ui::selectable_text;
pub use selectable_text::*;
pub use fabushi_desktop_ui::syntax_diff_render;
pub mod session_hud;
pub mod activity_capsule;
