//! Comprehensive tests for hardened local Passkey keystore, interactive Passkey login ceremony
//! anti-regression contracts, and standardized Settings → Privacy & Security → Passkeys workflows.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use sha2::{Digest as _, Sha256};

use gpui_telegram_desktop::views::auth::auth_wizard_state::{
    LoginWizardStep, PasskeyCeremonyPhase,
};
use gpui_telegram_desktop::views::auth::local_passkey_store::{
    find_local_credential_by_id, generate_and_store_protected_p256_credential, keystore_path,
    local_credential_metadata_map, rename_local_credential, sign_webauthn_assertion,
    sign_webauthn_assertion_verified, upgrade_legacy_credential_protection, LocalPasskeyMeta,
    LocalPasskeyRecord, PasskeyProtectionMode, PasskeyVerificationInput,
};
use gpui_telegram_desktop::views::settings::sections::{
    PasskeySettingsInputField, SettingsPasskeysSections, SettingsPrivacySecuritySections,
};
use gpui_telegram_desktop::views::settings::settings_search::SettingsSearch;
use gpui_telegram_desktop::views::settings::settings_type::SettingsSectionType;

fn verify_es256_assertion(assertion: &serde_json::Value, public_key_b64: &str) -> (u8, u32) {
    let cd_bytes = URL_SAFE_NO_PAD
        .decode(assertion["client_data_json"].as_str().unwrap())
        .expect("decode client_data_json");
    let auth_data = URL_SAFE_NO_PAD
        .decode(assertion["authenticator_data"].as_str().unwrap())
        .expect("decode authenticator_data");
    assert!(auth_data.len() >= 37);
    let sig_der = URL_SAFE_NO_PAD
        .decode(assertion["signature"].as_str().unwrap())
        .expect("decode signature");
    let pub_bytes = URL_SAFE_NO_PAD
        .decode(public_key_b64)
        .expect("decode public_key_b64");
    let vk = VerifyingKey::from_sec1_bytes(&pub_bytes).expect("parse P-256 SEC1 public key");

    let mut signed = Vec::with_capacity(auth_data.len() + 32);
    signed.extend_from_slice(&auth_data);
    signed.extend_from_slice(&Sha256::digest(&cd_bytes));
    let sig = Signature::from_der(&sig_der).expect("parse DER signature");
    let normalized = sig.normalize_s().unwrap_or(sig);
    vk.verify(&signed, &normalized)
        .expect("ES256 WebAuthn assertion signature must verify");

    let flags = auth_data[32];
    let sign_count = u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]);
    (flags, sign_count)
}

fn write_legacy_raw_p256_record(
    app_root: &Path,
    credential_id: &str,
    server_url: &str,
) -> LocalPasskeyRecord {
    let mut sk_bytes = [0u8; 32];
    getrandom::getrandom(&mut sk_bytes).unwrap();
    let sk = SigningKey::from_bytes((&sk_bytes).into()).unwrap();
    let pk_b64 = URL_SAFE_NO_PAD.encode(sk.verifying_key().to_encoded_point(false).as_bytes());
    let sk_b64 = URL_SAFE_NO_PAD.encode(sk.to_bytes().as_slice());

    let rec = LocalPasskeyRecord {
        credential_id: credential_id.to_string(),
        server_url: server_url.to_string(),
        user_id: 42,
        username: "legacy_alice".to_string(),
        device_name: "Legacy Mac".to_string(),
        algorithm: "ES256".to_string(),
        private_key_b64: sk_b64,
        public_key_b64: pk_b64,
        sign_count: 0,
        created_at_ms: 1_700_000_000_000,
    };
    let path = keystore_path(app_root);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let payload = serde_json::json!({ "records": [rec.clone()] }).to_string();
    fs::write(&path, payload).unwrap();
    rec
}

#[test]
fn test_pin_protected_passkey_encryption_verification_and_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let server = "https://connect.ombhrum.com/";

    // 1. Create PIN-protected passkey: private key MUST be encrypted on disk, never plaintext
    let (rec, reg_body) = generate_and_store_protected_p256_credential(
        tmp.path(),
        server,
        1001,
        "alice",
        "Alice Studio",
        PasskeyProtectionMode::PasskeyPin,
        Some("2468"),
    )
    .expect("generate PIN-protected passkey");

    assert_eq!(rec.protection_mode(), PasskeyProtectionMode::PasskeyPin);
    assert!(
        rec.private_key_b64.starts_with("enc:v1:pin:"),
        "private key must be encrypted with enc:v1:pin envelope"
    );
    assert_eq!(reg_body["credential_id"], rec.credential_id);
    assert_eq!(reg_body["device_name"], "Alice Studio");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(keystore_path(tmp.path()))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "passkey_keystore.json must have 0600 permissions");
    }

    // 2. Unverified legacy sign_webauthn_assertion MUST reject protected keys
    let unverified_err = sign_webauthn_assertion(
        tmp.path(),
        &rec.credential_id,
        "challenge_unverified",
        "connect.ombhrum.com",
    )
    .expect_err("legacy unverified signer must reject encrypted keys");
    assert!(unverified_err.contains("Protected passkey"));

    // 3. Missing PIN and wrong PIN MUST fail closed without incrementing sign_count
    assert!(sign_webauthn_assertion_verified(
        tmp.path(),
        &rec.credential_id,
        "challenge_no_pin",
        "connect.ombhrum.com",
        PasskeyVerificationInput {
            os_verified: false,
            pin: None,
        },
    )
    .is_err());

    assert!(sign_webauthn_assertion_verified(
        tmp.path(),
        &rec.credential_id,
        "challenge_wrong_pin",
        "connect.ombhrum.com",
        PasskeyVerificationInput {
            os_verified: false,
            pin: Some("9999"),
        },
    )
    .is_err());

    let after_failed = find_local_credential_by_id(tmp.path(), server, &rec.credential_id).unwrap();
    assert_eq!(
        after_failed.sign_count, 0,
        "failed PIN verification must not advance sign_count"
    );

    // 4. Correct PIN succeeds with UP|UV (0x05), increments sign_count, updates last_used_at_ms
    let assertion = sign_webauthn_assertion_verified(
        tmp.path(),
        &rec.credential_id,
        "challenge_ok_1",
        "connect.ombhrum.com",
        PasskeyVerificationInput {
            os_verified: false,
            pin: Some("2468"),
        },
    )
    .expect("verified signing with correct PIN must succeed");

    let (flags, sign_count) = verify_es256_assertion(&assertion, &rec.public_key_b64);
    assert_eq!(flags, 0x05, "verified passkey assertion must set UP|UV (0x05)");
    assert_eq!(sign_count, 1);

    let meta_map = local_credential_metadata_map(tmp.path(), server);
    let (mode, meta) = meta_map.get(&rec.credential_id).expect("local meta entry");
    assert_eq!(*mode, PasskeyProtectionMode::PasskeyPin);
    assert!(meta.last_used_at_ms > 0);
}

#[test]
fn test_legacy_key_blocks_silent_login_and_upgrades_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    let server = "https://connect.ombhrum.com";
    let legacy = write_legacy_raw_p256_record(tmp.path(), "pk_legacy_1", server);
    assert_eq!(legacy.protection_mode(), PasskeyProtectionMode::LegacyUnprotected);

    // 1. Unverified call MUST fail (zero silent login on legacy keys)
    assert!(sign_webauthn_assertion_verified(
        tmp.path(),
        &legacy.credential_id,
        "ch_silent",
        "connect.ombhrum.com",
        PasskeyVerificationInput {
            os_verified: false,
            pin: None,
        },
    )
    .is_err());

    // 2. Short PIN (< 4 chars) MUST fail
    assert!(sign_webauthn_assertion_verified(
        tmp.path(),
        &legacy.credential_id,
        "ch_short_pin",
        "connect.ombhrum.com",
        PasskeyVerificationInput {
            os_verified: false,
            pin: Some("12"),
        },
    )
    .is_err());

    // 3. Valid PIN signs with UV=1 AND transparently seals the key on disk as PasskeyPin
    let assertion1 = sign_webauthn_assertion_verified(
        tmp.path(),
        &legacy.credential_id,
        "ch_upgrade_1",
        "connect.ombhrum.com",
        PasskeyVerificationInput {
            os_verified: false,
            pin: Some("7788"),
        },
    )
    .expect("legacy key verified with valid PIN must sign and upgrade");
    let (flags1, sc1) = verify_es256_assertion(&assertion1, &legacy.public_key_b64);
    assert_eq!(flags1, 0x05);
    assert_eq!(sc1, 1);

    let upgraded = find_local_credential_by_id(tmp.path(), server, &legacy.credential_id).unwrap();
    assert_eq!(upgraded.protection_mode(), PasskeyProtectionMode::PasskeyPin);
    assert!(upgraded.private_key_b64.starts_with("enc:v1:pin:"));

    // 4. Subsequent sign rejects wrong PIN and accepts the upgraded PIN
    assert!(sign_webauthn_assertion_verified(
        tmp.path(),
        &legacy.credential_id,
        "ch_after_wrong",
        "connect.ombhrum.com",
        PasskeyVerificationInput {
            os_verified: false,
            pin: Some("0000"),
        },
    )
    .is_err());

    let assertion2 = sign_webauthn_assertion_verified(
        tmp.path(),
        &legacy.credential_id,
        "ch_after_ok",
        "connect.ombhrum.com",
        PasskeyVerificationInput {
            os_verified: false,
            pin: Some("7788"),
        },
    )
    .expect("upgraded key must sign with newly configured PIN");
    let (flags2, sc2) = verify_es256_assertion(&assertion2, &legacy.public_key_b64);
    assert_eq!(flags2, 0x05);
    assert_eq!(sc2, 2);
}

#[test]
fn test_explicit_legacy_upgrade_rename_and_os_mode_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let server = "https://connect.ombhrum.com";
    let legacy = write_legacy_raw_p256_record(tmp.path(), "pk_legacy_upg", server);

    // Upgrading to OsDeviceAuth without os_verified MUST fail closed
    assert!(upgrade_legacy_credential_protection(
        tmp.path(),
        &legacy.credential_id,
        PasskeyProtectionMode::OsDeviceAuth,
        false,
        None,
    )
    .is_err());

    // Upgrading to PasskeyPin succeeds and seals key
    let new_mode = upgrade_legacy_credential_protection(
        tmp.path(),
        &legacy.credential_id,
        PasskeyProtectionMode::PasskeyPin,
        false,
        Some("5566"),
    )
    .expect("upgrade to PasskeyPin");
    assert_eq!(new_mode, PasskeyProtectionMode::PasskeyPin);

    // Rename rejects blank names and persists valid names
    assert!(rename_local_credential(tmp.path(), &legacy.credential_id, "   ").is_err());
    assert!(rename_local_credential(tmp.path(), &legacy.credential_id, "Studio MacBook").unwrap());
    let renamed = find_local_credential_by_id(tmp.path(), server, &legacy.credential_id).unwrap();
    assert_eq!(renamed.device_name, "Studio MacBook");

    // OS-protected envelopes MUST fail closed when os_verified == false
    let os_rec = LocalPasskeyRecord {
        credential_id: "pk_os_envelope".into(),
        server_url: server.into(),
        user_id: 9,
        username: "bob".into(),
        device_name: "Mac Touch ID".into(),
        algorithm: "ES256".into(),
        private_key_b64: "enc:v1:os_keyring:AAAA".into(),
        public_key_b64: "AAAA".into(),
        sign_count: 0,
        created_at_ms: 1,
    };
    let mut dual_rec = os_rec.clone();
    dual_rec.credential_id = "pk_dual_envelope".into();
    dual_rec.private_key_b64 = "enc:v1:os_and_pin:AAAA:BBBB".into();
    assert_eq!(os_rec.protection_mode(), PasskeyProtectionMode::OsDeviceAuth);
    assert_eq!(dual_rec.protection_mode(), PasskeyProtectionMode::OsAndPin);

    let path = keystore_path(tmp.path());
    fs::write(
        &path,
        serde_json::json!({ "records": [os_rec, dual_rec] }).to_string(),
    )
    .unwrap();

    assert!(sign_webauthn_assertion_verified(
        tmp.path(),
        "pk_os_envelope",
        "ch_os",
        "connect.ombhrum.com",
        PasskeyVerificationInput {
            os_verified: false,
            pin: None,
        },
    )
    .is_err());

    assert!(sign_webauthn_assertion_verified(
        tmp.path(),
        "pk_dual_envelope",
        "ch_dual",
        "connect.ombhrum.com",
        PasskeyVerificationInput {
            os_verified: false,
            pin: Some("1234"),
        },
    )
    .is_err());
}

#[test]
fn test_settings_passkeys_guided_setup_reconcile_rename_upgrade_and_search() {
    let mut spk = SettingsPasskeysSections::new_live();
    spk.set_language("zh-CN");
    assert!(spk.is_live_backend);
    assert!(spk.passkeys.is_empty());

    // 1. Open guided create form & test validation
    spk.open_create_form();
    assert!(spk.create_form_open);
    assert!(!spk.create_name_draft.is_empty());
    assert_eq!(spk.active_input, PasskeySettingsInputField::CreateName);

    // Empty name blocked
    spk.create_name_draft.clear();
    assert!(!spk.submit_create_form());
    assert!(spk.create_error.is_some());

    // PIN mode validation (short PIN, mismatched confirm, valid PIN)
    spk.create_name_draft = "办公室 MacBook".into();
    spk.create_mode = PasskeyProtectionMode::PasskeyPin;
    spk.active_input = PasskeySettingsInputField::CreatePin;
    spk.push_input_text("12");
    assert!(!spk.submit_create_form());
    assert!(spk.create_error.is_some());

    spk.clear_active_input();
    spk.push_input_text("2468");
    spk.active_input = PasskeySettingsInputField::CreatePinConfirm;
    spk.push_input_text("9999");
    assert!(!spk.submit_create_form());
    assert!(spk.create_error.is_some());

    spk.clear_active_input();
    spk.push_input_text("2468");
    assert!(spk.submit_create_form());
    assert!(spk.is_registering);
    let req = spk
        .pending_register_request
        .take()
        .expect("pending_register_request emitted");
    assert_eq!(req.device_name, "办公室 MacBook");
    assert_eq!(req.protection_mode, PasskeyProtectionMode::PasskeyPin);
    assert_eq!(req.pin.as_deref().map(String::as_str), Some("2468"));
    assert!(
        spk.create_pin_draft.is_empty() && spk.create_pin_confirm_draft.is_empty(),
        "PIN drafts must be zeroized immediately after request submission"
    );

    // 2. Reconcile server rows + local keystore metadata (local vs other device + orphan count)
    let server_rows = vec![
        serde_json::json!({
            "credential_id": "pk_local_legacy",
            "device_name": "Old Mac",
            "created_at_ms": 1_700_000_000_000i64,
            "last_used_at_ms": 0i64,
        }),
        serde_json::json!({
            "credential_id": "pk_other_device",
            "device_name": "iPhone Passkey",
            "created_at_ms": 1_700_500_000_000i64,
            "last_used_at_ms": 1_700_600_000_000i64,
        }),
    ];
    let mut local_meta = HashMap::new();
    local_meta.insert(
        "pk_local_legacy".to_string(),
        (
            PasskeyProtectionMode::LegacyUnprotected,
            LocalPasskeyMeta {
                last_used_at_ms: 1_700_100_000_000,
                upgraded_at_ms: 0,
            },
        ),
    );
    spk.sync_from_server_passkeys_with_local_state(
        &server_rows,
        &local_meta,
        2,
        "@alice".into(),
        "connect.ombhrum.com".into(),
    );

    assert_eq!(spk.passkeys.len(), 2);
    assert_eq!(spk.local_available_count(), 1);
    assert_eq!(spk.orphan_local_count, 2);
    assert!(spk.passkeys[0].is_available_on_this_device);
    assert_eq!(
        spk.passkeys[0].protection_mode,
        Some(PasskeyProtectionMode::LegacyUnprotected)
    );
    assert_eq!(spk.passkeys[0].last_used_at, Some(1_700_100_000));
    assert!(!spk.passkeys[1].is_available_on_this_device);
    assert_eq!(spk.passkeys[1].protection_mode, None);
    assert_eq!(spk.passkeys[1].last_used_at, Some(1_700_600_000));

    // 3. Inline rename request
    let first_id = spk.passkeys[0].id;
    spk.begin_rename(first_id);
    assert_eq!(spk.active_input, PasskeySettingsInputField::RenameName);
    spk.clear_active_input();
    spk.push_input_text("主力 MacBook");
    assert!(spk.submit_rename());
    assert_eq!(
        spk.pending_rename_request.take(),
        Some(("pk_local_legacy".to_string(), "主力 MacBook".to_string()))
    );

    // 4. Inline legacy upgrade request
    spk.is_busy = false;
    spk.begin_upgrade(first_id);
    spk.upgrade_target_mode = PasskeyProtectionMode::PasskeyPin;
    spk.active_input = PasskeySettingsInputField::UpgradePin;
    spk.push_input_text("4321");
    spk.active_input = PasskeySettingsInputField::UpgradePinConfirm;
    spk.push_input_text("4321");
    assert!(spk.submit_upgrade());
    let upg = spk
        .pending_upgrade_request
        .take()
        .expect("pending_upgrade_request emitted");
    assert_eq!(upg.credential_id, "pk_local_legacy");
    assert_eq!(upg.target_mode, PasskeyProtectionMode::PasskeyPin);
    assert_eq!(upg.pin.as_deref().map(String::as_str), Some("4321"));

    // 5. Privacy & Security overview summary counter
    let mut priv_sec = SettingsPrivacySecuritySections::new();
    priv_sec.set_passkeys_summary(3, 1);
    assert_eq!(priv_sec.passkeys_count, 3);
    assert_eq!(priv_sec.local_passkeys_count, 1);

    // 6. Settings search discovers Passkeys via "通行密证", "通行密钥", "touch id", "pin"
    let mut search = SettingsSearch::with_default_entries();
    for query in ["通行密证", "通行密钥", "touch id", "pin"] {
        let hits = search.search(query);
        assert!(
            hits.iter().any(|item| item.section == SettingsSectionType::Passkeys),
            "SettingsSearch must match `{query}` to SettingsSectionType::Passkeys"
        );
    }
}

#[test]
fn test_auth_wizard_passkey_ceremony_no_silent_login_contracts() {
    // 1. State types exist
    assert_ne!(LoginWizardStep::Start, LoginWizardStep::Passkey);
    assert_ne!(
        PasskeyCeremonyPhase::Ready,
        PasskeyCeremonyPhase::AwaitingOsVerification
    );

    // 2. Anti-regression source checks ensuring Passkey login NEVER signs silently on 1 click
    let views_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/views");
    let wizard_view = fs::read_to_string(views_dir.join("auth/auth_wizard_view.rs")).unwrap();
    let wizard_adv =
        fs::read_to_string(views_dir.join("auth/auth_wizard_advanced_actions.rs")).unwrap();
    let wizard_tabs =
        fs::read_to_string(views_dir.join("auth/auth_wizard_tabs_render.rs")).unwrap();
    let router_src =
        fs::read_to_string(views_dir.join("settings/settings_router.rs")).unwrap();

    assert!(
        wizard_view.contains("LoginWizardStep::Passkey => self.render_passkey_step(cx)"),
        "AuthWizardView must route LoginWizardStep::Passkey to render_passkey_step"
    );
    assert!(
        wizard_view.contains("this.open_passkey_step(cx);"),
        "Footer passkey button must open the interactive ceremony step rather than auto-signing"
    );
    assert!(
        wizard_adv.contains("if self.login_step != LoginWizardStep::Passkey {\n            self.open_passkey_step(cx);\n            return;\n        }"),
        "submit_passkey_login must refuse direct calls outside LoginWizardStep::Passkey"
    );
    assert!(
        wizard_adv.contains("verify_os_device_owner(")
            && wizard_adv.contains("sign_webauthn_assertion_verified("),
        "submit_passkey_login must enforce OS verification and verified WebAuthn assertion signing"
    );
    assert!(
        !wizard_adv.contains("sign_webauthn_assertion("),
        "submit_passkey_login must NEVER call unverified sign_webauthn_assertion"
    );
    assert!(
        wizard_tabs.contains("auth-passkey-submit-btn")
            && wizard_tabs.contains("auth-passkey-back-btn"),
        "render_passkey_step must render explicit confirm and back controls"
    );
    assert!(
        router_src.contains("if !sp.is_live_backend"),
        "SettingsRouter::hydrate_passkeys must never clobber live server-synced passkeys"
    );
}
