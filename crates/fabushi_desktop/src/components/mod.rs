pub mod video_viewport;
pub use fabushi_desktop_ui::components::avatar;
pub use fabushi_desktop_bots as bots;
pub mod dialog_row;
pub use fabushi_desktop_ui::components::grok_bot_avatar;
pub mod inline_keyboard;
pub use fabushi_desktop_ui::components::macos_permission_modal;
pub mod openbot_model_picker;
pub mod talk_mode_orb;
pub mod thinking_bubble;
pub mod tool_permission_dock;
pub use fabushi_desktop_ui::components::ui;
pub mod vnc_canvas;
pub mod voice_bubble_player;

pub use avatar::Avatar;
pub use video_viewport::*;
pub use dialog_row::DialogRow;
pub use grok_bot_avatar::{
    render_grok_bot_avatar, render_grok_persona_avatar, trigger_grok_avatar_bounce,
    trigger_grok_avatar_spin, GrokBotAvatarProps, GrokColorSpec, GrokMotionSpec,
    GrokPersonaState, GROK_COLOR_PALETTE,
};
pub use inline_keyboard::InlineKeyboard;
pub use talk_mode_orb::TalkModeOrb;
pub use thinking_bubble::ThinkingBubble;
pub use tool_permission_dock::ToolPermissionDock;
pub use vnc_canvas::VncCanvas;
pub use voice_bubble_player::VoiceBubblePlayer;

pub use fabushi_desktop_ui::components::bloub_avatar;
pub use bloub_avatar::{
    AvatarEvalError, AvatarEvalReport, AvatarEvalRequest, AvatarImageNormalizer, BloubBotEngine,
    ChannelAvatarCluster, CrewPile, CrewPilePhysics, PlushFeltRenderer, evaluate_avatar_spec,
};

#[cfg(test)]
mod fapp_host_tests;
