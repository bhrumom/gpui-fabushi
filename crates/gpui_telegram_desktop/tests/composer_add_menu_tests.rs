//! Integration tests for the redesigned composer `+` menu, Bot DM `chat_type == 4`
//! classification, attach-menu mini-app filtering/deduplication, and localization keys.

use gpui_telegram_desktop::components::bots::bot_attach_web_view::peer_types;
use gpui_telegram_desktop::i18n::tr_key_or;
use gpui_telegram_desktop::views::app_shell::shell_miniapp_catalog::{
    build_attach_mini_apps, resolve_composer_peer_type_mask,
};
use gpui_telegram_desktop::views::app_shell::shell_state::ShellMiniAppState;
use gpui_telegram_desktop::views::composer::popups_ui::{
    APPLE_ADD_MENU_MAX_HEIGHT_PX, CLASSIC_ATTACH_MINIAPPS_MAX_HEIGHT_PX, ComposerAddMenuExtraTool,
    apple_add_menu_shows_global_miniapps, compute_composer_add_menu_layout,
    compute_composer_extra_tools,
};
use gpui_telegram_desktop::views::openbot::composer::ComposerAddMenuItem;
use gpui_telegram_proto::miniapp_contracts::{BotRegistryEntry, MiniAppEntry};

fn sample_bot(bot_user_id: i64, username: &str, allow_attach_menu: bool) -> BotRegistryEntry {
    BotRegistryEntry {
        bot_user_id,
        username: username.to_string(),
        display_name: username.to_string(),
        allow_attach_menu,
        attach_peer_types: vec!["user".into(), "bot".into(), "group".into()],
        ..Default::default()
    }
}

fn sample_app(
    app_id: &str,
    bot_user_id: i64,
    bot_username: &str,
    short_name: &str,
    title: &str,
    web_url: &str,
) -> MiniAppEntry {
    MiniAppEntry {
        app_id: app_id.to_string(),
        bot_user_id,
        bot_username: bot_username.to_string(),
        short_name: short_name.to_string(),
        title: title.to_string(),
        web_url: web_url.to_string(),
        is_installed: true,
        ..Default::default()
    }
}

#[test]
fn apple_composer_add_menu_never_dumps_global_miniapps_and_bounds_height() {
    assert!(!apple_add_menu_shows_global_miniapps());
    assert!(APPLE_ADD_MENU_MAX_HEIGHT_PX >= 320.0);
    assert!(CLASSIC_ATTACH_MINIAPPS_MAX_HEIGHT_PX >= 160.0);
}

#[test]
fn bot_dm_chat_type_4_resolves_to_bot_and_restores_teach_task() {
    let mask = resolve_composer_peer_type_mask(false, false, 4, true, false);
    assert_eq!(mask, peer_types::BOT);
    assert_eq!(
        resolve_composer_peer_type_mask(false, false, 4, false, false),
        peer_types::BOT
    );
    assert_eq!(
        resolve_composer_peer_type_mask(false, false, 1, false, false),
        peer_types::GROUP
    );
    assert_eq!(
        resolve_composer_peer_type_mask(false, false, 2, false, false),
        peer_types::GROUP
    );
    assert_eq!(
        resolve_composer_peer_type_mask(false, false, 3, false, false),
        peer_types::BROADCAST
    );
    assert_eq!(
        resolve_composer_peer_type_mask(false, false, 0, false, false),
        peer_types::USER
    );

    let is_group = (mask & (peer_types::GROUP | peer_types::BROADCAST)) != 0;
    let is_bot = (mask & (peer_types::BOT | peer_types::SAME_BOT)) != 0;
    assert!(!is_group);
    assert!(is_bot);

    let layout = compute_composer_add_menu_layout(is_bot, is_group);
    assert!(layout.items.contains(&ComposerAddMenuItem::TeachBrowserTask));
    assert!(!layout.leading_or_trailing_separator);

    let extras = compute_composer_extra_tools(is_bot, is_group);
    assert_eq!(
        extras,
        vec![
            ComposerAddMenuExtraTool::EmojiPicker,
            ComposerAddMenuExtraTool::Formatting,
        ]
    );
}

#[test]
fn group_and_human_dm_extra_tools_stay_context_appropriate() {
    let group_extras = compute_composer_extra_tools(false, true);
    assert_eq!(
        group_extras,
        vec![
            ComposerAddMenuExtraTool::EmojiPicker,
            ComposerAddMenuExtraTool::Formatting,
            ComposerAddMenuExtraTool::CreatePoll,
            ComposerAddMenuExtraTool::CreateTodo,
            ComposerAddMenuExtraTool::SendLocation,
            ComposerAddMenuExtraTool::ShareContact,
        ]
    );

    let human_dm_extras = compute_composer_extra_tools(false, false);
    assert_eq!(
        human_dm_extras,
        vec![
            ComposerAddMenuExtraTool::EmojiPicker,
            ComposerAddMenuExtraTool::Formatting,
            ComposerAddMenuExtraTool::CreateTodo,
            ComposerAddMenuExtraTool::SendLocation,
            ComposerAddMenuExtraTool::ShareContact,
        ]
    );
    assert!(!human_dm_extras.contains(&ComposerAddMenuExtraTool::CreatePoll));
}

#[test]
fn build_attach_mini_apps_excludes_fapp_hosted_unauthorized_and_deduplicates_flagship() {
    let mut state = ShellMiniAppState::default();
    state.attach_menu_bots = vec![
        sample_bot(777_000, "fabushi_bot", true),
        sample_bot(888_001, "ordinary_bot", false),
    ];
    state.installed_miniapps = vec![
        sample_app(
            "com.fabushi.global-dharma",
            777_000,
            "fabushi_bot",
            "fabushi",
            "全球法布施 / 禅房",
            "https://connect.ombhrum.com/miniapps/fabushi",
        ),
        sample_app(
            "com.demo.neon-snake",
            0,
            "neon-snake",
            "neon-snake",
            "霓虹贪吃蛇",
            "fabushi-app://com.demo.neon-snake/index.html",
        ),
        sample_app(
            "web.thirdparty.com.sarvakosa",
            42_001,
            "",
            "sarvakosa",
            "梵音宝典",
            "https://sarvakosa.com/",
        ),
        sample_app(
            "app_ordinary",
            888_001,
            "ordinary_bot",
            "tool",
            "普通机器人小程序",
            "https://example.com/tool",
        ),
    ];
    state.catalog_miniapps = vec![sample_app(
        "app_fabushi_official",
        777_000,
        "fabushi_bot",
        "fabushi",
        "全球法布施",
        "https://connect.ombhrum.com/miniapps/fabushi",
    )];

    let apps = build_attach_mini_apps(&state);
    assert_eq!(apps.len(), 1, "expected 1 deduplicated authorized app: {apps:?}");
    assert_eq!(apps[0].bot_username, "fabushi_bot");
    assert_eq!(apps[0].short_name, "fabushi");
    assert_eq!(
        apps[0].peer_types_mask,
        peer_types::USER | peer_types::BOT | peer_types::GROUP
    );
}

#[test]
fn composer_attach_menu_translations_resolve_in_zh_and_en() {
    assert_eq!(tr_key_or("zh-CN", "lng_polls_create", "Poll"), "投票");
    assert_eq!(tr_key_or("zh-CN", "lng_attach_location", "Location"), "位置");
    assert_eq!(tr_key_or("zh-CN", "lng_attach_contact", "Contact"), "联系人");
    assert_eq!(
        tr_key_or("zh-CN", "lng_attach_photo_video", "Photo or Video"),
        "图片或视频"
    );
    assert_eq!(tr_key_or("en", "lng_polls_create", "Poll"), "Poll");
    assert_eq!(tr_key_or("en", "lng_attach_location", "Location"), "Location");
    assert_eq!(tr_key_or("en", "lng_attach_contact", "Contact"), "Contact");
}
