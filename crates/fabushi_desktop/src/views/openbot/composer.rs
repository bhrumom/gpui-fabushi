//! Composer `+` add-menu items shared with `views/composer/popups_ui.rs`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComposerAddMenuItem {
    AttachFiles,
    PickSkill,
    TeachBrowserTask,
    AskSideQuestion,
    VoiceConversation,
    StartNewChat,
}

impl ComposerAddMenuItem {
    pub const ALL: [Self; 6] = [
        Self::AttachFiles,
        Self::PickSkill,
        Self::TeachBrowserTask,
        Self::AskSideQuestion,
        Self::VoiceConversation,
        Self::StartNewChat,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::AttachFiles => "attach",
            Self::PickSkill => "skill",
            Self::TeachBrowserTask => "teach",
            Self::AskSideQuestion => "side_question",
            Self::VoiceConversation => "voice",
            Self::StartNewChat => "new_chat",
        }
    }

    pub fn items_for_peer(is_bot: bool, is_group: bool) -> Vec<Self> {
        if is_bot && !is_group {
            Self::ALL.to_vec()
        } else if is_group {
            vec![
                Self::AttachFiles,
                Self::PickSkill,
                Self::AskSideQuestion,
                Self::VoiceConversation,
                Self::StartNewChat,
            ]
        } else {
            vec![Self::AttachFiles, Self::VoiceConversation]
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::AttachFiles => "Attach files",
            Self::PickSkill => "Pick $ skill or MCP",
            Self::TeachBrowserTask => "Teach browser task",
            Self::AskSideQuestion => "Ask side question",
            Self::VoiceConversation => "Voice conversation",
            Self::StartNewChat => "Start new chat",
        }
    }
}
