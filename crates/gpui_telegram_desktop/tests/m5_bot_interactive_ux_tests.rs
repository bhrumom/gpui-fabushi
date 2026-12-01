//! Milestone M5 Part 2 Integration Tests: First-Class Bot Interactive UX
//! (`TD-F63`, `TD-F64`, `TD-F67`, `TD-F68`, `TD-F69`, `TD-F70`, `TD-F71`, `TD-F73`).

use gpui::{App, AppContext, Application};
use gpui_telegram_client::net::http_client::{ChatMemberItem, HistoricalMessage};
use gpui_telegram_client::net::m2_dtos::{
    AddBotMediaPreviewRequest, BotMediaPreviewDto, ExtendedSendMessageRequest,
    InlineBotQueryRequest, InlineBotQueryResponseDto, InlineBotResultItemDto,
    TransferBotOwnershipRequest, UpdateBotLocalizedInfoRequest,
};
use gpui_telegram_client::TelegramClient;
use gpui_telegram_core::types::{ChatId, MessageId, PeerId, UserId};
use gpui_telegram_desktop::views::app_shell::shell_truth::{
    extract_historical_message_meta, historical_message_to_model, is_safe_inline_external_url,
    proto_keyboard_to_stage, proto_reply_markup_to_inline_stage,
};
use gpui_telegram_desktop::views::boxes::modal_types::ModalDialogKind;
use gpui_telegram_desktop::views::boxes::peers::bot_profile_box::{
    BotProfileBox, BotProfileBoxAction,
};
use gpui_telegram_desktop::views::boxes::peers::create_managed_bot_box::CreateManagedBotBoxPeers;
use gpui_telegram_desktop::views::canonical_composer::BotSlashCommandItem;
use gpui_telegram_desktop::views::composer::bot_keyboard::{
    flags as kb_flags, proto_reply_keyboard_to_composer, BotKeyboardButton, BotKeyboardButtonKind,
};
use gpui_telegram_desktop::views::composer::editor_state::parse_inline_bot_query_prefix;
use gpui_telegram_desktop::views::composer::inline_bot_popup::{
    inline_bot_result_to_proto_message, inline_result_type_badge, should_use_inline_grid_layout,
};
use gpui_telegram_desktop::views::modal_boxes_suite::ActiveModalDialog;
use gpui_telegram_desktop::views::stage::cards::{
    DeliveryStatus, InlineButtonType, MediaType, MessageContent, MessageDirection, MessageItemModel,
};
use gpui_telegram_desktop::views::stage::cards_interactive::{
    is_safe_html_widget_url, InteractiveCardAction,
};
use gpui_telegram_desktop::views::stage::stage_bubble::BubbleUiAction;
use gpui_telegram_desktop::views::stage::view::controls::history_view_bot_menu_button::{
    BotMenuButtonMode, HistoryViewBotMenuButtonViewControls,
};
use gpui_telegram_desktop::views::{AppShell, CanonicalComposer};
use gpui_telegram_proto::message::{
    ForceReply, InlineKeyboardButton as ProtoInlineBtn, InlineKeyboardMarkup, KeyboardButton,
    KeyboardButtonPollType, KeyboardButtonRequestPeer, LoginUrl,
    MessageContent as ProtoMessageContent, MessageItem, ReplyKeyboardMarkup, ReplyKeyboardRemove,
    ReplyMarkup, WebAppInfo,
};
use gpui_telegram_proto::miniapp_contracts::{
    BotCommandSpec, BotPublicProfileDto, BotRegistryEntry,
};
use gpui_telegram_desktop::theme::TdesktopThemePalette;
use gpui_telegram_desktop::views::context_inspector::ContextInspector;
use gpui_telegram_desktop::views::drawer::bot_computer_inspector::compute_openbot_bot_settings_layout;
use gpui_telegram_proto::contracts::DraftDto;
use gpui_telegram_proto::sync::UpdateEvent;
use serde_json::json;

#[test]
fn test_m5_part2_all_8_inline_button_types_and_safe_url_validation() {
    let rows = vec![
        vec![
            ProtoInlineBtn {
                text: "WebApp".into(),
                web_app: Some(WebAppInfo {
                    url: "https://apps.ombhrum.com/mini".into(),
                }),
                ..Default::default()
            },
            ProtoInlineBtn::login_url(
                "Login",
                LoginUrl {
                    url: "https://auth.ombhrum.com/login".into(),
                    forward_text: Some("Authorize account".into()),
                    bot_username: Some("AuthBot".into()),
                    request_write_access: true,
                },
            ),
            ProtoInlineBtn::url("Docs", "https://connect.ombhrum.com/docs"),
            ProtoInlineBtn::copy_text("Copy Code", "PROMO-2026"),
        ],
        vec![
            ProtoInlineBtn::switch_inline_query_current_chat("Inline Here", "weather"),
            ProtoInlineBtn::switch_inline_query("Share Inline", "cats"),
            ProtoInlineBtn::pay("Pay 50 Stars"),
            ProtoInlineBtn::callback("Approve", "order:approve:42"),
        ],
    ];

    let stage_kb = proto_keyboard_to_stage(&rows).expect("all 8 inline button types convert");
    assert_eq!(stage_kb.len(), 2);
    assert_eq!(
        stage_kb[0][0].button_type,
        InlineButtonType::WebApp("https://apps.ombhrum.com/mini".into())
    );
    assert_eq!(
        stage_kb[0][1].button_type,
        InlineButtonType::LoginUrl {
            url: "https://auth.ombhrum.com/login".into(),
            forward_text: Some("Authorize account".into()),
            bot_username: Some("AuthBot".into()),
            request_write_access: true,
        }
    );
    assert_eq!(
        stage_kb[0][2].button_type,
        InlineButtonType::Url("https://connect.ombhrum.com/docs".into())
    );
    assert_eq!(
        stage_kb[0][3].button_type,
        InlineButtonType::CopyText("PROMO-2026".into())
    );
    assert_eq!(
        stage_kb[1][0].button_type,
        InlineButtonType::SwitchInlineCurrentChat("weather".into())
    );
    assert_eq!(
        stage_kb[1][1].button_type,
        InlineButtonType::SwitchInline("cats".into())
    );
    assert_eq!(stage_kb[1][2].button_type, InlineButtonType::Pay);
    assert_eq!(
        stage_kb[1][3].button_type,
        InlineButtonType::Callback("order:approve:42".into())
    );

    // Empty inline keyboard markup explicitly returns Some(None) so edits clear keyboards
    let empty_rm = ReplyMarkup::InlineKeyboard(InlineKeyboardMarkup {
        inline_keyboard: vec![],
    });
    assert_eq!(proto_reply_markup_to_inline_stage(&empty_rm), Some(None));

    // HistoricalMessage reads hm.reply_markup & hm.inline_keyboard
    let hm: HistoricalMessage = serde_json::from_value(json!({
        "message_id": 101,
        "sender_id": 500,
        "text": "Choose action",
        "reply_markup": {
            "type": "InlineKeyboard",
            "data": { "inline_keyboard": rows }
        }
    }))
    .expect("deserialize historical message with reply_markup");
    let model = historical_message_to_model(&hm, 1, "DemoBot", "DB", 0x2AABEE);
    assert_eq!(model.bot_keyboard.as_ref().map(|k| k.len()), Some(2));

    // Strict external URL scheme validation
    assert!(is_safe_inline_external_url("https://connect.ombhrum.com/path"));
    assert!(is_safe_inline_external_url("http://127.0.0.1:8080/widget"));
    assert!(is_safe_inline_external_url("tg://resolve?domain=BotFather"));
    assert!(!is_safe_inline_external_url("javascript:alert(1)"));
    assert!(!is_safe_inline_external_url("JAVASCRIPT:void(0)"));
    assert!(!is_safe_inline_external_url("data:text/html,<script>alert(1)</script>"));
    assert!(!is_safe_inline_external_url("file:///etc/passwd"));
    assert!(!is_safe_inline_external_url("vbscript:msgbox(1)"));
    assert!(!is_safe_inline_external_url("https://connect.ombhrum.com/\r\nInject"));
    assert!(!is_safe_inline_external_url("   "));
}

#[test]
fn test_m5_part2_inline_bot_query_prefix_and_all_13_result_types() {
    // Valid @bot <query> patterns
    assert_eq!(
        parse_inline_bot_query_prefix("@gif funny cats"),
        Some(("gif".to_string(), "funny cats".to_string()))
    );
    assert_eq!(
        parse_inline_bot_query_prefix("@CreatorStudioBot "),
        Some(("CreatorStudioBot".to_string(), "".to_string()))
    );
    assert_eq!(
        parse_inline_bot_query_prefix("@weather_bot Tokyo"),
        Some(("weather_bot".to_string(), "Tokyo".to_string()))
    );

    // Must reject OpenBot chips, context prefixes, broadcast mentions, and invalid handles
    for rejected in [
        "@file:src/main.rs",
        "@dir:crates/desktop",
        "@url:https://connect.ombhrum.com",
        "@diff HEAD~1",
        "@everyone hello",
        "@all ping",
        "@here check",
        "@[Alice](user:42) hi",
        "@ab too_short",
        "@123bot leading_digit",
        "@no_space_yet",
        "hello @gif not_prefix",
    ] {
        assert_eq!(
            parse_inline_bot_query_prefix(rejected),
            None,
            "must reject {rejected:?}"
        );
    }

    // All 13 Telegram Bot API inline result types convert cleanly
    let all_13 = vec![
        ("article", json!({"id": "1", "type": "article", "title": "News", "input_message_content": {"message_text": "Breaking"}})),
        ("photo", json!({"id": "2", "type": "photo", "file_id": "ph_1", "caption": "Sunset"})),
        ("gif", json!({"id": "3", "type": "gif", "file_id": "gif_1", "title": "Wave"})),
        ("mpeg4_gif", json!({"id": "4", "type": "mpeg4_gif", "file_id": "mp4_1"})),
        ("video", json!({"id": "5", "type": "video", "file_id": "vid_1", "caption": "Clip"})),
        ("audio", json!({"id": "6", "type": "audio", "file_id": "aud_1", "title": "Song", "performer": "Band"})),
        ("voice", json!({"id": "7", "type": "voice", "file_id": "voc_1"})),
        ("document", json!({"id": "8", "type": "document", "file_id": "doc_1", "title": "spec.pdf", "mime_type": "application/pdf"})),
        ("location", json!({"id": "9", "type": "location", "latitude": 37.77, "longitude": -122.41})),
        ("venue", json!({"id": "10", "type": "venue", "title": "Cafe", "address": "123 Main", "latitude": 37.77, "longitude": -122.41})),
        ("contact", json!({"id": "11", "type": "contact", "phone_number": "+15550001", "first_name": "Bob"})),
        ("game", json!({"id": "12", "type": "game", "game_short_name": "tetris"})),
        ("sticker", json!({"id": "13", "type": "sticker", "file_id": "stk_1", "emoji": "🔥"})),
    ];
    assert_eq!(all_13.len(), 13);

    let mut gallery_only = Vec::new();
    let mut mixed = Vec::new();
    for (kind, val) in all_13 {
        let dto: InlineBotResultItemDto = serde_json::from_value(val).expect("parse inline result");
        let (icon, badge) = inline_result_type_badge(&dto.result_type);
        assert!(!icon.is_empty() && !badge.is_empty(), "badge missing for {kind}");
        let (proto_content, fallback_txt, _) = inline_bot_result_to_proto_message(&dto);
        assert!(!fallback_txt.is_empty(), "fallback text empty for {kind}");
        match kind {
            "article" | "game" => assert!(matches!(proto_content, ProtoMessageContent::Text { .. })),
            "photo" => assert!(matches!(proto_content, ProtoMessageContent::Photo { .. })),
            "gif" | "mpeg4_gif" => assert!(matches!(proto_content, ProtoMessageContent::Animation(_))),
            "video" => assert!(matches!(proto_content, ProtoMessageContent::Video { .. })),
            "audio" => assert!(matches!(proto_content, ProtoMessageContent::Audio { .. })),
            "voice" => assert!(matches!(proto_content, ProtoMessageContent::Voice(_))),
            "document" => assert!(matches!(proto_content, ProtoMessageContent::Document { .. })),
            "location" => assert!(matches!(proto_content, ProtoMessageContent::Location(_))),
            "venue" => assert!(matches!(proto_content, ProtoMessageContent::Venue(_))),
            "contact" => assert!(matches!(proto_content, ProtoMessageContent::Contact(_))),
            "sticker" => assert!(matches!(proto_content, ProtoMessageContent::Sticker(_))),
            _ => unreachable!(),
        }
        if matches!(kind, "photo" | "gif" | "mpeg4_gif" | "video" | "sticker") {
            gallery_only.push(dto.clone());
        }
        mixed.push(dto);
    }
    assert!(should_use_inline_grid_layout(&gallery_only));
    assert!(!should_use_inline_grid_layout(&mixed));
}

#[test]
fn test_m5_part2_reply_keyboard_conversion_slash_cmd_at_bot_and_menu_button_modes() {
    // 1. ReplyKeyboardMarkup flags + all special button kinds
    let rk = ReplyKeyboardMarkup {
        keyboard: vec![
            vec![
                KeyboardButton {
                    text: "Share Phone".into(),
                    request_contact: true,
                    ..Default::default()
                },
                KeyboardButton {
                    text: "Share Location".into(),
                    request_location: true,
                    ..Default::default()
                },
            ],
            vec![
                KeyboardButton {
                    text: "Quiz Poll".into(),
                    request_poll: Some(KeyboardButtonPollType {
                        kind: Some("quiz".into()),
                    }),
                    ..Default::default()
                },
                KeyboardButton {
                    text: "Pick User".into(),
                    request_peer: Some(KeyboardButtonRequestPeer {
                        request_id: 7,
                        peer_type: "user".into(),
                        user_is_bot: Some(false),
                        max_quantity: Some(1),
                    }),
                    ..Default::default()
                },
                KeyboardButton {
                    text: "Open App".into(),
                    web_app: Some(WebAppInfo {
                        url: "https://apps.ombhrum.com/shop".into(),
                    }),
                    ..Default::default()
                },
            ],
        ],
        resize: true,
        one_time: true,
        persistent: false,
        selective: true,
        input_field_placeholder: Some("Choose an option...".into()),
    };
    let (rows, mask, ph) = proto_reply_keyboard_to_composer(&rk);
    assert_eq!(rows.len(), 2);
    assert_ne!(mask & kb_flags::RESIZE, 0);
    assert_ne!(mask & kb_flags::SINGLE_USE, 0);
    assert_eq!(mask & kb_flags::PERSISTENT, 0);
    assert_eq!(ph.as_deref(), Some("Choose an option..."));
    assert_eq!(rows[0][0].kind, BotKeyboardButtonKind::RequestPhone);
    assert_eq!(rows[0][1].kind, BotKeyboardButtonKind::RequestLocation);
    assert_eq!(
        rows[1][0].kind,
        BotKeyboardButtonKind::RequestPollKind(Some("quiz".into()))
    );
    assert!(matches!(
        rows[1][1].kind,
        BotKeyboardButtonKind::RequestPeer {
            request_id: 7,
            user_is_bot: Some(false),
            max_quantity: Some(1),
            ..
        }
    ));
    assert_eq!(
        rows[1][2].kind,
        BotKeyboardButtonKind::WebApp("https://apps.ombhrum.com/shop".into())
    );

    // 2. Group /cmd@bot filtering and insertion in CanonicalComposer
    let mut comp = CanonicalComposer::new();
    comp.append_bot_username_on_slash = true;
    comp.set_bot_slash_commands(vec![
        BotSlashCommandItem {
            command: "status".into(),
            description: "Weather status".into(),
            bot_username: "weather_bot".into(),
            avatar_initials: "WB".into(),
            avatar_color: 0x2AABEE,
        },
        BotSlashCommandItem {
            command: "status".into(),
            description: "Deploy status".into(),
            bot_username: "deploy_bot".into(),
            avatar_initials: "DB".into(),
            avatar_color: 0x34C759,
        },
    ]);
    comp.set_text("/st@wea");
    comp.ime_machine.cursor_index = comp.text().len();
    comp.sync_autocomplete();
    assert!(comp.bot_ac_visible);
    assert_eq!(comp.bot_ac_matches.len(), 1);
    assert_eq!(comp.bot_ac_matches[0].bot_username, "weather_bot");
    comp.select_bot_autocomplete_index(0);
    assert_eq!(comp.text(), "/status@weather_bot ");

    // 3. Configurable BotMenuButtonMode (Hidden -> Commands -> WebApp -> Hidden)
    let mut menu = HistoryViewBotMenuButtonViewControls::new();
    assert_eq!(menu.mode, BotMenuButtonMode::Hidden);
    menu.set_commands_menu(901, "weather_bot", "Menu");
    assert_eq!(menu.mode, BotMenuButtonMode::Commands);
    assert!(menu.is_active);
    menu.pending_toggle_commands = true;
    assert!(menu.take_toggle_commands());
    assert!(!menu.take_toggle_commands());

    menu.set_bot_menu(901, "weather_bot", "Open App", "https://apps.ombhrum.com/w");
    assert_eq!(menu.mode, BotMenuButtonMode::WebApp);
    assert!(menu.is_active);
    menu.clear_bot_menu();
    assert_eq!(menu.mode, BotMenuButtonMode::Hidden);
    assert!(!menu.is_active);

    // 4. Inline @bot popup state & keyboard navigation in CanonicalComposer
    comp.set_text("@gif cats");
    comp.ime_machine.cursor_index = comp.text().len();
    comp.sync_autocomplete();
    assert_eq!(
        comp.inline_bot_query_active,
        Some(("gif".to_string(), "cats".to_string()))
    );
    assert!(comp.pending_inline_bot_fetch.is_some());
    comp.apply_inline_bot_results(
        "gif",
        "cats",
        InlineBotQueryResponseDto {
            query_id: "q_1".into(),
            bot_username: "gif".into(),
            query: "cats".into(),
            next_offset: Some("25".into()),
            cache_time: Some(30),
            is_personal: false,
            switch_pm_text: Some("Open Settings".into()),
            switch_pm_parameter: Some("cfg".into()),
            button: None,
            results: vec![
                serde_json::from_value(json!({"id": "r1", "type": "gif", "file_id": "g1", "title": "Cat 1"})).unwrap(),
                serde_json::from_value(json!({"id": "r2", "type": "gif", "file_id": "g2", "title": "Cat 2"})).unwrap(),
            ],
        },
        false,
    );
    assert!(!comp.inline_bot_loading);
    assert_eq!(comp.inline_bot_results.len(), 2);
    assert_eq!(comp.inline_bot_next_offset.as_deref(), Some("25"));
    assert_eq!(
        comp.inline_bot_switch_pm,
        Some(("Open Settings".to_string(), Some("cfg".to_string())))
    );
    assert!(comp.handle_hermes_autocomplete_nav("down", false));
    assert_eq!(comp.inline_bot_selected, 1);
    assert!(comp.handle_hermes_autocomplete_nav("enter", false));
    let chosen = comp.pending_inline_bot_choose.take().expect("chosen inline result");
    assert_eq!(chosen.0, "gif");
    assert_eq!(chosen.3.id, "r2");
}

#[test]
fn test_m5_part2_html_widget_sidecar_validation_and_openbot_contract_preservation() {
    // MessageContent::HtmlWidget keeps exact 3 fields while sidecar MessageRichMeta preserves widget_url
    let hm: HistoricalMessage = serde_json::from_value(json!({
        "message_id": 777,
        "sender_id": 888,
        "text": "Interactive dashboard",
        "content": {
            "type": "HtmlWidget",
            "data": {
                "widget_id": "w_1",
                "bot_id": 888,
                "title": "Sales Chart",
                "widget_url": "https://widgets.ombhrum.com/chart/1",
                "height_px": 280,
                "state_json": "{\"range\":\"7d\"}",
                "fallback_text": "Q4 Sales: +24%"
            }
        }
    }))
    .expect("deserialize html widget historical message");
    let model = historical_message_to_model(&hm, 1, "ChartBot", "CB", 0x5288C1);
    assert!(matches!(
        model.content,
        MessageContent::HtmlWidget {
            ref html,
            ref title,
            height: Some(280),
        } if html == "Q4 Sales: +24%" && title.as_deref() == Some("Sales Chart")
    ));
    let meta = extract_historical_message_meta(&hm);
    assert_eq!(
        meta.html_widget_url.as_deref(),
        Some("https://widgets.ombhrum.com/chart/1")
    );
    assert_eq!(meta.html_widget_bot_id, Some(888));
    assert_eq!(meta.html_widget_state_json.as_deref(), Some("{\"range\":\"7d\"}"));

    // Safe HTML widget URL validation
    assert!(is_safe_html_widget_url("https://widgets.ombhrum.com/app"));
    assert!(is_safe_html_widget_url("http://127.0.0.1:9000/embed"));
    assert!(!is_safe_html_widget_url("javascript:alert(1)"));
    assert!(!is_safe_html_widget_url("data:text/html,<b>xss</b>"));
    assert!(!is_safe_html_widget_url("file:///etc/hosts"));
    assert!(!is_safe_html_widget_url("vbscript:run"));
    assert!(!is_safe_html_widget_url("https://widgets.ombhrum.com/\nfoo"));

    // Preserve OpenBotBotSettingsLayout fixed contract arrays 100% untouched!
    let mut insp = ContextInspector::new();
    insp.profile.is_bot = true;
    insp.profile.is_viewer_owner = true;
    insp.profile.name = "Owner Bot".into();
    let pal = TdesktopThemePalette::default();
    let layout = compute_openbot_bot_settings_layout(&insp, &pal);
    assert_eq!(
        layout.groups_present,
        ["profile", "brain", "knows", "does", "rules"]
    );
    assert_eq!(
        layout.subpages,
        ["permissions", "instructions", "skills", "memory", "routines", "workflows"]
    );
    assert_eq!(layout.profile_fields.len(), 4);
    assert_eq!(layout.destructive_confirm_dialogs.len(), 3);

    // BotProfileBox + CreateManagedBotBoxPeers + ActiveModalDialog secret zeroization
    let mut prof_box = BotProfileBox::new(
        BotPublicProfileDto {
            bot: BotRegistryEntry {
                bot_user_id: 901,
                username: "owner_bot".into(),
                display_name: "Owner Bot".into(),
                owner_user_id: 42,
                ..Default::default()
            },
            ..Default::default()
        },
        Default::default(),
        "en",
    );
    prof_box.viewer_is_owner = true;
    prof_box.media_previews.push(BotMediaPreviewDto {
        preview_id: "pv_1".into(),
        bot_user_id: 901,
        language_code: "en".into(),
        media_type: "photo".into(),
        file_id: "file_demo_1".into(),
        caption: Some("Demo shot".into()),
        is_story: false,
        sort_order: 0,
        created_at_ms: 1,
    });
    prof_box.emit(BotProfileBoxAction::OpenDeveloperManagement(901));
    assert_eq!(
        prof_box.take_action(),
        Some(BotProfileBoxAction::OpenDeveloperManagement(901))
    );

    let mut create_box = CreateManagedBotBoxPeers::new();
    create_box.set_created_bot_token_banner(901, "owner_bot".into(), "901:SECRET_DEMO".into());
    assert!(create_box.created_bot_token_banner.is_some());
    create_box.pending_open_manage_bot_id = Some(901);
    assert_eq!(create_box.take_open_manage_bot_id(), Some(901));

    let mut dlg = ActiveModalDialog::new(Vec::new());
    dlg.open(
        ModalDialogKind::BotDeveloperConsole {
            bot_id: 901,
            bot_username: "owner_bot".into(),
            bot_display_name: "Owner Bot".into(),
        },
        Vec::new(),
    );
    dlg.bot_dev_rotated_token = Some("901:ROTATED_SECRET".into());
    dlg.close();
    assert!(dlg.bot_dev_rotated_token.is_none());
}

#[test]
fn test_m5_part2_appshell_callbacks_edit_markup_reply_keyboards_streaming_and_html_widget() {
    const CHILD_ENV: &str = "GPUI_M5_PART2_HEADLESS_CHILD";
    if std::env::var(CHILD_ENV).as_deref() != Ok("1") {
        let exe = std::env::current_exe().expect("current_exe");
        let output = std::process::Command::new(exe)
            .env(CHILD_ENV, "1")
            .arg("--exact")
            .arg("test_m5_part2_appshell_callbacks_edit_markup_reply_keyboards_streaming_and_html_widget")
            .arg("--nocapture")
            .output()
            .expect("spawn headless child");
        assert!(
            output.status.success(),
            "headless child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return;
    }

    Application::headless()
        .with_assets(gpui_telegram_desktop::theme::TelegramAssetSource::new())
        .run(|cx: &mut App| {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_appshell_m5_part2_assertions(cx);
            }));
            match res {
                Ok(()) => std::process::exit(0),
                Err(_) => std::process::exit(101),
            }
        });
}

fn run_appshell_m5_part2_assertions(cx: &mut App) {
    let shell = cx.new(|cx| AppShell::new(cx));
    shell.update(cx, |s, cx| {
        s.is_authenticated = true;
        s.session_sync
            .begin_session("tok_demo".into(), "sess_1".into(), 42, "alice".into());
        s.sidebar.update(cx, |sb, scx| {
            sb.dialogs = vec![gpui_telegram_desktop::views::chat_sidebar::DialogItemModel {
                id: 500,
                peer_name: "ShopBot".into(),
                avatar_initials: "SB".into(),
                avatar_color: 0x2AABEE,
                last_message: "Welcome".into(),
                timestamp: "12:00".into(),
                unread_count: 0,
                is_pinned: false,
                is_muted: false,
                is_online: true,
                folder: "Bots".into(),
                typing_indicator: None,
                delivery_status: gpui_telegram_desktop::views::chat_sidebar::DialogDeliveryStatus::Read,
            }];
            sb.set_draft(500, "my user draft".into());
            sb.active_chat_id = Some(500);
            sb.bot_ids.insert(500);
            scx.notify();
        });
        s.stage.update(cx, |st, scx| {
            st.set_chat(500, "ShopBot", "bot", "SB", 0x2AABEE);
            st.add_message(MessageItemModel {
                id: 1001,
                sender_id: 900,
                sender_name: "ShopBot".into(),
                avatar_initials: "SB".into(),
                avatar_color: 0x2AABEE,
                direction: MessageDirection::Incoming,
                timestamp: "12:00".into(),
                delivery_status: DeliveryStatus::Read,
                reply_to: None,
                reactions: vec![],
                content: MessageContent::Media {
                    media_type: MediaType::Photo,
                    url: "https://cdn.ombhrum.com/item.png".into(),
                    width: 400,
                    height: 300,
                    duration_secs: None,
                    file_size_bytes: 12000,
                    caption: Some("Sneakers".into()),
                    is_streaming: false,
                },
                bot_keyboard: Some(vec![vec![
                    gpui_telegram_desktop::views::stage::cards::InlineKeyboardButton {
                        text: "Buy".into(),
                        button_type: InlineButtonType::Callback("buy:1".into()),
                    },
                ]]),
                is_pinned: false,
            });
            st.pending_callback_buttons.insert((1001, "buy:1".into()));
            scx.notify();
        });

        // 1. CallbackQueryAnswered clears spinner + shows toast (show_alert = false)
        s.apply_update_event_with_pts(
            ChatId(500),
            Some(1),
            UpdateEvent::CallbackQueryAnswered {
                query_id: "cq_1".into(),
                chat_id: ChatId(500),
                message_id: MessageId(1001),
                text: Some("Added to cart!".into()),
                show_alert: false,
                url: None,
            },
            cx,
        );
        assert!(s.stage.read(cx).pending_callback_buttons.is_empty());

        // 2. CallbackQueryAnswered with show_alert = true opens InfoDocument alert modal
        s.apply_update_event_with_pts(
            ChatId(500),
            Some(2),
            UpdateEvent::CallbackQueryAnswered {
                query_id: "cq_2".into(),
                chat_id: ChatId(500),
                message_id: MessageId(1001),
                text: Some("Out of stock".into()),
                show_alert: true,
                url: None,
            },
            cx,
        );
        assert!(matches!(
            s.modal_container.read(cx).dialog.kind,
            Some(ModalDialogKind::InfoDocument { ref body, .. }) if body == "Out of stock"
        ));
        s.modal_container.update(cx, |m, _| m.hide_all());

        // 3. EditMessage updates & clears reply_markup on NON-TEXT Media message
        let mut edit_photo = MessageItem::new(
            MessageId(1001),
            ChatId(500),
            UserId(900),
            PeerId::Chat(ChatId(500)),
            ProtoMessageContent::Photo {
                file_id: "f1".into(),
                caption: Some("Sneakers (Sale)".into()),
                width: 400,
                height: 300,
            },
        );
        edit_photo.reply_markup = Some(ReplyMarkup::InlineKeyboard(InlineKeyboardMarkup {
            inline_keyboard: vec![vec![ProtoInlineBtn::copy_text("Promo", "SAVE20")]],
        }));
        s.apply_update_event_with_pts(ChatId(500), Some(3), UpdateEvent::EditMessage(edit_photo), cx);
        let updated_kb = s.stage.read(cx).messages[0].bot_keyboard.clone().expect("kb updated");
        assert_eq!(updated_kb[0][0].button_type, InlineButtonType::CopyText("SAVE20".into()));

        let mut clear_photo = MessageItem::new(
            MessageId(1001),
            ChatId(500),
            UserId(900),
            PeerId::Chat(ChatId(500)),
            ProtoMessageContent::Photo {
                file_id: "f1".into(),
                caption: Some("Sneakers (Sold)".into()),
                width: 400,
                height: 300,
            },
        );
        clear_photo.reply_markup = Some(ReplyMarkup::InlineKeyboard(InlineKeyboardMarkup {
            inline_keyboard: vec![],
        }));
        s.apply_update_event_with_pts(ChatId(500), Some(4), UpdateEvent::EditMessage(clear_photo), cx);
        assert!(
            s.stage.read(cx).messages[0].bot_keyboard.is_none(),
            "empty inline_keyboard edit must clear bot_keyboard on Media message"
        );

        // 4. ReplyKeyboardMarkup selective / apply / Remove / ForceReply
        let selective_rk = ReplyMarkup::ReplyKeyboard(ReplyKeyboardMarkup {
            keyboard: vec![vec![KeyboardButton {
                text: "Yes".into(),
                ..Default::default()
            }]],
            resize: true,
            one_time: true,
            persistent: false,
            selective: true,
            input_field_placeholder: Some("Pick Yes".into()),
        });
        s.apply_message_reply_markup(500, 1002, "ShopBot", "Confirm?", &selective_rk, false, cx);
        assert!(!s.composer.read(cx).bot_keyboard.has_markup(), "selective=true must ignore non-target");
        s.apply_message_reply_markup(500, 1002, "ShopBot", "Confirm?", &selective_rk, true, cx);
        assert!(s.composer.read(cx).bot_keyboard.has_markup());
        assert_eq!(s.composer.read(cx).bot_keyboard.placeholder.as_deref(), Some("Pick Yes"));

        let rem = ReplyMarkup::ReplyKeyboardRemove(ReplyKeyboardRemove {
            remove_keyboard: true,
            selective: false,
        });
        s.apply_message_reply_markup(500, 1003, "ShopBot", "Removed", &rem, true, cx);
        assert!(!s.composer.read(cx).bot_keyboard.has_markup());

        let fr = ReplyMarkup::ForceReply(ForceReply {
            force_reply: true,
            input_field_placeholder: Some("Enter shipping address...".into()),
            selective: false,
        });
        s.apply_message_reply_markup(500, 1004, "ShopBot", "Where to ship?", &fr, true, cx);
        assert_eq!(s.composer.read(cx).replying_to.as_ref().map(|r| r.0), Some(1004));
        assert_eq!(
            s.composer.read(cx).bot_keyboard.placeholder.as_deref(),
            Some("Enter shipping address...")
        );

        // 5. Bot streaming_draft isolates from user's sidebar draft & clears on final NewMessage
        s.apply_update_event_with_pts(
            ChatId(500),
            Some(5),
            UpdateEvent::BotActivityChanged {
                chat_id: ChatId(500),
                bot_user_id: UserId(900),
                state: "streaming_draft".into(),
                detail: Some("Generating invoice...".into()),
            },
            cx,
        );
        assert_eq!(
            s.stage.read(cx).streaming_bot_draft,
            Some((900, "Generating invoice...".to_string()))
        );
        s.apply_update_event_with_pts(
            ChatId(500),
            Some(6),
            UpdateEvent::DraftUpdated {
                chat_id: ChatId(500),
                topic_id: None,
                draft: Some(DraftDto {
                    chat_id: 500,
                    topic_id: None,
                    text: "Generating invoice...".into(),
                    entities: Vec::new(),
                    reply_to_msg_id: Some(77),
                    date_ms: 100,
                }),
            },
            cx,
        );
        assert_eq!(
            s.sidebar.read(cx).drafts.get(&500).map(String::as_str),
            Some("my user draft"),
            "bot streaming DraftUpdated must NOT overwrite user's composer draft"
        );
        let final_bot_msg = MessageItem::new(
            MessageId(1005),
            ChatId(500),
            UserId(900),
            PeerId::Chat(ChatId(500)),
            ProtoMessageContent::plain_text("Invoice ready!"),
        );
        s.apply_update_event_with_pts(ChatId(500), Some(7), UpdateEvent::NewMessage(final_bot_msg), cx);
        assert!(
            s.stage.read(cx).streaming_bot_draft.is_none(),
            "final NewMessage from streaming bot must clear streaming_bot_draft"
        );

        // 6. OpenHtmlWidget queues pending_open_html_widget (NOT pending_open_url) & rejects unsafe schemes
        s.stage.update(cx, |st, scx| {
            st.handle_bubble_action(
                BubbleUiAction::Interactive(InteractiveCardAction::OpenHtmlWidget(
                    1001,
                    "javascript:alert(1)".into(),
                )),
                scx,
            );
            assert!(st.pending_open_html_widget.is_none());
            assert!(st.pending_open_url.is_none());
            st.handle_bubble_action(
                BubbleUiAction::Interactive(InteractiveCardAction::OpenHtmlWidget(
                    1001,
                    "https://widgets.ombhrum.com/card".into(),
                )),
                scx,
            );
            assert_eq!(
                st.pending_open_html_widget,
                Some((1001, "https://widgets.ombhrum.com/card".into(), Some(900)))
            );
            assert!(st.pending_open_url.is_none());
        });

        // 7. Zero plain-text callback leak from execute_hermes_inline_callback or ReplyKeyboard buttons
        let count_before = s.stage.read(cx).messages.len();
        s.execute_hermes_inline_callback("custom_cb_payload:99".into(), cx);
        assert_eq!(
            s.stage.read(cx).messages.len(),
            count_before,
            "non-slash callback MUST NEVER append plain text message to chat"
        );

        // 8. Group /cmd@bot aggregation
        s.miniapps.my_bots.push(BotRegistryEntry {
            bot_user_id: 901,
            username: "weather_bot".into(),
            display_name: "Weather Bot".into(),
            commands: vec![BotCommandSpec {
                command: "forecast".into(),
                description: "7-day forecast".into(),
            }],
            ..Default::default()
        });
        s.session_sync.chat_members_by_chat.insert(
            700,
            vec![ChatMemberItem {
                user_id: 901,
                role: "member".into(),
                admin_title: None,
                custom_title: None,
                admin_rights: 0,
                banned_rights: 0,
                until_date_ms: None,
                permissions_bitmask: 0,
                joined_at_ms: 0,
                username: Some("weather_bot".into()),
                first_name: Some("Weather".into()),
                last_name: None,
                is_bot: true,
                agent_id: None,
                avatar_shape: None,
                avatar_color: None,
            }],
        );
        let group_cmds = s.collect_group_bot_slash_commands(700, "en");
        assert_eq!(group_cmds.len(), 1);
        assert_eq!(group_cmds[0].command, "forecast");
        assert_eq!(group_cmds[0].bot_username, "weather_bot");
    });

    // 9. ReplyKeyboard special buttons open M4/M5 modals & NEVER send plain text
    for (btn, expected_check) in [
        (
            BotKeyboardButton::new("Phone", BotKeyboardButtonKind::RequestPhone),
            "share_contact",
        ),
        (
            BotKeyboardButton::new("Loc", BotKeyboardButtonKind::RequestLocation),
            "send_location",
        ),
        (
            BotKeyboardButton::new("Quiz", BotKeyboardButtonKind::RequestPollKind(Some("quiz".into()))),
            "create_poll_quiz",
        ),
        (
            BotKeyboardButton::new(
                "Peer",
                BotKeyboardButtonKind::RequestPeer {
                    request_id: 9,
                    peer_type: "user".into(),
                    user_is_bot: Some(false),
                    max_quantity: Some(1),
                },
            ),
            "choose_peer",
        ),
        (
            BotKeyboardButton::new("Buy Now", BotKeyboardButtonKind::Buy),
            "send_credits",
        ),
    ] {
        let msgs_before = shell.read(cx).stage.read(cx).messages.len();
        shell.update(cx, |s, cx| {
            s.modal_container.update(cx, |m, _| m.hide_all());
            s.composer.update(cx, |c, ccx| {
                c.pending_bot_keyboard_press = Some(btn);
                ccx.notify();
            });
        });
        {
            let s = shell.read(cx);
            assert_eq!(
                s.stage.read(cx).messages.len(),
                msgs_before,
                "{expected_check} must NOT send plain-text fallback message"
            );
            let dlg = &s.modal_container.read(cx).dialog;
            match expected_check {
                "share_contact" => assert!(matches!(dlg.kind, Some(ModalDialogKind::ShareContact))),
                "send_location" => assert!(matches!(dlg.kind, Some(ModalDialogKind::SendLocation))),
                "create_poll_quiz" => {
                    assert!(matches!(dlg.kind, Some(ModalDialogKind::CreatePoll)));
                    assert!(dlg.poll_quiz_mode);
                }
                "choose_peer" => assert!(matches!(
                    dlg.kind,
                    Some(ModalDialogKind::ChooseRequestedPeer { request_id: 9, .. })
                )),
                "send_credits" => assert!(matches!(dlg.kind, Some(ModalDialogKind::SendCredits { .. }))),
                _ => unreachable!(),
            }
        }
    }
}

#[tokio::test]
async fn test_m5_part2_live_http_roundtrip_all_8_bot_management_rpcs_callback_and_inline() {
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let seen_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_paths);

    let srv = tokio::spawn(async move {
        for _ in 0..12 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 16384];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let path = parts.next().unwrap_or("");
            seen_srv.lock().unwrap().push(format!("{method} {path}"));

            let (status, body) = match (method, path) {
                ("POST", p) if p.contains("/rotate-token") => (
                    "200 OK",
                    json!({
                        "success": true,
                        "bot_user_id": 901,
                        "bot_token": "901:ROTATED_LIVE_TOKEN_XYZ"
                    })
                    .to_string(),
                ),
                ("PUT", p) if p.contains("/privacy-mode") => (
                    "200 OK",
                    json!({
                        "success": true,
                        "bot_user_id": 901,
                        "can_read_all_group_messages": true
                    })
                    .to_string(),
                ),
                ("GET", p) if p.contains("/localized-info") => (
                    "200 OK",
                    json!([
                        {
                            "bot_user_id": 901,
                            "language_code": "zh",
                            "name": "天气助手",
                            "description": "实时天气查询",
                            "short_description": "天气",
                            "commands": [],
                            "updated_at_ms": 100
                        }
                    ])
                    .to_string(),
                ),
                ("PUT", p) if p.contains("/localized-info") => (
                    "200 OK",
                    json!({
                        "bot_user_id": 901,
                        "language_code": "zh",
                        "name": "天气助手 Pro",
                        "description": "全球天气",
                        "short_description": "天气Pro",
                        "commands": [],
                        "updated_at_ms": 101
                    })
                    .to_string(),
                ),
                ("GET", p) if p.contains("/media-previews") => (
                    "200 OK",
                    json!([
                        {
                            "preview_id": "pv_1",
                            "bot_user_id": 901,
                            "language_code": "en",
                            "media_type": "photo",
                            "file_id": "file_pv_1",
                            "caption": "Home Screen",
                            "is_story": false,
                            "sort_order": 0,
                            "created_at_ms": 100
                        }
                    ])
                    .to_string(),
                ),
                ("POST", p) if p.contains("/media-previews") => (
                    "200 OK",
                    json!({
                        "preview_id": "pv_2",
                        "bot_user_id": 901,
                        "language_code": "en",
                        "media_type": "video",
                        "file_id": "file_pv_2",
                        "caption": "Walkthrough",
                        "is_story": false,
                        "sort_order": 1,
                        "created_at_ms": 102
                    })
                    .to_string(),
                ),
                ("DELETE", p) if p.contains("/media-previews/pv_2") => {
                    ("200 OK", json!({"ok": true}).to_string())
                }
                ("POST", p) if p.contains("/transfer-ownership") => (
                    "200 OK",
                    json!({
                        "success": true,
                        "bot_user_id": 901,
                        "previous_owner_id": 42,
                        "new_owner_id": 77
                    })
                    .to_string(),
                ),
                ("GET", p) if p.contains("/api/v1/bots/inline-query") => (
                    "200 OK",
                    json!({
                        "query_id": "iq_99",
                        "bot_username": "weather_bot",
                        "query": "tokyo",
                        "next_offset": "10",
                        "results": [
                            {
                                "id": "res_tokyo",
                                "type": "article",
                                "title": "Tokyo 22C",
                                "description": "Clear sky",
                                "input_message_content": {
                                    "message_text": "Tokyo: 22C Clear"
                                }
                            }
                        ]
                    })
                    .to_string(),
                ),
                ("POST", p) if p.contains("/api/v1/messages") => (
                    "200 OK",
                    json!({
                        "message_id": 5555,
                        "pts": 12,
                        "pts_count": 1,
                        "date_ms": 1700000000000i64,
                        "sender_id": 42,
                        "chat_id": 500,
                        "text": "Tokyo: 22C Clear",
                        "via_bot_id": 901
                    })
                    .to_string(),
                ),
                ("POST", p) if p.contains("/api/v1/chats/500/callback") => (
                    "200 OK",
                    json!({
                        "ok": true,
                        "toast": "Approved!",
                        "updated_text": "Order #42 Approved"
                    })
                    .to_string(),
                ),
                _ => ("404 Not Found", json!({"error": "not found"}).to_string()),
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let client = TelegramClient::new_with_url(format!("http://{addr}"));
    client.set_auth_session(gpui_telegram_client::AuthResponse {
        user_id: 42,
        username: "alice".into(),
        session_id: "sess_1".into(),
        token: "tok_test".into(),
        first_name: Some("Alice".into()),
        created_at: None,
        expires_at: None,
    });
    let epoch = client.session_epoch();

    // All 8 BotFather Management RPCs
    let rot = client.rotate_bot_token(901).await.expect("rotate_bot_token");
    assert_eq!(rot.bot_token, "901:ROTATED_LIVE_TOKEN_XYZ");

    let priv_res = client
        .update_bot_privacy_mode(901, true)
        .await
        .expect("update_bot_privacy_mode");
    assert!(priv_res.can_read_all_group_messages);

    let loc_list = client
        .get_bot_localized_info(901, Some("zh"))
        .await
        .expect("get_bot_localized_info");
    assert_eq!(loc_list.len(), 1);
    assert_eq!(loc_list[0].name.as_deref(), Some("天气助手"));

    let loc_saved = client
        .update_bot_localized_info(
            901,
            &UpdateBotLocalizedInfoRequest {
                language_code: "zh".into(),
                name: Some("天气助手 Pro".into()),
                description: Some("全球天气".into()),
                short_description: Some("天气Pro".into()),
                commands: None,
            },
        )
        .await
        .expect("update_bot_localized_info");
    assert_eq!(loc_saved.name.as_deref(), Some("天气助手 Pro"));

    let pv_list = client
        .list_bot_media_previews(901, Some("en"))
        .await
        .expect("list_bot_media_previews");
    assert_eq!(pv_list.len(), 1);

    let pv_added = client
        .add_bot_media_preview(
            901,
            &AddBotMediaPreviewRequest {
                language_code: Some("en".into()),
                media_type: "video".into(),
                file_id: "file_pv_2".into(),
                caption: Some("Walkthrough".into()),
                is_story: None,
                sort_order: None,
            },
        )
        .await
        .expect("add_bot_media_preview");
    assert_eq!(pv_added.preview_id, "pv_2");

    client
        .delete_bot_media_preview(901, "pv_2")
        .await
        .expect("delete_bot_media_preview");

    let xfer = client
        .transfer_bot_ownership(
            901,
            &TransferBotOwnershipRequest {
                new_owner_user_id: 77,
                password: None,
            },
        )
        .await
        .expect("transfer_bot_ownership");
    assert_eq!(xfer.new_owner_id, 77);

    // Inline query + ExtendedSendMessageRequest + Callback query
    let iq = client
        .query_inline_bot(&InlineBotQueryRequest {
            bot_username: "weather_bot".into(),
            query: "tokyo".into(),
            chat_id: Some(500),
            offset: None,
            limit: Some(10),
        })
        .await
        .expect("query_inline_bot");
    assert_eq!(iq.results.len(), 1);
    assert_eq!(iq.results[0].id, "res_tokyo");

    let sent = client
        .send_message_extended(&ExtendedSendMessageRequest {
            chat_id: 500,
            text: Some("Tokyo: 22C Clear".into()),
            via_bot_id: Some(901),
            inline_result_id: Some("res_tokyo".into()),
            inline_query: Some("tokyo".into()),
            ..Default::default()
        })
        .await
        .expect("send_message_extended");
    assert_eq!(sent.message_id, 5555);
    assert_eq!(sent.via_bot_id, Some(901));

    let cb = client
        .send_chat_callback_with_token("tok_test", epoch, 500, 1001, "order:approve:42")
        .await
        .expect("send_chat_callback_with_token");
    assert_eq!(cb.toast.as_deref(), Some("Approved!"));

    drop(srv);
    let paths = seen_paths.lock().unwrap();
    assert_eq!(paths.len(), 11, "all 11 real HTTP endpoints hit: {:?}", *paths);
}
