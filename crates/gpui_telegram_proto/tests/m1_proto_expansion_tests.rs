use gpui_telegram_core::types::{ChatId, MessageId, PeerId, UserId};
use gpui_telegram_proto::message::{
    validate_message_entities, validate_signed_utf16_range, AnimationItem, CallItem, ContactItem,
    DiceItem, EntityValidationError, ForceReply, HtmlWidgetItem, InlineKeyboardButton,
    InlineKeyboardMarkup, KeyboardButton, KeyboardButtonPollType, KeyboardButtonRequestPeer,
    LiveLocationItem, LocationItem, LoginUrl, MessageContent, MessageEntity, MessageEntityType,
    MessageItem, ReplyKeyboardMarkup, ReplyKeyboardRemove, ReplyMarkup, ServiceActionItem,
    StickerItem, VenueItem, WebAppInfo, WebPageItem,
};
use gpui_telegram_proto::payments::payments_checkout_process::{
    CardField, CheckoutResult, FormUpdate, InformationField, Mode, PaymentsCheckoutProcess,
    SubmitState,
};
use gpui_telegram_proto::sync::{GroupCallParticipantDto, UpdateEvent};
use gpui_telegram_proto::ws::SendMessageRequest;

#[test]
fn test_all_24_message_entity_types_serde_roundtrip() {
    let variants = vec![
        MessageEntityType::Bold,
        MessageEntityType::Italic,
        MessageEntityType::Underline,
        MessageEntityType::Strikethrough,
        MessageEntityType::Spoiler,
        MessageEntityType::Code,
        MessageEntityType::Pre {
            language: Some("rust".into()),
        },
        MessageEntityType::Url,
        MessageEntityType::TextUrl {
            url: "https://connect.ombhrum.com".into(),
        },
        MessageEntityType::Mention,
        MessageEntityType::Hashtag,
        MessageEntityType::BotCommand,
        MessageEntityType::CustomEmoji {
            document_id: 987654321,
        },
        MessageEntityType::Blockquote { collapsed: false },
        MessageEntityType::Blockquote { collapsed: true },
        MessageEntityType::MentionName { user_id: 424242 },
        MessageEntityType::Email,
        MessageEntityType::Phone,
        MessageEntityType::Cashtag,
        MessageEntityType::BankCard,
        MessageEntityType::FormattedDate {
            timestamp: 1_760_000_000,
            format: Some("r".into()),
        },
        MessageEntityType::FormattedDate {
            timestamp: 1_760_000_001,
            format: None,
        },
        MessageEntityType::DiffInsert,
        MessageEntityType::DiffDelete,
        MessageEntityType::DiffReplace,
    ];

    for variant in variants {
        let entity = MessageEntity::new(0, 4, variant.clone());
        let json = serde_json::to_string(&entity).expect("serialize entity");
        let decoded: MessageEntity = serde_json::from_str(&json).expect("deserialize entity");
        assert_eq!(decoded, entity);
    }

    // Legacy / omitted collapsed field defaults to false
    let blockquote_legacy: MessageEntityType =
        serde_json::from_str(r#"{"type":"Blockquote","value":{}}"#).expect("legacy blockquote");
    assert_eq!(blockquote_legacy, MessageEntityType::Blockquote { collapsed: false });
}

#[test]
fn test_utf16_entity_validation_surrogates_cjk_and_bounds() {
    let text = "Hi 你好 🚀 👨‍👩‍👧‍👦 🇺🇸!";
    let units: Vec<u16> = text.encode_utf16().collect();

    // Valid spans: ASCII "Hi", CJK "你好", astral rocket "🚀", ZWJ family, flag
    let e_hi = MessageEntity::from_str_subslice(text, "Hi", MessageEntityType::Bold).unwrap();
    let e_cjk = MessageEntity::from_str_subslice(text, "你好", MessageEntityType::Italic).unwrap();
    let e_rocket =
        MessageEntity::from_str_subslice(text, "🚀", MessageEntityType::Spoiler).unwrap();
    let e_family =
        MessageEntity::from_str_subslice(text, "👨‍👩‍👧‍👦", MessageEntityType::Underline).unwrap();
    let e_flag =
        MessageEntity::from_str_subslice(text, "🇺🇸", MessageEntityType::Code).unwrap();
    assert_eq!(e_rocket.length, 2);
    validate_message_entities(text, &[e_hi, e_cjk, e_rocket.clone(), e_family, e_flag])
        .expect("valid UTF-16 spans");

    // Zero length rejected
    let zero_len = MessageEntity::new(0, 0, MessageEntityType::Bold);
    assert_eq!(
        zero_len.validate_utf16_units(&units),
        Err(EntityValidationError::ZeroLength)
    );

    // Out-of-bounds rejected
    let oob = MessageEntity::new(0, (units.len() as u32) + 1, MessageEntityType::Bold);
    assert!(matches!(
        oob.validate_utf16_units(&units),
        Err(EntityValidationError::OutOfBounds { .. })
    ));

    // Overflow rejected
    let ovf = MessageEntity::new(u32::MAX, 2, MessageEntityType::Bold);
    assert!(matches!(
        ovf.validate_utf16_units(&units),
        Err(EntityValidationError::OffsetOverflow { .. })
    ));

    // Surrogate split: high surrogate only (ends mid-pair)
    let split_high = MessageEntity::new(e_rocket.offset, 1, MessageEntityType::Bold);
    assert_eq!(
        split_high.validate_utf16_units(&units),
        Err(EntityValidationError::SurrogateBoundarySplit {
            index: (e_rocket.offset + 1) as usize
        })
    );

    // Surrogate split: low surrogate start (starts mid-pair)
    let split_low = MessageEntity::new(e_rocket.offset + 1, 1, MessageEntityType::Bold);
    assert_eq!(
        split_low.validate_utf16_units(&units),
        Err(EntityValidationError::SurrogateBoundarySplit {
            index: (e_rocket.offset + 1) as usize
        })
    );

    // Signed helper checks negative offset and non-positive length
    assert_eq!(
        validate_signed_utf16_range(text, -1, 2),
        Err(EntityValidationError::NegativeOffset(-1))
    );
    assert_eq!(
        validate_signed_utf16_range(text, 0, 0),
        Err(EntityValidationError::NonPositiveLength(0))
    );
    assert_eq!(
        validate_signed_utf16_range(text, e_rocket.offset as i64, 2),
        Ok((e_rocket.offset, 2))
    );
}

#[test]
fn test_all_11_new_message_content_variants_and_envelope_meta_serde() {
    let items = vec![
        MessageContent::Sticker(StickerItem {
            file_id: "stk_1".into(),
            emoji: Some("🔥".into()),
            set_name: Some("fabushi_pack".into()),
            width: 512,
            height: 512,
            is_animated: true,
            is_video: false,
            mime_type: Some("application/x-tgsticker".into()),
            thumbnail: None,
            size_bytes: 12_345,
        }),
        MessageContent::Animation(AnimationItem {
            file_id: "gif_1".into(),
            file_name: Some("cat.mp4".into()),
            mime_type: "video/mp4".into(),
            width: 320,
            height: 240,
            duration_seconds: 4,
            size_bytes: 99_000,
            thumbnail: None,
            caption: Some("cat".into()),
        }),
        MessageContent::Contact(ContactItem {
            phone_number: "+14155550199".into(),
            first_name: "Alice".into(),
            last_name: Some("Smith".into()),
            user_id: Some(77),
            vcard: None,
        }),
        MessageContent::Location(LocationItem {
            latitude: 37.7749,
            longitude: -122.4194,
            horizontal_accuracy: Some(15.0),
        }),
        MessageContent::LiveLocation(LiveLocationItem {
            latitude: 35.6762,
            longitude: 139.6503,
            horizontal_accuracy: Some(5.0),
            live_period_seconds: 900,
            heading: Some(180),
            proximity_alert_radius: Some(100),
            expires_at_ms: Some(1_760_000_900_000),
        }),
        MessageContent::Venue(VenueItem {
            latitude: 51.5074,
            longitude: -0.1278,
            title: "Coffee Bar".into(),
            address: "10 Downing St".into(),
            foursquare_id: Some("fsq_123".into()),
            foursquare_type: Some("food/cafe".into()),
        }),
        MessageContent::WebPage(WebPageItem {
            url: "https://connect.ombhrum.com/blog".into(),
            display_url: Some("connect.ombhrum.com/blog".into()),
            site_name: Some("Fabushi".into()),
            title: Some("Release Notes".into()),
            description: Some("Full parity".into()),
            image_url: None,
            media_type: Some("article".into()),
            has_instant_view: true,
            force_large_media: false,
            force_small_media: false,
        }),
        MessageContent::Dice(DiceItem {
            emoji: "🎲".into(),
            value: 6,
        }),
        MessageContent::Call(CallItem {
            call_id: "call_abc".into(),
            is_video: true,
            duration_seconds: Some(125),
            discard_reason: Some("hangup".into()),
        }),
        MessageContent::ServiceAction(ServiceActionItem {
            action: "chat_title_changed".into(),
            text: "Alice changed the group name".into(),
            actor_user_id: Some(10),
            target_user_ids: vec![20, 30],
            payload_json: Some(r#"{"title":"Core"}"#.into()),
        }),
        MessageContent::HtmlWidget(HtmlWidgetItem {
            widget_id: "w_weather_1".into(),
            bot_id: 9001,
            title: "Weather Card".into(),
            widget_url: "https://connect.ombhrum.com/widgets/weather".into(),
            height_px: Some(260),
            state_json: Some(r#"{"city":"SF"}"#.into()),
            fallback_text: Some("SF 20C".into()),
        }),
    ];

    for content in items {
        let json = serde_json::to_string(&content).expect("serialize content");
        let decoded: MessageContent = serde_json::from_str(&json).expect("deserialize content");
        assert_eq!(decoded, content);
    }

    // Envelope metadata & backward-compatible omission when defaults
    let plain = MessageItem::new(
        MessageId(1),
        ChatId(100),
        UserId(1),
        PeerId::Chat(ChatId(100)),
        MessageContent::plain_text("hello"),
    );
    let plain_json = serde_json::to_string(&plain).unwrap();
    assert!(!plain_json.contains("grouped_id"));
    assert!(!plain_json.contains("media_spoiler"));
    assert!(!plain_json.contains("invert_caption"));
    assert!(!plain_json.contains("reply_markup"));

    let enriched = plain
        .with_grouped_id(8888)
        .with_media_spoiler(true)
        .with_invert_caption(true)
        .with_ttl_seconds(60)
        .with_reply_markup(ReplyMarkup::ForceReply(ForceReply {
            force_reply: true,
            input_field_placeholder: Some("Type answer".into()),
            selective: true,
        }));
    let meta = enriched.envelope_meta();
    assert_eq!(meta.grouped_id, Some(8888));
    assert!(meta.media_spoiler);
    assert!(meta.invert_caption);
    assert_eq!(meta.ttl_seconds, Some(60));
    let roundtrip: MessageItem =
        serde_json::from_str(&serde_json::to_string(&enriched).unwrap()).unwrap();
    assert_eq!(roundtrip, enriched);

    let ws_req = SendMessageRequest::new(ChatId(10), 123, MessageContent::plain_text("hi"));
    let ws_json = serde_json::to_string(&ws_req).unwrap();
    assert!(!ws_json.contains("media_spoiler"));
    let ws_rt: SendMessageRequest = serde_json::from_str(&ws_json).unwrap();
    assert_eq!(ws_rt, ws_req);
}

#[test]
fn test_reply_markup_union_and_inline_keyboard_backward_compat() {
    // Legacy 4-field InlineKeyboardButton deserializes and omits unset new fields
    let legacy_json = r#"{"text":"Open","callback_data":"cb:1"}"#;
    let btn: InlineKeyboardButton = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(btn, InlineKeyboardButton::callback("Open", "cb:1"));
    assert_eq!(serde_json::to_string(&btn).unwrap(), legacy_json);

    let rich_row = vec![
        InlineKeyboardButton::url("Docs", "https://connect.ombhrum.com/api"),
        InlineKeyboardButton::web_app("App", "https://connect.ombhrum.com/miniapps/bot/app"),
        InlineKeyboardButton::switch_inline_query("Share", "cats"),
        InlineKeyboardButton::switch_inline_query_current_chat("Here", "dogs"),
        InlineKeyboardButton::copy_text("Copy", "CODE-123"),
        InlineKeyboardButton::login_url(
            "Sign In",
            LoginUrl {
                url: "https://connect.ombhrum.com/login".into(),
                forward_text: Some("Log in".into()),
                bot_username: Some("fabushi_ai_bot".into()),
                request_write_access: true,
            },
        ),
        InlineKeyboardButton::pay("Pay $5"),
    ];
    assert_eq!(
        rich_row[1].effective_web_app_url(),
        Some("https://connect.ombhrum.com/miniapps/bot/app")
    );

    let markups = vec![
        ReplyMarkup::InlineKeyboard(InlineKeyboardMarkup {
            inline_keyboard: vec![rich_row],
        }),
        ReplyMarkup::ReplyKeyboard(ReplyKeyboardMarkup {
            keyboard: vec![vec![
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
                KeyboardButton {
                    text: "Create Quiz".into(),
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
                    web_app: Some(WebAppInfo {
                        url: "https://connect.ombhrum.com/miniapps/a/b".into(),
                    }),
                    ..Default::default()
                },
            ]],
            resize: true,
            one_time: true,
            persistent: false,
            selective: false,
            input_field_placeholder: Some("Choose an action".into()),
        }),
        ReplyMarkup::ReplyKeyboardRemove(ReplyKeyboardRemove {
            remove_keyboard: true,
            selective: true,
        }),
        ReplyMarkup::ForceReply(ForceReply::default()),
    ];

    for m in markups {
        let j = serde_json::to_string(&m).unwrap();
        let d: ReplyMarkup = serde_json::from_str(&j).unwrap();
        assert_eq!(d, m);
    }
}

#[test]
fn test_all_5_new_update_event_variants_serde() {
    let events = vec![
        UpdateEvent::CallbackQueryAnswered {
            query_id: "cbq_1".into(),
            chat_id: ChatId(10),
            message_id: MessageId(20),
            text: Some("Saved!".into()),
            show_alert: true,
            url: None,
        },
        UpdateEvent::GroupCallUpdated {
            chat_id: ChatId(11),
            room_id: "room_9".into(),
            participants: vec![GroupCallParticipantDto {
                user_id: UserId(1),
                muted: false,
                hand_raised: true,
                screen_sharing: false,
                video_enabled: true,
            }],
            active_speakers: vec![UserId(1)],
            screen_sharer: None,
        },
        UpdateEvent::SecretChatUpdated {
            chat_id: ChatId(12),
            state: "ready".into(),
            peer_public_key_b64: Some("AAAA".into()),
            key_fingerprint: Some("fp_1234".into()),
            ttl_seconds: Some(30),
        },
        UpdateEvent::AdminLogEntryAdded {
            chat_id: ChatId(13),
            entry_id: 909,
        },
        UpdateEvent::JoinRequestUpdated {
            chat_id: ChatId(14),
            user_id: UserId(88),
            status: "pending".into(),
        },
    ];

    for ev in events {
        let j = serde_json::to_string(&ev).unwrap();
        let d: UpdateEvent = serde_json::from_str(&j).unwrap();
        assert_eq!(d, ev);
    }
}

#[test]
fn test_payments_checkout_process_genuine_state_machine() {
    let mut proc = PaymentsCheckoutProcess::with_invoice("inv_m1", Mode::Payment);
    assert!(proc.is_active());
    assert_eq!(proc.total_amount(), 0);

    // Reject negative total_amount and empty currency on form update
    assert!(proc
        .handle_form_update(FormUpdate {
            form_id: 1,
            total_amount: -50,
            currency: "USD".into(),
            shipping_options: vec![],
        })
        .is_err());
    assert!(proc
        .handle_form_update(FormUpdate {
            form_id: 1,
            total_amount: 1000,
            currency: "   ".into(),
            shipping_options: vec![],
        })
        .is_err());

    // Valid form update + shipping pricing + shipping selection + tips
    proc.handle_form_update(FormUpdate {
        form_id: 42,
        total_amount: 2500,
        currency: "usd".into(),
        shipping_options: vec!["standard".into(), "express".into()],
    })
    .unwrap();
    assert_eq!(proc.submit_state, SubmitState::Validated);
    assert_eq!(proc.currency, "USD");
    assert_eq!(proc.total_amount(), 2500);

    proc.register_shipping_price("standard", 300).unwrap();
    proc.register_shipping_price("express", 900).unwrap();
    assert!(proc.register_shipping_price("express", -1).is_err());

    // Reject empty or unlisted shipping option
    assert!(proc.choose_shipping_option("").is_err());
    assert!(proc.choose_shipping_option("teleport").is_err());
    proc.choose_shipping_option("express").unwrap();
    assert_eq!(proc.selected_shipping_option.as_deref(), Some("express"));
    assert_eq!(proc.total_amount(), 3400);

    // Tips validation (negative, max cap, valid)
    proc.max_tip_amount = Some(500);
    assert!(proc.choose_tips(-10).is_err());
    assert!(proc.choose_tips(501).is_err());
    proc.choose_tips(250).unwrap();
    assert_eq!(proc.total_amount(), 3650);

    // Information & card errors reset submit_state
    proc.show_information_error(InformationField::Email, "Invalid email");
    assert_eq!(proc.submit_state, SubmitState::None);
    assert!(proc.active_information_error.is_some());
    proc.show_card_error(CardField::Cvc, "Bad CVC");
    assert!(proc.active_card_error.is_some());

    // Edit payment method clears card error
    proc.edit_payment_method().unwrap();
    assert!(proc.active_card_error.is_none());
    assert!(proc.payment_method_edited);

    // Form update removing previously selected shipping clears selection
    proc.handle_form_update(FormUpdate {
        form_id: 43,
        total_amount: 2500,
        currency: "USD".into(),
        shipping_options: vec!["standard".into()],
    })
    .unwrap();
    assert_eq!(proc.selected_shipping_option, None);

    // Paid invoice idempotency + rejects subsequent shipping/tips/payment-method edits
    assert_eq!(proc.invoice_paid().unwrap(), CheckoutResult::Paid);
    assert_eq!(proc.invoice_paid().unwrap(), CheckoutResult::Paid);
    assert!(proc.choose_shipping_option("standard").is_err());
    assert!(proc.choose_tips(100).is_err());
    assert!(proc.edit_payment_method().is_err());

    // Receipt mode rejects payment start, shipping, and tips
    let mut receipt = PaymentsCheckoutProcess::with_invoice("inv_rcpt", Mode::Receipt);
    assert!(receipt.register_payment_start().is_err());
    assert!(receipt.choose_shipping_option("standard").is_err());
    assert!(receipt.choose_tips(50).is_err());
}
