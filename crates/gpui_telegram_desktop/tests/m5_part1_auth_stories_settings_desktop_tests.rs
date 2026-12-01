//! M5 Part 1 Desktop Integration & Regression Tests:
//! - Genuine local P-256 WebAuthn Passkey keystore (0o600, monotonic sign_count, assertion format)
//! - QR pairing URI/token extraction & Active Sessions approval flow
//! - Dev-guarded Alipay simulate switch
//! - 14 Privacy Categories + Exceptions & Hide Read Time
//! - Complete Folders reorder + Shareable Folder Links state
//! - Local Storage Auto-Download + Custom Download Path persistence
//! - Stories CreateStory / StoriesViewer modal state & Zero-Telegram business string purity

use gpui_telegram_desktop::app::preferences::AppPreferences;
use gpui_telegram_desktop::views::auth::local_passkey_store::{
    find_local_credential_for_login, generate_and_store_p256_credential, keystore_path,
    remove_local_credential, sign_webauthn_assertion,
};
use gpui_telegram_desktop::views::auth::{extract_qr_pair_token, AuthWizardView};
use gpui_telegram_desktop::views::boxes::modal_types::{ModalDialogKind, StorySlideEntry};
use gpui_telegram_desktop::views::modal_boxes_suite::ActiveModalDialog;
use gpui_telegram_desktop::views::settings::sections::{
    SettingsActiveSessionsSections, SettingsBusinessSections, SettingsFoldersSections,
    SettingsLocalStorageSections, SettingsPasskeysSections, SettingsPrivacySecuritySections,
};
use gpui_telegram_proto::contracts::{ChatFolderDto, FolderShareLinkDto, PrivacyExceptionsDto};

#[test]
fn test_m5_part1_local_p256_passkey_keystore_and_monotonic_assertion() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = "https://connect.ombhrum.com/";

    let (rec, reg_body) = generate_and_store_p256_credential(
        dir.path(),
        server,
        42,
        "alice",
        "Devbox Desktop",
    )
    .expect("generate P-256 passkey");
    assert!(rec.credential_id.starts_with("pk_"));
    assert_eq!(rec.algorithm, "ES256");
    assert_eq!(rec.sign_count, 0);
    assert_eq!(reg_body["credential_id"], rec.credential_id);
    assert!(reg_body["public_key"].as_str().is_some_and(|s| !s.is_empty()));

    let ks_file = keystore_path(dir.path());
    assert!(ks_file.exists(), "keystore file must exist at global/passkey_keystore.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&ks_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "passkey keystore must be 0o600");
    }

    let found = find_local_credential_for_login(dir.path(), "https://connect.ombhrum.com", Some("alice"))
        .expect("find stored credential");
    assert_eq!(found.credential_id, rec.credential_id);

    // Sign twice and verify sign_count advances monotonically (1 -> 2)
    let a1 = sign_webauthn_assertion(dir.path(), &rec.credential_id, "ch_1", "connect.ombhrum.com")
        .expect("sign assertion 1");
    assert_eq!(a1["credential_id"], rec.credential_id);
    assert!(a1["signature"].as_str().is_some_and(|s| !s.is_empty()));

    let after1 = find_local_credential_for_login(dir.path(), server, Some("alice")).unwrap();
    assert_eq!(after1.sign_count, 1);

    let _a2 = sign_webauthn_assertion(dir.path(), &rec.credential_id, "ch_2", "connect.ombhrum.com")
        .expect("sign assertion 2");
    let after2 = find_local_credential_for_login(dir.path(), server, Some("alice")).unwrap();
    assert_eq!(after2.sign_count, 2);

    assert!(remove_local_credential(dir.path(), &rec.credential_id).unwrap());
    assert!(find_local_credential_for_login(dir.path(), server, Some("alice")).is_none());
}

#[test]
fn test_m5_part1_qr_pair_token_extraction_and_active_sessions_approval() {
    assert_eq!(
        extract_qr_pair_token("tg://login?token=pair_abc123"),
        Some("pair_abc123".to_string())
    );
    assert_eq!(
        extract_qr_pair_token("  pair_xyz789  "),
        Some("pair_xyz789".to_string())
    );
    assert_eq!(extract_qr_pair_token("   "), None);
    assert_eq!(extract_qr_pair_token("https://example.com/no-token"), None);

    let mut sessions = SettingsActiveSessionsSections::new_live();
    sessions.qr_pair_input = "tg://login?token=pair_live_999".to_string();
    assert!(sessions.submit_qr_pair_approval());
    assert_eq!(
        sessions.pending_approve_qr_token.as_deref(),
        Some("pair_live_999")
    );
}

#[test]
fn test_m5_part1_dev_alipay_simulate_guard_defaults_closed() {
    if std::env::var("GPUI_ALLOW_ALIPAY_SIMULATE").as_deref() != Ok("1") {
        assert!(!AuthWizardView::is_dev_alipay_simulate_enabled());
    }
}

#[test]
fn test_m5_part1_settings_privacy_14_categories_folders_and_passkeys() {
    let mut priv_sec = SettingsPrivacySecuritySections::new_live();
    assert_eq!(priv_sec.phone_discovery_privacy, "Everybody");
    assert_eq!(priv_sec.voice_messages_privacy, "Everybody");
    assert_eq!(priv_sec.bio_privacy, "Everybody");
    assert_eq!(priv_sec.birthday_privacy, "Contacts");
    assert_eq!(priv_sec.gifts_privacy, "Everybody");
    assert_eq!(priv_sec.saved_music_privacy, "Everybody");
    assert_eq!(priv_sec.messages_privacy, "Everybody");
    assert_eq!(priv_sec.p2p_calls_privacy, "Contacts");
    assert!(!priv_sec.hide_read_time);
    priv_sec.privacy_exceptions.insert(
        "phone_privacy".to_string(),
        PrivacyExceptionsDto {
            allow_user_ids: vec![10, 20],
            deny_user_ids: vec![30],
        },
    );
    assert_eq!(priv_sec.privacy_exceptions["phone_privacy"].allow_user_ids, vec![10, 20]);

    // Folders reorder + self-hosted links
    let mut folders = SettingsFoldersSections::new();
    folders.sync_folder_dtos(
        vec![
            ChatFolderDto { id: 1, title: "Unread".into(), sort_order: 1, ..Default::default() },
            ChatFolderDto { id: 2, title: "Work".into(), sort_order: 2, ..Default::default() },
        ],
        vec![(101, "General".into())],
    );
    assert!(folders.move_folder_by(2, -1));
    let reordered = folders.pending_reorder_folders.take().expect("reordered dtos");
    assert_eq!(reordered[0].id, 2);
    assert_eq!(reordered[0].sort_order, 1);
    assert_eq!(reordered[1].id, 1);
    assert_eq!(reordered[1].sort_order, 2);

    folders.sync_folder_links(
        2,
        vec![FolderShareLinkDto {
            slug: "fl_abc".into(),
            url: "https://connect.ombhrum.com/addlist/fl_abc".into(),
            title: "Work".into(),
            folder_id: 2,
            chat_ids: vec![101],
            created_at_ms: 1700000000,
        }],
    );
    assert!(!folders.folder_links_by_id[&2][0].url.contains("t.me"));

    // Passkeys server sync
    let mut pk = SettingsPasskeysSections::new_live();
    pk.sync_from_server_passkeys(&[serde_json::json!({
        "credential_id": "pk_srv_1",
        "device_name": "Linux Laptop",
        "created_at_ms": 1700000000000i64
    })]);
    assert_eq!(pk.passkeys.len(), 1);
    assert_eq!(pk.credential_ids_by_id.get(&1).map(String::as_str), Some("pk_srv_1"));
}

#[test]
fn test_m5_part1_preferences_download_path_auto_download_stories_modal_and_purity() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut prefs = AppPreferences::default();
    prefs.download_path = Some("/tmp/fabushi_custom_dl".to_string());
    prefs.auto_download.photos = true;
    prefs.auto_download.videos = false;
    prefs.auto_download.files = true;
    prefs.auto_download.max_file_size_mb = 25;
    prefs.save_to_dir(dir.path()).expect("save prefs");

    let loaded = AppPreferences::load_from_dir(dir.path()).expect("load saved prefs");
    assert_eq!(loaded.download_path.as_deref(), Some("/tmp/fabushi_custom_dl"));
    assert!(!loaded.auto_download.videos);
    assert!(loaded.auto_download.files);
    assert_eq!(loaded.auto_download.max_file_size_mb, 25);

    let ls = SettingsLocalStorageSections::new();
    assert!(ls.auto_download_photos);
    assert_eq!(ls.auto_download_max_mb, 10);

    // Business subtitle purity (no t.me!)
    let biz = SettingsBusinessSections::new();
    assert!(!biz.lng_business_subtitle_chat_links().contains("t.me"));

    // Stories modal CreateStory & StoriesViewer
    let mut dlg = ActiveModalDialog::new(Vec::new());
    dlg.open(ModalDialogKind::CreateStory, Vec::new());
    assert!(dlg.has_text_input());
    dlg.story_media_path = Some("/tmp/sample.jpg".to_string());
    dlg.privacy_allow_user_ids.push(7);
    dlg.close();
    assert!(dlg.story_media_path.is_none());
    assert!(dlg.privacy_allow_user_ids.is_empty());

    dlg.sync_stories(vec![StorySlideEntry {
        story_id: "st_1".into(),
        user_id: 42,
        peer_name: "Alice".into(),
        media_id: None,
        local_media_path: None,
        media_type: "text".into(),
        caption: "Hello".into(),
        privacy: "contacts".into(),
        views_count: 3,
        is_viewed: false,
        created_at_ms: 1700000000000,
        expires_at_ms: 1700086400000,
        is_mine: true,
        my_reaction: None,
        bg_color: 0x3390EC,
    }]);
    assert_eq!(dlg.stories.len(), 1);
}
