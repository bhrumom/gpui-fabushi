#![forbid(unsafe_code)]

//! Ultra-Simple, Kid-Friendly UI/UX Specification (`simple_ux`)
//!
//! Progressive disclosure design system for Fabushi:
//! - Default `Simple` mode exposes only 4 joyful, unmistakable primary destinations
//!   (Chat, AI Helper, Explore, Settings) so a child can master the app in 10 seconds.
//! - `Pro` mode unlocks all advanced developer/agent workspaces with one click—zero
//!   features removed.
//! - 1-tap visual starter cards eliminate blank-screen paralysis.
//! - Friendly bilingual error translator turns raw technical errors into calm, human
//!   guidance with a single clear retry action.

/// Minimum interactive touch/click target size (px) for effortless, kid-friendly ergonomics.
pub const MIN_KID_FRIENDLY_TARGET_PX: f32 = 48.0;
/// Recommended generous corner radius for friendly cards and composer pills.
pub const FRIENDLY_CARD_RADIUS_PX: f32 = 16.0;
/// Maximum primary navigation items shown in `Simple` mode (Miller's Law / kid simplicity).
pub const SIMPLE_MODE_MAX_PRIMARY_TABS: usize = 4;

/// Progressive disclosure complexity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UxComplexityMode {
    /// Default: 4 primary tabs, 1-tap starter cards, clean 3-button composer, zero jargon.
    #[default]
    Simple,
    /// Power-user mode: exposes all developer, MCP, browser automation, and federation panels.
    Pro,
}

/// The 4 unmistakable primary destinations in `Simple` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SimplePrimaryTab {
    Chat,
    AiHelper,
    Explore,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimpleTabSpec {
    pub tab: SimplePrimaryTab,
    pub icon_token: &'static str,
    pub label_zh: &'static str,
    pub label_en: &'static str,
    pub hint_zh: &'static str,
    pub hint_en: &'static str,
}

/// Returns the 4 crystal-clear primary navigation tabs for `Simple` mode.
pub const fn simple_primary_tabs() -> [SimpleTabSpec; SIMPLE_MODE_MAX_PRIMARY_TABS] {
    [
        SimpleTabSpec {
            tab: SimplePrimaryTab::Chat,
            icon_token: "chat_bubble",
            label_zh: "聊天",
            label_en: "Chat",
            hint_zh: "和朋友、家人发消息",
            hint_en: "Message friends and family",
        },
        SimpleTabSpec {
            tab: SimplePrimaryTab::AiHelper,
            icon_token: "sparkles",
            label_zh: "AI 伙伴",
            label_en: "AI Helper",
            hint_zh: "画画、讲故事、解答问题",
            hint_en: "Draw, tell stories, and learn",
        },
        SimpleTabSpec {
            tab: SimplePrimaryTab::Explore,
            icon_token: "compass",
            label_zh: "发现",
            label_en: "Explore",
            hint_zh: "好玩的小应用和创意世界",
            hint_en: "Fun mini-apps and worlds",
        },
        SimpleTabSpec {
            tab: SimplePrimaryTab::Settings,
            icon_token: "sliders",
            label_zh: "设置",
            label_en: "Settings",
            hint_zh: "切换简洁/专业模式与外观",
            hint_en: "Switch Simple/Pro mode & look",
        },
    ]
}

/// One-tap visual starter card displayed on empty chats or first-time welcome screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OneTapStarterCard {
    pub id: &'static str,
    pub emoji: &'static str,
    pub title_zh: &'static str,
    pub title_en: &'static str,
    pub prompt_zh: &'static str,
    pub prompt_en: &'static str,
    pub accent_hex: u32,
}

/// Default 4 kid-friendly 1-tap starter cards (zero typing required to get started).
pub const fn default_starter_cards() -> [OneTapStarterCard; 4] {
    [
        OneTapStarterCard {
            id: "starter_draw",
            emoji: "🎨",
            title_zh: "画一张画",
            title_en: "Draw a picture",
            prompt_zh: "帮我画一只戴着宇航员头盔的可爱小猫",
            prompt_en: "Draw a cute cat wearing an astronaut helmet",
            accent_hex: 0xFF6B6B,
        },
        OneTapStarterCard {
            id: "starter_story",
            emoji: "📖",
            title_zh: "讲个故事",
            title_en: "Tell a story",
            prompt_zh: "给我讲一个关于会飞的小鲸鱼的睡前故事",
            prompt_en: "Tell me a short bedtime story about a flying little whale",
            accent_hex: 0x4ECDC4,
        },
        OneTapStarterCard {
            id: "starter_learn",
            emoji: "🌟",
            title_zh: "十万个为什么",
            title_en: "Ask anything",
            prompt_zh: "用最简单的话告诉我：为什么天空是蓝色的？",
            prompt_en: "Explain in simple words: why is the sky blue?",
            accent_hex: 0x45B7D1,
        },
        OneTapStarterCard {
            id: "starter_hello",
            emoji: "👋",
            title_zh: "和朋友打招呼",
            title_en: "Say hi",
            prompt_zh: "帮我想一句开心又礼貌的问候语发给好朋友",
            prompt_en: "Help me write a cheerful greeting to send to my friend",
            accent_hex: 0xF7B731,
        },
    ]
}

/// Clean composer layout specification derived from `UxComplexityMode`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimpleComposerSpec {
    pub mode: UxComplexityMode,
    pub min_height_px: f32,
    pub pill_radius_px: f32,
    pub send_button_size_px: f32,
    pub show_model_picker_inline: bool,
    pub show_raw_tool_toggles: bool,
    pub placeholder_zh: &'static str,
    pub placeholder_en: &'static str,
}

pub const fn composer_spec_for_mode(mode: UxComplexityMode) -> SimpleComposerSpec {
    match mode {
        UxComplexityMode::Simple => SimpleComposerSpec {
            mode,
            min_height_px: MIN_KID_FRIENDLY_TARGET_PX,
            pill_radius_px: 24.0,
            send_button_size_px: 44.0,
            show_model_picker_inline: false,
            show_raw_tool_toggles: false,
            placeholder_zh: "想说什么，直接写在这里…",
            placeholder_en: "Type anything here…",
        },
        UxComplexityMode::Pro => SimpleComposerSpec {
            mode,
            min_height_px: 44.0,
            pill_radius_px: 18.0,
            send_button_size_px: 38.0,
            show_model_picker_inline: true,
            show_raw_tool_toggles: true,
            placeholder_zh: "输入消息、/命令 或 @机器人…",
            placeholder_en: "Message, /command, or @bot…",
        },
    }
}

/// Friendly, jargon-free error message shown to users instead of raw stack traces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FriendlyErrorNotice {
    pub title_zh: &'static str,
    pub title_en: &'static str,
    pub body_zh: &'static str,
    pub body_en: &'static str,
    pub action_label_zh: &'static str,
    pub action_label_en: &'static str,
    pub can_retry: bool,
}

/// Translates any raw technical error string into a calm, kid-readable notice.
pub fn translate_friendly_error(raw_error: &str) -> FriendlyErrorNotice {
    let lower = raw_error.to_ascii_lowercase();
    if lower.contains("timeout")
        || lower.contains("econnrefused")
        || lower.contains("network")
        || lower.contains("dns")
        || lower.contains("connection")
    {
        return FriendlyErrorNotice {
            title_zh: "网络有点慢",
            title_en: "Connection is slow",
            body_zh: "别担心，检查一下网络，或者点下面重试一下吧。",
            body_en: "Don't worry—check your Wi-Fi or tap below to try again.",
            action_label_zh: "重试",
            action_label_en: "Try again",
            can_retry: true,
        };
    }
    if lower.contains("401") || lower.contains("403") || lower.contains("unauthorized") {
        return FriendlyErrorNotice {
            title_zh: "需要重新登录",
            title_en: "Please sign in again",
            body_zh: "为了保护你的账号安全，请重新登录一次。",
            body_en: "To keep your account safe, please sign in one more time.",
            action_label_zh: "去登录",
            action_label_en: "Sign in",
            can_retry: false,
        };
    }
    if lower.contains("429") || lower.contains("rate limit") || lower.contains("busy") {
        return FriendlyErrorNotice {
            title_zh: "大家都在用，稍微等一下",
            title_en: "Just a quick pause",
            body_zh: "现在有点忙，休息几秒钟再点重试就好啦。",
            body_en: "Things are a little busy right now. Wait a few seconds and try again.",
            action_label_zh: "再试一次",
            action_label_en: "Retry",
            can_retry: true,
        };
    }
    FriendlyErrorNotice {
        title_zh: "刚刚遇到一点小问题",
        title_en: "Something went a little wrong",
        body_zh: "没关系，点一下按钮我们再试一次。",
        body_en: "No worries—tap the button to try again.",
        action_label_zh: "重试",
        action_label_en: "Try again",
        can_retry: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_mode_enforces_four_clear_tabs_and_kid_friendly_targets() {
        let tabs = simple_primary_tabs();
        assert_eq!(tabs.len(), SIMPLE_MODE_MAX_PRIMARY_TABS);
        assert_eq!(tabs[0].label_zh, "聊天");
        assert_eq!(tabs[1].label_zh, "AI 伙伴");

        let simple = composer_spec_for_mode(UxComplexityMode::Simple);
        assert!(simple.min_height_px >= MIN_KID_FRIENDLY_TARGET_PX);
        assert!(!simple.show_model_picker_inline);
        assert!(!simple.show_raw_tool_toggles);

        let pro = composer_spec_for_mode(UxComplexityMode::Pro);
        assert!(pro.show_model_picker_inline);
        assert!(pro.show_raw_tool_toggles);
    }

    #[test]
    fn starter_cards_and_friendly_errors_contain_zero_jargon() {
        let cards = default_starter_cards();
        assert_eq!(cards.len(), 4);
        for c in cards {
            assert!(!c.emoji.is_empty());
            assert!(!c.prompt_zh.is_empty());
            assert!(!c.prompt_en.is_empty());
        }

        let net = translate_friendly_error("tcp ECONNREFUSED 127.0.0.1:8080");
        assert!(net.can_retry);
        assert!(!net.body_en.contains("ECONNREFUSED"));

        let auth = translate_friendly_error("HTTP 401 Unauthorized");
        assert!(!auth.can_retry);
        assert_eq!(auth.action_label_zh, "去登录");
    }
}
