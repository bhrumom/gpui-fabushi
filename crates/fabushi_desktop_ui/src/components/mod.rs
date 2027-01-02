pub mod avatar;
pub mod bloub_avatar;
pub mod grok_bot_avatar;
pub mod macos_permission_modal;
pub mod ui;

pub use avatar::Avatar;
pub use bloub_avatar::{
    AvatarEvalError, AvatarEvalReport, AvatarEvalRequest, AvatarImageNormalizer, BloubBotEngine,
    ChannelAvatarCluster, CrewPile, CrewPilePhysics, PlushFeltRenderer, evaluate_avatar_spec,
};
pub use grok_bot_avatar::{
    GROK_COLOR_PALETTE, GrokBotAvatarProps, GrokColorSpec, GrokMotionSpec, GrokPersonaState,
    render_grok_bot_avatar, render_grok_persona_avatar, trigger_grok_avatar_bounce,
    trigger_grok_avatar_spin,
};
