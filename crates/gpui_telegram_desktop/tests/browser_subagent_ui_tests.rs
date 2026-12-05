//! Phase D (T-D1) Automated UI & Configuration Closure Tests for Fabushi Browser Subagent:
//! - Backward-compatible `BrowserPreferences` JSON deserialization & `OriginPolicyConfig` conversion
//! - Domain allowlist/blocklist normalization, validation, deduplication & disk persistence
//! - `SettingsBrowserSections` model stratification, loopback dev mode & rule CRUD state machine
//! - 500ms `InputGuard` anti-misclick protection on `DomainApprovalPromptState`
//! - `format_osc8_target` registrable domain highlight & IDN/bidi spoofing warning display
//! - `BotAssistCard::BrowserSubagentActivity` collapse/expand, step tracking & sandbox download export
//! - `BotAssistCard::BrowserDomainApproval` + live `FabushiBotHost` `OriginApprovalGate` & `AllowAlways` callback persistence
//! - Structured `TakeoverReason` differentiated banners, vault-fill assist & legacy `ClickCaptcha`/`QrLogin` convergence

use std::sync::Arc;
use std::time::{Duration, Instant};

use bot_browser::engine::prompts::ACTIVATION_DELAY_MS;
use bot_browser::orchestrator::{BotBrowserOrchestrator, OrchestratorConfig};
use bot_browser::vault::{CredentialVault, MemoryMasterKeyStore};
use bot_browser::{
    AssistCardPayload, AssistCardStatus, ElementRect, ReusePolicy, SandboxDownloadRecord,
    SessionSandbox, TakeoverReason,
};
use browser_policy::{evaluate_origin_policy, OriginDecision, OriginDenyCode};
use gpui_telegram_agent::fabushi_bot::FabushiBotHost;
use gpui_telegram_agent::hermes::browser_session::{
    BrowserAutomationSession, OriginApprovalDecision, SessionBackendSource,
};
use gpui_telegram_agent::hermes::HermesEngineConfig;
use gpui_telegram_desktop::app::preferences::{AppPreferences, BrowserPreferences};
use gpui_telegram_desktop::views::app_shell::shell_bot_browser::persist_allow_always_origin_to_preferences_dir;
use gpui_telegram_desktop::views::openbot::side_panel::{
    SideBrowserDomainApprovalBanner, SideBrowserPaneState,
};
use gpui_telegram_desktop::views::settings::sections::{
    SettingsBrowserEvent, SettingsBrowserInputField, SettingsBrowserSections,
};
use gpui_telegram_desktop::views::stage::cards::{
    build_domain_approval_display, export_sandbox_download_to_dir,
    export_sandbox_download_to_dir_checked, format_download_size, format_sha256_short,
    is_domain_approval_prompt_unlocked, read_verified_subagent_screenshot,
    should_suppress_legacy_card_in_subagent_session, takeover_banner_spec,
    try_resolve_domain_approval_guard_in_map, BotAssistCard, BotAssistCardModel,
    BrowserDomainApprovalCard, BrowserSubagentActivityCard, BrowserSubagentDownloadItem,
    BrowserSubagentStepItem, DomainApprovalPromptState,
};

#[test]
fn browser_preferences_legacy_json_deserializes_with_safe_defaults() {
    let legacy_browser_json = r#"{
        "open_links_in_builtin_browser": false,
        "auto_open_agent_pages": true,
        "background_prefetch_engine": false,
        "share_signins_with_remote": true,
        "default_search_engine": "bing"
    }"#;
    let parsed: BrowserPreferences =
        serde_json::from_str(legacy_browser_json).expect("legacy BrowserPreferences JSON must parse");
    assert!(!parsed.open_links_in_builtin_browser);
    assert!(parsed.auto_open_agent_pages);
    assert!(!parsed.background_prefetch_engine);
    assert!(parsed.share_signins_with_remote);
    assert_eq!(parsed.default_search_engine, "bing");
    assert!(parsed.agent_allowed_origins.is_empty());
    assert!(parsed.agent_blocked_origins.is_empty());
    assert!(!parsed.agent_allow_loopback_dev);
    assert_eq!(parsed.browser_subagent_model, None);

    // Full AppPreferences legacy JSON lacking browser subagent fields
    let mut app_prefs = AppPreferences::default();
    let mut val = serde_json::to_value(&app_prefs).expect("serialize AppPreferences");
    let browser_obj = val
        .get_mut("browser")
        .and_then(|v| v.as_object_mut())
        .expect("browser object");
    browser_obj.remove("agent_allowed_origins");
    browser_obj.remove("agent_blocked_origins");
    browser_obj.remove("agent_allow_loopback_dev");
    browser_obj.remove("browser_subagent_model");
    app_prefs = serde_json::from_value(val).expect("legacy AppPreferences must deserialize");
    assert!(app_prefs.browser.agent_allowed_origins.is_empty());
    assert!(app_prefs.browser.agent_blocked_origins.is_empty());
    assert!(!app_prefs.browser.agent_allow_loopback_dev);
    assert_eq!(app_prefs.browser.browser_subagent_model, None);
}

#[test]
fn browser_preferences_origin_rule_crud_normalization_and_policy_conversion() {
    let mut prefs = BrowserPreferences::default();

    // Normalization + deduplication
    assert_eq!(
        prefs.add_allowed_origin("  DOCS.RS. ").expect("valid host"),
        "docs.rs"
    );
    assert_eq!(
        prefs.add_allowed_origin("docs.rs").expect("dedup host"),
        "docs.rs"
    );
    assert_eq!(
        prefs
            .add_allowed_origin("*.GitHub.com")
            .expect("valid wildcard"),
        "*.github.com"
    );
    assert_eq!(
        prefs
            .add_allowed_origin("HTTPS://Example.COM:443")
            .expect("default port normalized"),
        "https://example.com"
    );
    assert_eq!(prefs.agent_allowed_origins.len(), 3);

    // Invalid rules are rejected cleanly
    assert!(prefs.add_allowed_origin("https://docs.rs/path").is_err());
    assert!(prefs.add_allowed_origin("https://user:pass@docs.rs").is_err());
    assert!(prefs.add_allowed_origin("*.com").is_err());
    assert!(prefs.add_allowed_origin("   ").is_err());

    // Blocklist takes precedence over allowlist; SSRF private/IMDS never bypassed
    assert_eq!(
        prefs
            .add_blocked_origin("evil.github.com")
            .expect("valid block"),
        "evil.github.com"
    );
    // Even if user somehow puts private/IMDS IP in allowlist, policy engine still hard-denies SSRF
    let _ = prefs.add_allowed_origin("169.254.169.254");
    prefs.agent_allow_loopback_dev = true;

    let policy = prefs.to_origin_policy_config();
    assert!(policy.allow_loopback_dev);
    assert_eq!(
        evaluate_origin_policy("https://docs.rs/tokio", &policy, &[]),
        OriginDecision::Allow {
            matched_rule: "docs.rs".to_string()
        }
    );
    assert_eq!(
        evaluate_origin_policy("https://api.github.com/repos", &policy, &[]),
        OriginDecision::Allow {
            matched_rule: "*.github.com".to_string()
        }
    );
    assert!(matches!(
        evaluate_origin_policy("https://evil.github.com/phish", &policy, &[]),
        OriginDecision::Deny {
            code: OriginDenyCode::ExplicitBlocklist,
            ..
        }
    ));
    assert!(matches!(
        evaluate_origin_policy("http://169.254.169.254/latest/meta-data/", &policy, &[]),
        OriginDecision::Deny {
            code: OriginDenyCode::PrivateOrMetadataNetwork,
            ..
        }
    ));
    assert!(matches!(
        evaluate_origin_policy("http://127.0.0.1:3000/dev", &policy, &[]),
        OriginDecision::NeedsApproval {
            is_loopback: true,
            ..
        }
    ));

    // Removal by normalized or raw form
    assert!(prefs.remove_allowed_origin("DOCS.RS"));
    assert!(!prefs.remove_allowed_origin("docs.rs"));
    assert!(prefs.remove_blocked_origin("EVIL.GITHUB.COM"));
    assert!(prefs.agent_blocked_origins.is_empty());

    // Persistence round-trip on disk
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut app_prefs = AppPreferences::default();
    app_prefs.browser = prefs.clone();
    app_prefs
        .browser
        .set_browser_subagent_model(Some("  gemini-2.5-flash  ".to_string()));
    assert_eq!(
        app_prefs.browser.browser_subagent_model.as_deref(),
        Some("gemini-2.5-flash")
    );
    app_prefs.save_to_dir(tmp.path()).expect("save preferences");
    let reloaded = AppPreferences::load_from_dir(tmp.path()).expect("load preferences");
    assert_eq!(reloaded.browser, app_prefs.browser);
}

#[test]
fn settings_browser_sections_model_loopback_and_domain_policy_flow() {
    let mut section = SettingsBrowserSections::new();
    assert_eq!(section.prefs.browser_subagent_model, None);
    assert!(!section.prefs.agent_allow_loopback_dev);

    // 1. Model selection & keyboard custom draft commit & reset to inherit
    section.select_subagent_model(Some("gpt-4o-mini".to_string()));
    assert_eq!(
        section.prefs.browser_subagent_model.as_deref(),
        Some("gpt-4o-mini")
    );
    assert!(matches!(
        section.take_event(),
        Some(SettingsBrowserEvent::UpdatePrefs(p)) if p.browser_subagent_model.as_deref() == Some("gpt-4o-mini")
    ));

    section.focus_input(SettingsBrowserInputField::SubagentModel);
    section.clear_active_input();
    section.push_input_text("claude-3-5-haiku");
    assert!(section.handle_non_char_key("enter"));
    assert_eq!(
        section.prefs.browser_subagent_model.as_deref(),
        Some("claude-3-5-haiku")
    );
    assert!(matches!(
        section.take_event(),
        Some(SettingsBrowserEvent::UpdatePrefs(p)) if p.browser_subagent_model.as_deref() == Some("claude-3-5-haiku")
    ));

    section.select_subagent_model(None);
    assert_eq!(section.prefs.browser_subagent_model, None);
    assert!(matches!(
        section.take_event(),
        Some(SettingsBrowserEvent::UpdatePrefs(p)) if p.browser_subagent_model.is_none()
    ));

    // 2. Loopback dev mode toggle
    section.toggle_loopback_dev();
    assert!(section.prefs.agent_allow_loopback_dev);
    assert!(matches!(
        section.take_event(),
        Some(SettingsBrowserEvent::UpdatePrefs(p)) if p.agent_allow_loopback_dev
    ));

    // 3. Allowlist invalid input shows format error, valid input normalizes & emits UpdatePrefs
    section.focus_input(SettingsBrowserInputField::Allowlist);
    section.push_input_text("https://bad.example.com/with/path");
    assert!(section.submit_allowlist_draft().is_err());
    assert!(section.allowlist_error.is_some());
    assert!(section.take_event().is_none());

    section.clear_active_input();
    section.push_input_text("*.Rust-Lang.org");
    assert!(section.handle_non_char_key("enter"));
    assert!(section.allowlist_error.is_none());
    assert!(section.allowlist_draft.is_empty());
    assert_eq!(
        section.prefs.agent_allowed_origins,
        vec!["*.rust-lang.org".to_string()]
    );
    assert!(matches!(
        section.take_event(),
        Some(SettingsBrowserEvent::UpdatePrefs(_))
    ));

    assert!(section.remove_allowlist_rule("*.rust-lang.org"));
    assert!(section.prefs.agent_allowed_origins.is_empty());
    assert!(matches!(
        section.take_event(),
        Some(SettingsBrowserEvent::UpdatePrefs(_))
    ));

    // 4. Blocklist invalid input -> error -> valid input -> remove
    section.focus_input(SettingsBrowserInputField::Blocklist);
    section.push_input_text("   ");
    assert!(section.submit_blocklist_draft().is_err());
    assert!(section.blocklist_error.is_some());

    section.push_input_text("tracker.example.net");
    assert_eq!(
        section.submit_blocklist_draft().expect("valid blocklist"),
        "tracker.example.net"
    );
    assert!(section.blocklist_error.is_none());
    assert_eq!(
        section.prefs.agent_blocked_origins,
        vec!["tracker.example.net".to_string()]
    );
    assert!(matches!(
        section.take_event(),
        Some(SettingsBrowserEvent::UpdatePrefs(_))
    ));
    assert!(section.remove_blocklist_rule("tracker.example.net"));
    assert!(section.prefs.agent_blocked_origins.is_empty());

    assert!(section.handle_non_char_key("escape"));
    assert_eq!(section.active_input, SettingsBrowserInputField::None);
}

#[test]
fn domain_approval_input_guard_enforces_500ms_lock_and_merges_deny_note() {
    let t0 = Instant::now();
    let mut prompt = DomainApprovalPromptState::arm("orig_guard_1", t0);

    // Locked immediately and at 499ms
    assert!(!prompt.is_unlocked(t0));
    assert!(!prompt.is_unlocked(t0 + Duration::from_millis(ACTIVATION_DELAY_MS - 1)));
    assert!(prompt
        .try_resolve(OriginApprovalDecision::AllowOnce, t0)
        .is_err());
    assert!(prompt
        .try_resolve(
            OriginApprovalDecision::AllowAlways,
            t0 + Duration::from_millis(ACTIVATION_DELAY_MS - 1)
        )
        .is_err());
    assert!(prompt
        .try_resolve(
            OriginApprovalDecision::Deny { note: None },
            t0 + Duration::from_millis(250)
        )
        .is_err());
    assert!(prompt.remaining_guard_ms(t0 + Duration::from_millis(200)) >= 299);

    // Unlocks cleanly at >= 500ms and attaches optional deny note
    let t_unlocked = t0 + Duration::from_millis(ACTIVATION_DELAY_MS);
    assert!(prompt.is_unlocked(t_unlocked));
    assert_eq!(prompt.remaining_guard_ms(t_unlocked), 0);
    prompt.set_deny_note(Some("  不要访问第三方比价站  ".to_string()));
    let resolved = prompt
        .try_resolve(OriginApprovalDecision::Deny { note: None }, t_unlocked)
        .expect("must unlock after 500ms");
    assert_eq!(
        resolved,
        OriginApprovalDecision::Deny {
            note: Some("不要访问第三方比价站".to_string())
        }
    );
}

#[test]
fn domain_approval_display_highlights_registrable_domain_and_flags_idn_bidi_spoofing() {
    let normal = build_domain_approval_display(
        "https://api.docs.github.com:8443",
        "api.docs.github.com",
        None,
    );
    assert_eq!(normal.host_prefix, "api.docs.");
    assert_eq!(normal.registrable, "github.com");
    assert_eq!(normal.host_suffix, ":8443");
    assert!(!normal.has_spoof_warning);
    assert!(normal.warning_text.is_none());

    // Cyrillic homoglyph "аpple.com" -> RFC 3492 punycode + explicit warning
    let homoglyph = build_domain_approval_display("https://\u{0430}pple.com", "\u{0430}pple.com", None);
    assert!(homoglyph.has_idn);
    assert!(homoglyph.has_spoof_warning);
    assert!(homoglyph.punycode_host.starts_with("xn--"));
    let warn_txt = homoglyph
        .warning_text
        .as_deref()
        .expect("IDN spoofing must produce warning");
    assert!(warn_txt.contains("Punycode"));
    assert!(warn_txt.contains(&homoglyph.punycode_host));

    // Bidi control char spoofing
    let bidi = build_domain_approval_display(
        "https://example.com\u{202E}moc.knab",
        "example.com",
        Some("检测到可疑字符"),
    );
    assert!(bidi.had_unsafe_chars);
    assert!(bidi.has_spoof_warning);
    assert!(bidi
        .warning_text
        .as_deref()
        .is_some_and(|w| w.contains("可疑字符") && w.contains("Bidi")));
}

#[test]
fn browser_subagent_activity_card_collapse_steps_and_sandbox_download_export() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sandbox_dir = tmp.path().join("sandbox");
    let sandbox = SessionSandbox::new(&sandbox_dir, "sess_ui_dl").expect("create sandbox");
    let dl_rec: SandboxDownloadRecord = sandbox
        .record_download_bytes(
            "invoice-2026.pdf",
            b"%PDF-1.4 mock report payload",
            Some("application/pdf"),
            Some("https://docs.rs"),
        )
        .expect("record sandbox download");

    let mut card = BrowserSubagentActivityCard::new("bsub_001", "sess_ui_dl");
    assert!(!card.expanded, "activity card must default to collapsed");

    card.push_step(BrowserSubagentStepItem {
        step_index: 0,
        operation: "browser_navigate".to_string(),
        target: Some("https://docs.rs/tokio/latest".to_string()),
        status: "completed".to_string(),
        screenshot_path: Some("/tmp/shot-1.png".to_string()),
    });
    card.push_step(BrowserSubagentStepItem {
        step_index: 1,
        operation: "browser_click".to_string(),
        target: Some("Download PDF".to_string()),
        status: "completed".to_string(),
        screenshot_path: None,
    });
    card.sync_downloads(&[dl_rec.clone()]);

    assert_eq!(card.steps.len(), 2);
    assert_eq!(card.current_origin, "https://docs.rs");
    assert_eq!(card.screenshot_count, 1);
    assert_eq!(card.downloads.len(), 1);
    assert!(!card.downloads[0].exported_to_user_dir);

    let summary = card.summary_line(true);
    assert!(summary.contains("2 步"));
    assert!(summary.contains("docs.rs"));
    assert!(summary.contains("1 截图"));
    assert!(summary.contains("1 下载"));
    assert_eq!(format_sha256_short(&dl_rec.sha256).chars().count(), 13); // 12 hex + '…'
    assert_eq!(format_download_size(2048), "2.0 KB");

    assert!(card.toggle_expanded());
    assert!(card.expanded);

    // Explicit export into user Downloads dir without overwriting collisions
    let user_dl_dir = tmp.path().join("user_downloads");
    let first_export =
        export_sandbox_download_to_dir(&card.downloads[0], &user_dl_dir).expect("export #1");
    assert!(first_export.exists());
    assert_eq!(
        std::fs::read(&first_export).expect("read exported"),
        b"%PDF-1.4 mock report payload"
    );
    let second_export =
        export_sandbox_download_to_dir(&card.downloads[0], &user_dl_dir).expect("export #2");
    assert_ne!(first_export, second_export);
    assert!(second_export.exists());

    assert!(card.mark_download_exported(&card.downloads[0].sandbox_path.clone()));
    assert!(card.downloads[0].exported_to_user_dir);

    // Re-syncing downloads preserves exported badge
    card.sync_downloads(&[dl_rec]);
    assert!(card.downloads[0].exported_to_user_dir);

    // BotAssistCardModel wrapper round-trips cleanly via serde
    let model = BotAssistCardModel::from_subagent_card(BotAssistCard::BrowserSubagentActivity(
        card.clone(),
    ));
    assert_eq!(model.card_id(), card.card_id);
    assert_eq!(model.origin(), "https://docs.rs");
    let raw = serde_json::to_string(&model).expect("serialize model");
    let decoded: BotAssistCardModel = serde_json::from_str(&raw).expect("deserialize model");
    assert_eq!(decoded, model);
}

#[test]
fn domain_approval_resolution_flow_persists_allow_always_via_fabushi_host_callback() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    rt.block_on(async {
        let tmp = tempfile::tempdir().expect("tempdir");
        let prefs_dir = tmp.path().join("prefs");
        let fabushi_dir = tmp.path().join("fabushi");
        let browser_dir = tmp.path().join("browser");
        std::fs::create_dir_all(&prefs_dir).expect("prefs dir");
        std::fs::create_dir_all(&fabushi_dir).expect("fabushi dir");

        let vault = Arc::new(
            CredentialVault::open(&browser_dir.join("vault.db"), &MemoryMasterKeyStore::new())
                .expect("vault"),
        );
        let orch = Arc::new(BotBrowserOrchestrator::new(
            OrchestratorConfig::new(&browser_dir),
            vault,
        ));

        let mut cfg = HermesEngineConfig::default();
        cfg.workspace_root = fabushi_dir.join("workspace");
        std::fs::create_dir_all(&cfg.workspace_root).expect("workspace");
        let host = Arc::new(FabushiBotHost::new_unified(&fabushi_dir, cfg, None).expect("host"));
        host.set_bot_browser(Arc::clone(&orch));

        // Wire preferences + AllowAlways persistence hook exactly like AppShell
        let mut init_prefs = BrowserPreferences::default();
        init_prefs.agent_allow_loopback_dev = true;
        init_prefs.set_browser_subagent_model(Some("gpt-4o-mini".to_string()));
        host.set_browser_subagent_only_mode(true);
        host.set_browser_origin_policy(init_prefs.to_origin_policy_config());
        host.set_browser_subagent_model(init_prefs.browser_subagent_model.clone());
        assert!(host.browser_subagent_only_mode());
        assert_eq!(host.browser_subagent_model().as_deref(), Some("gpt-4o-mini"));

        let prefs_dir_cb = prefs_dir.clone();
        host.register_origin_allow_always_callback(Arc::new(move |rule: &str| {
            let _ = persist_allow_always_origin_to_preferences_dir(&prefs_dir_cb, rule);
        }));

        // Suspend a real OriginApprovalGate waiter and resolve via AllowAlways after 500ms InputGuard
        let backend = orch
            .ensure_session_backend("sess_domain_ui_test", None)
            .await
            .expect("backend");
        let session = BrowserAutomationSession::new(
            "sess_domain_ui_test",
            SessionBackendSource::Orchestrator {
                orchestrator: Arc::clone(&orch),
                backend,
            },
            Default::default(),
        );
        let gate = host.browser_registry().origin_approval_gate();
        let gate_wait = Arc::clone(&gate);
        let sess_wait = Arc::clone(&session);
        let orch_wait = Arc::clone(&orch);

        let waiter = tokio::spawn(async move {
            gate_wait
                .request_and_wait(
                    &sess_wait,
                    Some("bsub_ui_1".to_string()),
                    "https://docs.rs".to_string(),
                    "docs.rs".to_string(),
                    false,
                    None,
                    Some(orch_wait),
                    None,
                    None,
                )
                .await
        });

        // Wait until pending approval appears
        let pending = loop {
            let list = host.list_pending_browser_origin_approvals();
            if let Some(first) = list.into_iter().next() {
                break first;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };

        let mut card = BrowserDomainApprovalCard::new(
            pending.approval_id.clone(),
            pending.subagent_session_id.clone(),
            pending.browser_session_id.clone(),
            pending.origin.clone(),
            pending.host.clone(),
            pending.is_loopback,
            pending.display_warning.clone(),
        );
        let t0 = Instant::now();
        let mut guard = DomainApprovalPromptState::arm(&pending.approval_id, t0);
        // Click before 500ms fails
        assert!(guard
            .try_resolve(OriginApprovalDecision::AllowAlways, t0)
            .is_err());
        // Click after 500ms succeeds and resolves live host gate
        let decision = guard
            .try_resolve(
                OriginApprovalDecision::AllowAlways,
                t0 + Duration::from_millis(ACTIVATION_DELAY_MS),
            )
            .expect("guard unlocked");
        host.resolve_browser_origin_approval(&pending.approval_id, decision.clone())
            .expect("resolve approval");
        card.apply_decision(&decision);
        assert_eq!(card.status, AssistCardStatus::Completed);

        let (resolved_id, resolved_decision) = waiter
            .await
            .expect("join waiter")
            .expect("gate resolved ok");
        assert_eq!(resolved_id, pending.approval_id);
        assert_eq!(resolved_decision, OriginApprovalDecision::AllowAlways);

        // Verify callback persisted the rule to preferences.json
        let persisted =
            AppPreferences::load_from_dir(&prefs_dir).expect("preferences.json persisted");
        assert!(
            persisted
                .browser
                .agent_allowed_origins
                .iter()
                .any(|r| r == "https://docs.rs" || r == "docs.rs"),
            "expected docs.rs persisted in allowlist, got: {:?}",
            persisted.browser.agent_allowed_origins
        );

        // Verify Deny card status transition with note
        let mut deny_card = BrowserDomainApprovalCard::new(
            "orig_deny_1",
            Some("bsub_ui_1".to_string()),
            "sess_domain_ui_test",
            "https://ads.example.com",
            "ads.example.com",
            false,
            None,
        );
        deny_card.apply_decision(&OriginApprovalDecision::Deny {
            note: Some("禁止访问广告站".to_string()),
        });
        assert_eq!(deny_card.status, AssistCardStatus::Denied);
        assert!(deny_card
            .status_note
            .as_deref()
            .is_some_and(|n| n.contains("禁止访问广告站")));
    });
}

#[test]
fn takeover_reason_banners_differentiate_risk_and_legacy_cards_converge_in_subagent() {
    let payment = takeover_banner_spec(
        &TakeoverReason::Payment {
            origin: "https://checkout.stripe.com".to_string(),
            signal: "dom:card_input".to_string(),
        },
        true,
    );
    assert_eq!(payment.code, "PAYMENT_REQUIRED");
    assert_eq!(payment.accent_rgb, 0xEF4444);
    assert!(payment.is_high_risk);
    assert!(!payment.show_vault_fill_button);
    assert!(payment.badge_label.contains("PAYMENT_REQUIRED"));

    let login_with_vault = takeover_banner_spec(
        &TakeoverReason::Login {
            origin: "https://github.com".to_string(),
            signal: "dom:password_input".to_string(),
            vault_available: true,
        },
        true,
    );
    assert_eq!(login_with_vault.code, "AUTH_REQUIRED");
    assert_eq!(login_with_vault.accent_rgb, 0xF59E0B);
    assert!(login_with_vault.show_vault_fill_button);
    assert!(login_with_vault.guidance.contains("从密码库填入"));

    let login_no_vault = takeover_banner_spec(
        &TakeoverReason::Login {
            origin: "https://github.com".to_string(),
            signal: "dom:password_input".to_string(),
            vault_available: false,
        },
        true,
    );
    assert!(!login_no_vault.show_vault_fill_button);

    let captcha = takeover_banner_spec(
        &TakeoverReason::Captcha {
            origin: "https://shop.example.com".to_string(),
            signal: "iframe:challenges.cloudflare.com".to_string(),
        },
        true,
    );
    assert_eq!(captcha.code, "CAPTCHA_CHALLENGE");
    assert_eq!(captcha.accent_rgb, 0x8B5CF6);
    assert!(!captcha.show_vault_fill_button);
    assert!(captcha.guidance.contains("实时浏览器"));
    assert!(captcha.guidance.contains("严禁绕过"));

    let sensitive = takeover_banner_spec(
        &TakeoverReason::SensitiveAction {
            origin: "https://admin.example.com".to_string(),
            description: "即将删除生产集群".to_string(),
        },
        true,
    );
    assert_eq!(sensitive.code, "SENSITIVE_ACTION_REQUIRED");
    assert_eq!(sensitive.accent_rgb, 0xF97316);
    assert!(sensitive.is_high_risk);

    let domain_approval = takeover_banner_spec(
        &TakeoverReason::DomainApproval {
            origin: "https://docs.rs".to_string(),
            host: "docs.rs".to_string(),
            is_loopback: false,
            display_warning: None,
        },
        true,
    );
    assert_eq!(domain_approval.code, "DOMAIN_APPROVAL_REQUIRED");
    assert_eq!(domain_approval.accent_rgb, 0x3B82F6);

    // Legacy ClickCaptcha / QrLogin convergence in subagent sessions
    let click_captcha = AssistCardPayload::ClickCaptcha {
        card_id: "c_cap".to_string(),
        task_id: "t1".to_string(),
        session_id: "s1".to_string(),
        chat_id: None,
        origin: "https://example.com".to_string(),
        target_url: "https://example.com/verify".to_string(),
        png_bytes: Vec::new(),
        element_rect: ElementRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 120.0,
            device_pixel_ratio: 1.0,
        },
        instruction: "Click traffic lights".to_string(),
        max_clicks: 3,
        status: AssistCardStatus::AwaitingUser,
        status_note: None,
        created_at_ms: 0,
    };
    let qr_login = AssistCardPayload::QrLogin {
        card_id: "c_qr".to_string(),
        task_id: "t1".to_string(),
        session_id: "s1".to_string(),
        chat_id: None,
        origin: "https://example.com".to_string(),
        target_url: "https://example.com/login".to_string(),
        png_bytes: Vec::new(),
        countdown_secs: 60,
        refresh_interval_secs: 5,
        poll_attempt: 1,
        status: AssistCardStatus::AwaitingUser,
        status_note: None,
        redirected_url: None,
        created_at_ms: 0,
    };
    let vault_login = AssistCardPayload::VaultLogin {
        card_id: "c_vl".to_string(),
        task_id: "t1".to_string(),
        session_id: "s1".to_string(),
        chat_id: None,
        origin: "https://example.com".to_string(),
        target_url: "https://example.com/login".to_string(),
        site_title: "Example".to_string(),
        suggested_reuse_policy: ReusePolicy::ConfirmEveryTime,
        is_high_sensitivity: false,
        status: AssistCardStatus::AwaitingUser,
        status_note: None,
        saved_credential_id: None,
        saved_account_hint: None,
        created_at_ms: 0,
    };

    assert!(should_suppress_legacy_card_in_subagent_session(
        &click_captcha,
        true
    ));
    assert!(should_suppress_legacy_card_in_subagent_session(
        &qr_login, true
    ));
    assert!(!should_suppress_legacy_card_in_subagent_session(
        &vault_login,
        true
    ));
    // Non-subagent legacy callers keep full backward compatibility
    assert!(!should_suppress_legacy_card_in_subagent_session(
        &click_captcha,
        false
    ));
    assert!(!should_suppress_legacy_card_in_subagent_session(
        &qr_login, false
    ));

    // SideBrowserPaneState serde round-trip with new top-bar approval & takeover fields
    let mut side_browser = SideBrowserPaneState::default();
    side_browser.pending_domain_approval = Some(SideBrowserDomainApprovalBanner {
        approval_id: "orig_99".to_string(),
        origin: "https://docs.rs".to_string(),
        host: "docs.rs".to_string(),
        is_loopback: false,
        display_warning: None,
        armed_unlocked: true,
    });
    side_browser.active_takeover_reason = Some(TakeoverReason::Payment {
        origin: "https://checkout.stripe.com".to_string(),
        signal: "host:checkout.stripe.com".to_string(),
    });
    side_browser.subagent_step_summary = Some("Fabushi 浏览器子代理 · 3 步 · docs.rs".to_string());
    let json = serde_json::to_string(&side_browser).expect("serialize SideBrowserPaneState");
    let decoded: SideBrowserPaneState =
        serde_json::from_str(&json).expect("deserialize SideBrowserPaneState");
    assert_eq!(decoded, side_browser);
}

#[test]
fn h1_sandbox_download_export_blocks_symlinks_escape_dangerous_ext_and_999_overwrite() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sandbox_dir = tmp.path().join("sandbox");
    let sandbox = SessionSandbox::new(&sandbox_dir, "sess_h1_sec").expect("create sandbox");
    let downloads_root = sandbox.downloads_dir();
    let dl_rec = sandbox
        .record_download_bytes(
            "invoice-2026.pdf",
            b"%PDF-1.4 clean payload",
            Some("application/pdf"),
            Some("https://docs.rs"),
        )
        .expect("record safe pdf");
    let safe_item = BrowserSubagentDownloadItem::from_sandbox_record(&dl_rec);

    // 1. Checked export within authorized sandbox downloads dir succeeds
    let user_dl_dir = tmp.path().join("user_downloads");
    let exported = export_sandbox_download_to_dir_checked(
        &safe_item,
        Some(&downloads_root),
        &user_dl_dir,
    )
    .expect("authorized sandbox export succeeds");
    assert_eq!(
        std::fs::read(&exported).expect("read exported"),
        b"%PDF-1.4 clean payload"
    );

    // 2. Rejects source file outside sandbox downloads root (arbitrary host file read)
    let outside_secret = tmp.path().join("host_secret.txt");
    std::fs::write(&outside_secret, b"TOP_SECRET_HOST_KEY").expect("write outside file");
    let outside_item = BrowserSubagentDownloadItem {
        file_name: "notes.txt".to_string(),
        sandbox_path: outside_secret.to_string_lossy().to_string(),
        size_bytes: 19,
        sha256: String::new(),
        source_origin: None,
        exported_to_user_dir: false,
    };
    let err = export_sandbox_download_to_dir_checked(
        &outside_item,
        Some(&downloads_root),
        &user_dl_dir,
    )
    .expect_err("must reject file outside sandbox downloads dir");
    assert!(
        err.contains("超出") || err.contains("安全拦截"),
        "unexpected error: {err}"
    );

    // 3. Rejects dangerous executable/script filenames (even if source bytes are plain)
    for bad_name in ["installer.command", "setup.exe", "dropper.sh"] {
        let mut bad_item = safe_item.clone();
        bad_item.file_name = bad_name.to_string();
        assert!(
            export_sandbox_download_to_dir_checked(&bad_item, Some(&downloads_root), &user_dl_dir)
                .is_err(),
            "must block dangerous export extension: {bad_name}"
        );
    }

    // 4. Rejects symlink inside sandbox downloads pointing outside + refuses dangling target symlink
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let sym_in_sandbox = downloads_root.join("escape.pdf");
        symlink(&outside_secret, &sym_in_sandbox).expect("create escape symlink");
        let sym_item = BrowserSubagentDownloadItem {
            file_name: "escape.pdf".to_string(),
            sandbox_path: sym_in_sandbox.to_string_lossy().to_string(),
            size_bytes: 19,
            sha256: String::new(),
            source_origin: None,
            exported_to_user_dir: false,
        };
        assert!(
            export_sandbox_download_to_dir_checked(&sym_item, Some(&downloads_root), &user_dl_dir)
                .is_err(),
            "must reject symlink source inside sandbox"
        );
        assert!(
            export_sandbox_download_to_dir(&sym_item, &user_dl_dir).is_err(),
            "unchecked helper must also reject symlink source"
        );

        // Dangling symlink at target_dir/invoice-2026.pdf pointing to an uncreated sensitive host file
        let dangling_dir = tmp.path().join("dangling_target");
        std::fs::create_dir_all(&dangling_dir).expect("dangling dir");
        let sensitive_uncreated = tmp.path().join("sensitive_target_must_not_exist.txt");
        symlink(&sensitive_uncreated, dangling_dir.join("invoice-2026.pdf"))
            .expect("create dangling target symlink");

        let safe_dest = export_sandbox_download_to_dir_checked(
            &safe_item,
            Some(&downloads_root),
            &dangling_dir,
        )
        .expect("should bypass dangling symlink via atomic create_new suffix");
        assert!(
            !sensitive_uncreated.exists(),
            "dangling symlink target must NEVER be created or written"
        );
        assert_eq!(
            safe_dest.file_name().and_then(|s| s.to_str()),
            Some("invoice-2026 (1).pdf")
        );
        assert_eq!(
            std::fs::read(&safe_dest).expect("read suffixed export"),
            b"%PDF-1.4 clean payload"
        );
    }

    // 5. All 0..=999 collision slots occupied -> must return Err and NEVER overwrite existing file
    let full_dir = tmp.path().join("full_collisions");
    std::fs::create_dir_all(&full_dir).expect("full dir");
    let sentinel = b"EXISTING_USER_FILE_DO_NOT_OVERWRITE";
    std::fs::write(full_dir.join("invoice-2026.pdf"), sentinel).expect("write base sentinel");
    for idx in 1..=999usize {
        std::fs::write(full_dir.join(format!("invoice-2026 ({idx}).pdf")), b"x")
            .expect("write collision slot");
    }
    let err = export_sandbox_download_to_dir_checked(&safe_item, Some(&downloads_root), &full_dir)
        .expect_err("must refuse to overwrite when all 0..=999 slots exist");
    assert!(
        err.contains("拒绝覆写") || err.contains("999"),
        "unexpected error: {err}"
    );
    assert_eq!(
        std::fs::read(full_dir.join("invoice-2026.pdf")).expect("read sentinel"),
        sentinel,
        "base existing file must remain untouched"
    );
}

#[test]
fn h2_allow_always_persistence_fail_closed_on_corrupted_json_and_concurrent_safe() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. Corrupted existing preferences.json must fail-closed and NEVER be overwritten with defaults
    let corrupt_dir = tmp.path().join("corrupt_prefs");
    std::fs::create_dir_all(&corrupt_dir).expect("corrupt dir");
    let corrupt_payload = "{ \"local_passcode_hash\": \"keep_me\", BROKEN_JSON";
    std::fs::write(corrupt_dir.join("preferences.json"), corrupt_payload)
        .expect("write corrupted json");
    let err = persist_allow_always_origin_to_preferences_dir(&corrupt_dir, "https://docs.rs")
        .expect_err("corrupted preferences.json must fail-closed");
    assert!(
        err.contains("拒绝覆写") || err.contains("解析"),
        "unexpected error: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(corrupt_dir.join("preferences.json")).expect("read raw"),
        corrupt_payload,
        "corrupted preferences.json must remain byte-for-byte untouched"
    );

    // 2. Concurrent AllowAlways writes across 12 threads preserve all 12 rules + existing fields
    let concurrent_dir = tmp.path().join("concurrent_prefs");
    let mut seed = AppPreferences::default();
    seed.local_passcode_hash = Some("argon2id$preserve_me".to_string());
    seed.save_to_dir(&concurrent_dir).expect("seed prefs");

    let mut handles = Vec::new();
    for i in 0..12usize {
        let dir = concurrent_dir.clone();
        handles.push(std::thread::spawn(move || {
            let rule = format!("https://site{i}.example.com");
            let r1 = persist_allow_always_origin_to_preferences_dir(&dir, &rule)
                .expect("first concurrent write");
            let r2 = persist_allow_always_origin_to_preferences_dir(&dir, &rule)
                .expect("idempotent second write");
            assert_eq!(r1, r2);
        }));
    }
    for h in handles {
        h.join().expect("thread join");
    }

    let final_prefs = AppPreferences::load_from_dir_strict(&concurrent_dir)
        .expect("strict load succeeds")
        .expect("prefs exists");
    assert_eq!(
        final_prefs.local_passcode_hash.as_deref(),
        Some("argon2id$preserve_me")
    );
    assert_eq!(
        final_prefs.browser.agent_allowed_origins.len(),
        12,
        "all 12 concurrent allowlist rules must survive without lost updates: {:?}",
        final_prefs.browser.agent_allowed_origins
    );
    for i in 0..12usize {
        let expected = format!("https://site{i}.example.com");
        assert!(
            final_prefs
                .browser
                .agent_allowed_origins
                .iter()
                .any(|r| r == &expected),
            "missing rule {expected}"
        );
    }
}

#[test]
fn m1_missing_domain_approval_guard_fails_closed_and_arms_500ms_lock() {
    let t0 = Instant::now();
    // Missing prompt (None) MUST be locked (fail-closed)
    assert!(!is_domain_approval_prompt_unlocked(None, t0));

    // Clicking when no guard exists in map MUST fail-closed, arm a new 500ms guard, and reject click
    let mut prompts = std::collections::HashMap::new();
    let card_id = "domain_approval_orig_missing_guard";
    let err = try_resolve_domain_approval_guard_in_map(
        &mut prompts,
        card_id,
        OriginApprovalDecision::AllowOnce,
        t0,
    )
    .expect_err("missing guard must reject immediate click");
    assert!(err.contains("防误点"), "unexpected guard error: {err}");
    assert!(
        prompts.contains_key(card_id),
        "missing guard must be armed on the spot"
    );
    assert!(!is_domain_approval_prompt_unlocked(prompts.get(card_id), t0));

    // Still locked at 499ms
    assert!(try_resolve_domain_approval_guard_in_map(
        &mut prompts,
        card_id,
        OriginApprovalDecision::AllowOnce,
        t0 + Duration::from_millis(ACTIVATION_DELAY_MS - 1),
    )
    .is_err());

    // Unlocks at >= 500ms
    let t_unlock = t0 + Duration::from_millis(ACTIVATION_DELAY_MS);
    assert!(is_domain_approval_prompt_unlocked(
        prompts.get(card_id),
        t_unlock
    ));
    let resolved = try_resolve_domain_approval_guard_in_map(
        &mut prompts,
        card_id,
        OriginApprovalDecision::AllowOnce,
        t_unlock,
    )
    .expect("must unlock after 500ms");
    assert_eq!(resolved, OriginApprovalDecision::AllowOnce);
}

#[test]
fn m2_subagent_activity_mark_completed_and_verified_screenshot_reader_blocks_symlinks() {
    let mut card = BrowserSubagentActivityCard::new("bsub_done_1", "sess_done_1");
    card.push_step(BrowserSubagentStepItem {
        step_index: 0,
        operation: "browser_navigate".to_string(),
        target: Some("https://docs.rs".to_string()),
        status: "ok".to_string(),
        screenshot_path: None,
    });
    assert_eq!(card.status, AssistCardStatus::AwaitingUser);
    assert_eq!(card.status_label, "执行中");

    card.mark_completed();
    assert_eq!(card.status, AssistCardStatus::Completed);
    assert_eq!(card.status_label, "已完成");
    let raw = serde_json::to_string(&card).expect("serialize completed card");
    let decoded: BrowserSubagentActivityCard =
        serde_json::from_str(&raw).expect("deserialize completed card");
    assert_eq!(decoded.status, AssistCardStatus::Completed);
    assert_eq!(decoded.status_label, "已完成");

    // Verified screenshot reader security checks
    let tmp = tempfile::tempdir().expect("tempdir");
    let sandbox_dir = tmp.path().join("sandbox");
    let sandbox = SessionSandbox::new(&sandbox_dir, "sess_shot_sec").expect("sandbox");
    let valid_shot = sandbox.references_dir().join("step-0.png");
    let png_bytes = b"\x89PNG\r\n\x1a\nmock_png_data";
    std::fs::write(&valid_shot, png_bytes).expect("write valid shot");
    let roots = vec![sandbox.root_dir().to_path_buf()];

    // Valid screenshot inside sandbox root succeeds
    let read_ok =
        read_verified_subagent_screenshot(&valid_shot, &roots).expect("valid shot reads ok");
    assert_eq!(read_ok, png_bytes);

    // Empty allowed_roots fails closed
    assert!(read_verified_subagent_screenshot(&valid_shot, &[]).is_err());

    // File outside allowed roots rejected
    let outside_file = tmp.path().join("outside.png");
    std::fs::write(&outside_file, png_bytes).expect("write outside png");
    assert!(read_verified_subagent_screenshot(&outside_file, &roots).is_err());

    // Oversized screenshot (> 4 MiB) rejected
    let huge_shot = sandbox.references_dir().join("huge.png");
    std::fs::write(&huge_shot, vec![0u8; 4 * 1024 * 1024 + 16]).expect("write huge shot");
    assert!(read_verified_subagent_screenshot(&huge_shot, &roots).is_err());

    // Symlink inside sandbox pointing outside rejected
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let sym_shot = sandbox.references_dir().join("evil-link.png");
        symlink(&outside_file, &sym_shot).expect("create symlink shot");
        assert!(read_verified_subagent_screenshot(&sym_shot, &roots).is_err());
    }
}
