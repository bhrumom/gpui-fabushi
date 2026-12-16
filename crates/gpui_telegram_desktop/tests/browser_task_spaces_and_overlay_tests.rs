//! Pure-logic unit & contract tests for Fabushi Browser v2 Desktop UX:
//! 1. Fabushi Agent TaskSpaces Co-Browsing state machine, focus protection for `我的空间`,
//!    and `PageLedger`-compatible ownership preservation on space finish.
//! 2. Live Agent Cursor highlight state transitions, auto-hide on user takeover, coordinate
//!    projection/clamping, and Takeover / JS Dialog / Permission banner formatting.
//! 3. One-click local browser login migration discovery (Chrome/Edge/Brave/Arc) and
//!    macOS Keychain / TCC guidance formatting with zero-cloud-upload messaging.
//! 4. `whats_new_releases.json` `v2.20.0` schema and strict `Fabushi` branding compliance.

use std::path::PathBuf;

use bot_browser::engine::{
    DetectedBrowserProfile, DetectedBrowserSource, DialogKind, ExternalBrowserEngine,
    PermissionKind,
};
use bot_browser::{
    AssistCardPayload, AssistCardStatus, BrowserControlMode, ChromeImportProbe, TakeoverReason,
};
use browser_policy::BrowserPermissionPromptReason;
use gpui_telegram_desktop::views::browser::{
    collect_importable_profiles, format_concise_action_pill, format_js_dialog_banner,
    format_login_import_feedback, format_manual_takeover_banner, format_permission_banner,
    format_permission_reason_banner, format_permission_reason_banner_from_keys,
    format_takeover_overlay_banner, format_tcc_keychain_guidance, format_waiting_takeover_banner,
    permission_kind_to_reason, project_cursor_to_canvas_px, resolve_browser_takeover_banner_model,
    AgentOverlayState, FinishSpacePolicy, LoginImportFeedback, LoginImportPopoverState,
    TaskSpaceKind, TaskSpaceStatus, TaskSpacesState, TaskTabOrigin, USER_TASK_SPACE_ID,
};
use gpui_telegram_desktop::views::conversation_stage::{ConversationStage, MessageContent};

// ============================================================================
// 1. TaskSpaces State Machine, Focus Protection & PageLedger Ownership
// ============================================================================

#[test]
fn test_task_spaces_default_user_space_and_focus_protection() {
    let mut state = TaskSpacesState::new(Some("user_tab_1".to_string()));
    assert!(state.is_user_space_active());
    assert_eq!(state.active_space_id, USER_TASK_SPACE_ID);
    assert_eq!(state.active_space().kind, TaskSpaceKind::User);
    assert_eq!(state.active_space().tab_count(), 1);
    assert_eq!(state.tab_origin("user_tab_1"), TaskTabOrigin::User);

    // Parallel Agent TaskSpaces arrive in background — MUST NEVER steal focus from `我的空间`.
    state.upsert_agent_space_event(
        "space_research",
        "竞品调研",
        TaskSpaceStatus::Running,
        Some("agent_tab_1"),
        &["agent_tab_1".to_string(), "agent_tab_2".to_string()],
        Some("正在整理表格并核对报价数据"),
        true,
        1_000,
    );
    state.upsert_agent_space_event(
        "space_checkout",
        "下单核对",
        TaskSpaceStatus::AwaitingTakeover,
        Some("agent_tab_3"),
        &["agent_tab_3".to_string()],
        Some("Waiting for human login verification"),
        false,
        1_005,
    );

    assert!(
        state.is_user_space_active(),
        "background agent spaces must NEVER steal focus away from My Space"
    );
    assert!(
        !state.should_allow_background_agent_focus("agent_tab_1"),
        "focus guard must block background focus steals while user browses My Space"
    );
    assert!(
        !state.should_allow_background_agent_focus("agent_tab_3"),
        "focus guard must block takeover focus steals while user browses My Space"
    );
    assert_eq!(state.running_agent_count(), 2);

    let research = state.space_by_id("space_research").expect("research space");
    assert_eq!(research.tab_count(), 2);
    assert_eq!(research.status, TaskSpaceStatus::Running);
    assert_eq!(state.tab_origin("agent_tab_1"), TaskTabOrigin::Agent);
    assert_eq!(state.tab_origin("agent_tab_2"), TaskTabOrigin::Agent);
    assert_eq!(
        research.action_pill.as_deref(),
        Some("正在整理表格并核对报价数据")
    );

    // Explicitly selecting an Agent space allows focus updates ONLY for that space.
    let selected_tab = state.select_space("space_research");
    assert_eq!(selected_tab.as_deref(), Some("agent_tab_1"));
    assert!(!state.is_user_space_active());
    assert!(state.should_allow_background_agent_focus("agent_tab_1"));
    assert!(state.should_allow_background_agent_focus("agent_tab_2"));
    assert!(!state.should_allow_background_agent_focus("agent_tab_3"));
}

#[test]
fn test_task_spaces_takeover_handback_and_wire_status_mapping() {
    assert_eq!(
        TaskSpaceStatus::from_wire_status("running"),
        TaskSpaceStatus::Running
    );
    assert_eq!(
        TaskSpaceStatus::from_wire_status("needs_takeover"),
        TaskSpaceStatus::AwaitingTakeover
    );
    assert_eq!(
        TaskSpaceStatus::from_wire_status("user_control"),
        TaskSpaceStatus::UserTakeover
    );
    assert_eq!(
        TaskSpaceStatus::from_wire_status("finished"),
        TaskSpaceStatus::Completed
    );
    assert_eq!(TaskSpaceStatus::Running.label(true), "运行中");
    assert_eq!(TaskSpaceStatus::AwaitingTakeover.label(true), "待你接管");
    assert_eq!(TaskSpaceStatus::Completed.label(true), "已完成");
    assert_ne!(
        TaskSpaceStatus::Running.dot_rgb(),
        TaskSpaceStatus::AwaitingTakeover.dot_rgb()
    );

    let mut state = TaskSpacesState::new(Some("u1".to_string()));
    state.upsert_agent_space_event(
        "space_form",
        "表单填写",
        TaskSpaceStatus::Running,
        Some("a1"),
        &["a1".to_string()],
        Some("正在填写表单..."),
        true,
        10,
    );

    let tab = state.take_over_space("space_form", true);
    assert_eq!(tab.as_deref(), Some("a1"));
    assert_eq!(state.active_space_id, "space_form");
    assert_eq!(
        state.space_by_id("space_form").unwrap().status,
        TaskSpaceStatus::UserTakeover
    );

    let handed = state.hand_back_space("space_form", true);
    assert_eq!(handed.as_deref(), Some("a1"));
    assert_eq!(
        state.space_by_id("space_form").unwrap().status,
        TaskSpaceStatus::Running
    );
}

#[test]
fn test_task_spaces_finish_policies_preserve_user_owned_tabs() {
    // Case A: KeepResultPages retains active agent result tab + any user tab in My Space,
    // closing only intermediate agent-owned tabs.
    let mut keep_state = TaskSpacesState::new(Some("user_home".to_string()));
    keep_state.register_user_tab("user_precious", false);
    keep_state.upsert_agent_space_event(
        "space_a",
        "报告检索",
        TaskSpaceStatus::Completed,
        Some("agent_result"),
        &[
            "agent_intermediate".to_string(),
            "agent_result".to_string(),
            "user_precious".to_string(),
        ],
        None,
        true,
        100,
    );
    // `user_precious` must NEVER be downgraded from User -> Agent ownership.
    assert_eq!(keep_state.tab_origin("user_precious"), TaskTabOrigin::User);
    assert_eq!(
        keep_state.tab_origin("agent_intermediate"),
        TaskTabOrigin::Agent
    );
    assert_eq!(keep_state.tab_origin("agent_result"), TaskTabOrigin::Agent);

    assert!(keep_state.select_space("space_a").is_some());
    assert!(keep_state.request_finish_space("space_a"));
    assert_eq!(
        keep_state.finish_prompt_space_id.as_deref(),
        Some("space_a")
    );

    let plan_keep = keep_state
        .finish_space("space_a", FinishSpacePolicy::KeepResultPages)
        .expect("finish plan");
    assert_eq!(plan_keep.tabs_to_close, vec!["agent_intermediate".to_string()]);
    assert!(plan_keep
        .tabs_retained_to_user
        .contains(&"agent_result".to_string()));
    assert!(plan_keep
        .tabs_retained_to_user
        .contains(&"user_precious".to_string()));
    assert_eq!(plan_keep.next_active_space_id, USER_TASK_SPACE_ID);
    assert!(keep_state.is_user_space_active());
    assert_eq!(keep_state.tab_origin("agent_result"), TaskTabOrigin::User);
    assert!(keep_state.space_by_id("space_a").is_none());

    // Case B: CloseAllAgentTabs closes ALL agent tabs while preserving user-owned tabs.
    let mut close_state = TaskSpacesState::new(Some("user_home".to_string()));
    close_state.register_user_tab("user_keep_me", false);
    close_state.upsert_agent_space_event(
        "space_b",
        "批量采集",
        TaskSpaceStatus::Running,
        Some("ag_2"),
        &[
            "ag_1".to_string(),
            "ag_2".to_string(),
            "user_keep_me".to_string(),
        ],
        Some("正在提取结果…"),
        true,
        200,
    );
    let plan_close = close_state
        .finish_space("space_b", FinishSpacePolicy::CloseAllAgentTabs)
        .expect("close plan");
    assert_eq!(
        plan_close.tabs_to_close,
        vec!["ag_1".to_string(), "ag_2".to_string()]
    );
    assert_eq!(
        plan_close.tabs_retained_to_user,
        vec!["user_keep_me".to_string()]
    );
    assert!(
        !plan_close
            .tabs_to_close
            .contains(&"user_keep_me".to_string()),
        "user-owned tabs MUST NEVER be closed by CloseAllAgentTabs"
    );
    assert!(!close_state.request_finish_space(USER_TASK_SPACE_ID));
    assert!(close_state
        .finish_space(USER_TASK_SPACE_ID, FinishSpacePolicy::CloseAllAgentTabs)
        .is_none());
}

#[test]
fn test_concise_action_pill_clamping() {
    assert_eq!(format_concise_action_pill("", true), "正在处理页面…");
    assert_eq!(format_concise_action_pill("   ", false), "Working on page…");
    assert_eq!(
        format_concise_action_pill("Filling shipping address form on checkout page now", false),
        "Filling shipping address form on…"
    );
    let zh = format_concise_action_pill("正在自动填写非常长的跨国订单收货地址表单并等待校验通过", true);
    assert!(zh.ends_with('…'));
    assert!(zh.chars().count() <= 16);
}

// ============================================================================
// 2. Live Agent Cursor Highlight & Takeover / JS Dialog / Permission Banners
// ============================================================================

#[test]
fn test_agent_cursor_visibility_and_auto_hide_on_takeover() {
    let mut overlay = AgentOverlayState::new();
    let ai_mode = BrowserControlMode::AiControlling {
        active_step: 2,
        status_text: "Filling form".to_string(),
    };

    overlay.update_action_status(
        "sess_1",
        "正在填写表单…",
        Some(320.0),
        Some(180.0),
        true,
        true,
        1_000,
    );

    // Visible while agent controls the active Agent TaskSpace.
    let vis = overlay
        .visible_cursor_for_session("sess_1", &ai_mode, false)
        .expect("cursor should be visible during AiControlling in Agent space");
    assert_eq!(vis.x, 320.0);
    assert_eq!(vis.y, 180.0);
    assert_eq!(vis.action_label, "正在填写表单…");

    // Hidden while viewing `我的空间` even if background agent is running.
    assert!(
        overlay
            .visible_cursor_for_session("sess_1", &ai_mode, true)
            .is_none(),
        "agent cursor must NEVER render inside My Space"
    );

    // Automatically hidden on UserTakeover.
    let takeover_mode = BrowserControlMode::UserTakeover { paused_at_step: 2 };
    overlay.on_control_mode_changed("sess_1", &takeover_mode);
    assert!(
        overlay
            .visible_cursor_for_session("sess_1", &takeover_mode, false)
            .is_none(),
        "agent cursor must auto-hide on UserTakeover"
    );
    assert!(
        overlay
            .visible_cursor_for_session("sess_1", &ai_mode, false)
            .is_none(),
        "cursor stays hidden until a fresh agent-controlled coordinate arrives"
    );

    // Invalid/negative coordinates are ignored safely.
    overlay.update_action_status(
        "sess_bad",
        "Click",
        Some(-10.0),
        Some(f64::NAN),
        true,
        false,
        2_000,
    );
    assert!(overlay
        .visible_cursor_for_session("sess_bad", &ai_mode, false)
        .is_none());
}

#[test]
fn test_cursor_projection_clamping_and_edge_flipping() {
    // Center point on 1200x800 canvas (1:1 CSS viewport)
    let center = project_cursor_to_canvas_px(
        400.0, 300.0, 1200.0, 800.0, 1200.0, 800.0, 0.0, 0.0, 1200.0, 800.0,
    )
    .expect("center projection");
    assert_eq!(center.cursor_left, 400.0);
    assert_eq!(center.cursor_top, 300.0);
    assert!(!center.flipped_left);
    assert!(!center.flipped_up);

    // Bottom-right corner flips floating pill left & up so it stays readable inside viewport.
    let corner = project_cursor_to_canvas_px(
        1180.0, 785.0, 1200.0, 800.0, 1200.0, 800.0, 0.0, 0.0, 1200.0, 800.0,
    )
    .expect("corner projection");
    assert!(corner.flipped_left);
    assert!(corner.flipped_up);
    assert!(corner.pill_left < corner.cursor_left);
    assert!(corner.pill_top < corner.cursor_top);

    // Centered device emulation draw rect offset (x=400, w=400 for 400px CSS mobile viewport)
    let mobile = project_cursor_to_canvas_px(
        200.0, 400.0, 1200.0, 800.0, 400.0, 800.0, 400.0, 0.0, 400.0, 800.0,
    )
    .expect("mobile device projection");
    assert_eq!(mobile.cursor_left, 600.0);
    assert_eq!(mobile.cursor_top, 400.0);
}

#[test]
fn test_takeover_js_dialog_and_permission_banner_formatting() {
    let login = TakeoverReason::Login {
        origin: "https://github.com".to_string(),
        signal: "password_input".to_string(),
        vault_available: true,
    };
    let login_zh = format_takeover_overlay_banner(&login, true);
    assert_eq!(login_zh.code, "AUTH_REQUIRED");
    assert!(login_zh.title.contains("github.com"));
    assert_eq!(login_zh.primary_action_label, "我已完成，交回 Agent");
    assert!(login_zh.show_login_import_cta);
    assert!(login_zh
        .local_privacy_badge
        .as_deref()
        .is_some_and(|b| b.contains("零云端上传")));

    let payment = TakeoverReason::Payment {
        origin: "https://checkout.stripe.com".to_string(),
        signal: "card_number_field".to_string(),
    };
    let pay_en = format_takeover_overlay_banner(&payment, false);
    assert_eq!(pay_en.code, "PAYMENT_REQUIRED");
    assert_eq!(pay_en.accent_rgb, 0xEF4444);
    assert!(pay_en.local_privacy_badge.is_some());
    assert!(pay_en.primary_action_label.contains("Hand back to Agent"));

    let captcha = TakeoverReason::Captcha {
        origin: "https://example.com".to_string(),
        signal: "turnstile_widget".to_string(),
    };
    let cap_zh = format_takeover_overlay_banner(&captcha, true);
    assert_eq!(cap_zh.code, "CAPTCHA_CHALLENGE");
    assert!(cap_zh.explanation.contains("turnstile_widget"));

    let domain_spoof = TakeoverReason::DomainApproval {
        origin: "https://xn--pple-43d.com".to_string(),
        host: "xn--pple-43d.com".to_string(),
        is_loopback: false,
        display_warning: Some("Mixed-script IDN lookalike".to_string()),
    };
    let dom_en = format_takeover_overlay_banner(&domain_spoof, false);
    assert_eq!(dom_en.code, "DOMAIN_APPROVAL_REQUIRED");
    assert_eq!(dom_en.accent_rgb, 0xEF4444);
    assert!(dom_en.explanation.contains("Mixed-script IDN lookalike"));

    let sensitive = TakeoverReason::SensitiveAction {
        origin: "https://console.aws.amazon.com".to_string(),
        description: "Delete production IAM key".to_string(),
    };
    let sens_zh = format_takeover_overlay_banner(&sensitive, true);
    assert_eq!(sens_zh.code, "SENSITIVE_ACTION_REQUIRED");
    assert_eq!(sens_zh.badge, "敏感操作确认");
    assert!(sens_zh.explanation.contains("Delete production IAM key"));

    let assist = TakeoverReason::UserAssist {
        origin: "https://mp.weixin.qq.com".to_string(),
        description: "请核对封面后点击继续".to_string(),
    };
    let assist_zh = format_takeover_overlay_banner(&assist, true);
    assert_eq!(assist_zh.code, "USER_ASSIST_REQUIRED");
    assert_eq!(assist_zh.badge, "助手请求协助");
    assert_eq!(assist_zh.accent_rgb, 0x3B82F6);
    assert!(assist_zh.title.contains("mp.weixin.qq.com"));
    assert!(!assist_zh.title.contains("敏感操作"));
    assert!(assist_zh.explanation.contains("请核对封面后点击继续"));
    let assist_en = format_takeover_overlay_banner(&assist, false);
    assert_eq!(assist_en.badge, "Assistant Handoff");
    assert!(assist_en.title.contains("mp.weixin.qq.com"));

    let manual = format_manual_takeover_banner("竞品调研", true);
    assert_eq!(manual.code, "USER_TAKEOVER");
    assert_eq!(manual.primary_action_label, "我已完成，交回 Agent");
    assert!(manual.local_privacy_badge.is_some());

    // JS Dialog banners
    let alert_zh = format_js_dialog_banner("https://app.example.com", DialogKind::Alert, "Saved!", true);
    assert_eq!(alert_zh.accept_label, "同意");
    assert!(alert_zh.cancel_label.is_none());

    let confirm_en = format_js_dialog_banner(
        "https://app.example.com",
        DialogKind::Confirm,
        "Submit order?",
        false,
    );
    assert_eq!(confirm_en.accept_label, "Accept");
    assert_eq!(confirm_en.cancel_label.as_deref(), Some("Cancel"));

    let leave_zh = format_js_dialog_banner("https://docs.example.com", DialogKind::Leave, "", true);
    assert!(leave_zh.is_leave_warning);
    assert_eq!(leave_zh.cancel_label.as_deref(), Some("取消"));

    // Permission banner
    let perm_zh = format_permission_banner(
        "https://meet.example.com",
        &[PermissionKind::Camera, PermissionKind::Microphone],
        2,
        true,
    );
    assert!(perm_zh.message.contains("摄像头"));
    assert!(perm_zh.message.contains("麦克风"));
    assert_eq!(perm_zh.allow_label, "同意");
    assert_eq!(perm_zh.deny_label, "取消");
    assert!(perm_zh.waiting_note.as_deref().is_some_and(|w| w.contains('2')));
}

// ============================================================================
// 3. One-Click Local Browser Login Migration Discovery & TCC Guidance
// ============================================================================

#[test]
fn test_login_import_profile_discovery_and_tcc_guidance() {
    let mk_profile = |name: &str, cookie_path: Option<&str>| DetectedBrowserProfile {
        id: name.to_lowercase(),
        name: name.to_string(),
        directory: PathBuf::from("/tmp/prof"),
        history_db: None,
        cookies_db: cookie_path.map(PathBuf::from),
        used_ms: 100,
    };

    let sources = vec![
        DetectedBrowserSource {
            id: "safari".to_string(),
            name: "Safari".to_string(),
            engine: ExternalBrowserEngine::Safari,
            profiles: vec![mk_profile("Default", Some("/tmp/safari/Cookies.binarycookies"))],
        },
        DetectedBrowserSource {
            id: "brave".to_string(),
            name: "Brave".to_string(),
            engine: ExternalBrowserEngine::Chromium,
            profiles: vec![mk_profile("Default", Some("/tmp/brave/Cookies"))],
        },
        DetectedBrowserSource {
            id: "edge".to_string(),
            name: "Microsoft Edge".to_string(),
            engine: ExternalBrowserEngine::Chromium,
            profiles: vec![mk_profile("Work", Some("/tmp/edge/Cookies"))],
        },
        DetectedBrowserSource {
            id: "arc".to_string(),
            name: "Arc".to_string(),
            engine: ExternalBrowserEngine::Chromium,
            profiles: vec![mk_profile("Default", Some("/tmp/arc/Cookies"))],
        },
        DetectedBrowserSource {
            id: "chrome".to_string(),
            name: "Google Chrome".to_string(),
            engine: ExternalBrowserEngine::Chromium,
            profiles: vec![
                mk_profile("Default", Some("/tmp/chrome/Default/Cookies")),
                mk_profile("NoCookies", None),
            ],
        },
    ];

    let ordered = collect_importable_profiles(&sources);
    let ids: Vec<&str> = ordered.iter().map(|p| p.browser_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["chrome", "arc", "edge", "brave"],
        "must filter to Chromium profiles with Cookies DB and prioritize Chrome > Arc > Edge > Brave"
    );

    let mut popover = LoginImportPopoverState::default();
    popover.apply_probe_results(
        &[],
        ChromeImportProbe::PermissionDeniedTcc {
            path: PathBuf::from("/Users/test/Library/Application Support/Google/Chrome/Default/Cookies"),
            guidance: "macOS TCC denied read access".to_string(),
        },
    );
    assert!(matches!(
        popover.feedback,
        LoginImportFeedback::PermissionDeniedTcc { .. }
    ));

    let (is_warn, tcc_zh) =
        format_login_import_feedback(&popover.feedback, true).expect("TCC feedback");
    assert!(is_warn);
    assert!(tcc_zh.contains("钥匙串"));
    assert!(tcc_zh.contains("零云端上传"));

    let (is_err, ok_en) = format_login_import_feedback(
        &LoginImportFeedback::Imported {
            browser_name: "Google Chrome".to_string(),
            profile_name: "Default".to_string(),
            imported_count: 42,
            skipped_encrypted: 0,
            skipped_expired: 3,
            local_storage_origins_count: 4,
            local_storage_entries_count: 18,
            skipped_app_bound_v20: 0,
            diagnostic_guidance: None,
        },
        false,
    )
    .expect("imported feedback");
    assert!(!is_err);
    assert!(ok_en.contains("42"));
    assert!(ok_en.contains("18 LocalStorage"));
    assert!(ok_en.contains("4 origin(s)"));
    assert!(ok_en.contains("zero cloud upload"));

    // Windows Chrome 127+ App-Bound (v20) cookie guidance must surface transparently.
    let (is_warn_v20, v20_zh) = format_login_import_feedback(
        &LoginImportFeedback::Imported {
            browser_name: "Google Chrome".to_string(),
            profile_name: "Default".to_string(),
            imported_count: 0,
            skipped_encrypted: 0,
            skipped_expired: 0,
            local_storage_origins_count: 0,
            local_storage_entries_count: 0,
            skipped_app_bound_v20: 19,
            diagnostic_guidance: Some("App-Bound v20 DPAPI requires elevated IElevator".to_string()),
        },
        true,
    )
    .expect("v20 guidance");
    assert!(is_warn_v20);
    assert!(v20_zh.contains("v20"));
    assert!(v20_zh.contains("19"));
    assert!(v20_zh.contains("Fabushi Chrome 扩展"));

    // Firefox profiles are now discovered alongside Chromium-family browsers (Safari remains excluded).
    let ff_sources = vec![DetectedBrowserSource {
        id: "firefox".to_string(),
        name: "Mozilla Firefox".to_string(),
        engine: ExternalBrowserEngine::Firefox,
        profiles: vec![DetectedBrowserProfile {
            id: "default-release".to_string(),
            name: "default-release".to_string(),
            directory: PathBuf::from("/tmp/firefox/default-release"),
            history_db: None,
            cookies_db: Some(PathBuf::from("/tmp/firefox/default-release/cookies.sqlite")),
            used_ms: 0,
        }],
    }];
    let ff_options = collect_importable_profiles(&ff_sources);
    assert_eq!(ff_options.len(), 1);
    assert_eq!(ff_options[0].browser_id, "firefox");
    assert_eq!(ff_options[0].engine, ExternalBrowserEngine::Firefox);

    let guidance_en = format_tcc_keychain_guidance("", false);
    assert!(guidance_en.contains("Keychain"));
    assert!(guidance_en.contains("Fabushi"));
}

// ============================================================================
// 4. Release Notes (`whats_new_releases.json`) v2.20.0 & v2.41.0 Contract & Branding
// ============================================================================

#[test]
fn test_whats_new_releases_v2_20_0_present_and_branded_fabushi() {
    let raw = include_str!("../assets/whats_new_releases.json");
    let parsed: serde_json::Value =
        serde_json::from_str(raw).expect("whats_new_releases.json must be valid JSON");
    let entries = parsed.as_array().expect("root must be JSON array");
    assert!(!entries.is_empty());

    let latest = entries
        .iter()
        .find(|e| e["version"].as_str() == Some("2.20.0"))
        .expect("v2.20.0 release entry must remain present in whats_new_releases.json");
    assert_eq!(latest["version"].as_str(), Some("2.20.0"));
    assert_eq!(
        latest["url"].as_str(),
        Some("https://github.com/bhrumom/gpui-fabushi/releases/tag/v2.20.0")
    );

    let serialized_latest = serde_json::to_string(latest).expect("serialize v2.20.0 entry");
    assert!(serialized_latest.contains("Fabushi"));
    assert!(serialized_latest.contains("TaskSpaces"));
    assert!(serialized_latest.contains("browser_run"));
    assert!(serialized_latest.contains("AXTree"));

    for forbidden in ["Hermes", "OpenBot", "Orca", "OpenCode", "Magpie"] {
        assert!(
            !serialized_latest.contains(forbidden),
            "v2.20.0 release notes must not introduce legacy brand `{forbidden}`"
        );
    }
}

#[test]
fn test_whats_new_releases_v2_41_0_top_entry_and_branded_fabushi() {
    let raw = include_str!("../assets/whats_new_releases.json");
    let parsed: serde_json::Value =
        serde_json::from_str(raw).expect("whats_new_releases.json must be valid JSON");
    let entries = parsed.as_array().expect("root must be JSON array");
    assert!(!entries.is_empty());

    let top = &entries[0];
    assert_eq!(
        top["version"].as_str(),
        Some(env!("CARGO_PKG_VERSION")),
        "top whats_new_releases.json entry must match current workspace version"
    );
    let top_serialized = serde_json::to_string(top).expect("serialize latest entry");
    for forbidden in ["Hermes", "OpenBot", "Orca", "OpenCode", "Magpie"] {
        assert!(
            !top_serialized.contains(forbidden),
            "latest release notes must not introduce legacy brand `{forbidden}`"
        );
    }

    let v241 = entries
        .iter()
        .find(|e| e["version"].as_str() == Some("2.41.0"))
        .expect("v2.41.0 release notes entry must remain present");
    assert_eq!(
        v241["url"].as_str(),
        Some("https://github.com/bhrumom/gpui-fabushi/releases/tag/v2.41.0")
    );
    assert!(v241["zh"]["groups"].as_array().is_some_and(|g| !g.is_empty()));
    assert!(v241["en"]["groups"].as_array().is_some_and(|g| !g.is_empty()));

    let serialized = serde_json::to_string(v241).expect("serialize v2.41.0 entry");
    assert!(serialized.contains("Fabushi"));
    assert!(serialized.contains("browser_code"));
    assert!(serialized.contains("TaskSpaces"));
    assert!(serialized.contains("OOPIF"));

    for forbidden in ["Hermes", "OpenBot", "Orca", "OpenCode", "Magpie"] {
        assert!(
            !serialized.contains(forbidden),
            "v2.41.0 release notes must not introduce legacy brand `{forbidden}`"
        );
    }
}

// ============================================================================
// 5. TaskSpace-Scoped Top Tab Bar & 18-Reason Permission / Device Chooser Banners
// ============================================================================

#[test]
fn test_top_tab_bar_scoping_isolates_user_space_and_parallel_agent_spaces() {
    let mut state = TaskSpacesState::new(Some("user_tab_1".to_string()));
    state.upsert_agent_space_event(
        "space_research",
        "文献检索",
        TaskSpaceStatus::Running,
        Some("agent_r1"),
        &["agent_r1".to_string(), "agent_r2".to_string()],
        Some("Reading docs"),
        true,
        100,
    );
    state.upsert_agent_space_event(
        "space_checkout",
        "下单核对",
        TaskSpaceStatus::Running,
        Some("agent_c1"),
        &["agent_c1".to_string()],
        Some("Inspecting cart"),
        true,
        200,
    );

    let all_open = vec![
        "user_tab_1".to_string(),
        "user_tab_new".to_string(),
        "agent_r1".to_string(),
        "agent_r2".to_string(),
        "agent_c1".to_string(),
    ];

    // In `我的空间`, only user tabs (plus unassigned new user tabs) appear — NEVER agent tabs.
    assert_eq!(state.active_space_id, USER_TASK_SPACE_ID);
    assert_eq!(
        state.visible_tab_ids_for_active_space(&all_open),
        vec!["user_tab_1".to_string(), "user_tab_new".to_string()]
    );

    // Switching to `space_research` shows ONLY `agent_r1` and `agent_r2`.
    state.select_space("space_research");
    assert_eq!(
        state.visible_tab_ids_for_active_space(&all_open),
        vec!["agent_r1".to_string(), "agent_r2".to_string()]
    );

    // Switching to `space_checkout` shows ONLY `agent_c1`.
    state.select_space("space_checkout");
    assert_eq!(
        state.visible_tab_ids_for_active_space(&all_open),
        vec!["agent_c1".to_string()]
    );

    // Finishing `space_checkout` records it in recently_finished_space_ids so an async
    // `Completed` echo cannot resurrect the removed space.
    let plan = state
        .finish_space("space_checkout", FinishSpacePolicy::CloseAllAgentTabs)
        .expect("finish plan");
    assert_eq!(plan.tabs_to_close, vec!["agent_c1".to_string()]);
    assert!(state.space_by_id("space_checkout").is_none());
    state.upsert_agent_space_event(
        "space_checkout",
        "下单核对",
        TaskSpaceStatus::Completed,
        None,
        &[],
        Some("Finished"),
        true,
        300,
    );
    assert!(
        state.space_by_id("space_checkout").is_none(),
        "async Completed echo must not resurrect a space finished in Desktop UI"
    );
}

#[test]
fn test_all_18_permission_and_device_chooser_reason_banners() {
    assert_eq!(BrowserPermissionPromptReason::ALL.len(), 18);

    for reason in BrowserPermissionPromptReason::ALL {
        let zh = format_permission_reason_banner("https://devices.example.com/pair", &[reason], 0, true);
        let en = format_permission_reason_banner("https://devices.example.com/pair", &[reason], 1, false);
        assert_eq!(zh.reason_keys, vec![reason.as_key()]);
        assert_eq!(en.reason_keys, vec![reason.as_key()]);
        assert_eq!(zh.is_device_chooser, reason.is_device_chooser());
        assert!(!zh.title.is_empty());
        assert!(!en.title.is_empty());
        assert_eq!(en.agent_guidance, reason.agent_guidance());
        assert!(en.waiting_note.is_some());

        if reason.is_device_chooser() {
            assert_eq!(zh.badge, "硬件设备选择");
            assert_eq!(en.badge, "Device Chooser");
            assert_eq!(zh.accent_rgb, 0x8B5CF6);
        }

        // TakeoverReason::SensitiveAction carrying any canonical reason key must render its exact label.
        let takeover = format_takeover_overlay_banner(
            &TakeoverReason::SensitiveAction {
                origin: "https://devices.example.com".to_string(),
                description: reason.as_key().to_string(),
            },
            false,
        );
        assert!(
            takeover.title.contains(reason.display_label(false)),
            "takeover banner should include label for {}: {}",
            reason.as_key(),
            takeover.title
        );
    }

    // W3C / Chromium aliases normalize cleanly via format_permission_reason_banner_from_keys.
    let alias_banner = format_permission_reason_banner_from_keys(
        "https://app.example.com",
        &["webusb", "geolocation", "local-network"],
        0,
        false,
    );
    assert_eq!(
        alias_banner.reason_keys,
        vec!["usb", "location", "local_network_access"]
    );
    assert!(alias_banner.is_device_chooser);
    assert_eq!(
        permission_kind_to_reason(PermissionKind::ClipboardRead),
        BrowserPermissionPromptReason::Clipboard
    );
}

#[test]
fn test_waiting_takeover_banner_resolver_covers_unstructured_and_structured_modes() {
    // 1. WaitingForTakeover with NO structured TakeoverReason MUST still produce an actionable banner.
    let waiting_mode = BrowserControlMode::WaitingForTakeover {
        reason: "请在微信公众平台完成扫码登录".to_string(),
    };
    let direct = format_waiting_takeover_banner(
        "https://mp.weixin.qq.com/cgi-bin/home",
        "请在微信公众平台完成扫码登录",
        true,
    );
    assert_eq!(direct.code, "WAITING_FOR_TAKEOVER");
    assert!(direct.title.contains("mp.weixin.qq.com"));
    assert!(direct.explanation.contains("扫码登录"));
    assert_eq!(direct.primary_action_label, "我已完成，交回 Agent");

    let resolved_unstructured = resolve_browser_takeover_banner_model(
        &waiting_mode,
        None,
        "https://mp.weixin.qq.com/cgi-bin/home",
        "我的空间",
        true,
        false,
        true,
    )
    .expect("WaitingForTakeover without structured reason must still show a takeover prompt box");
    assert_eq!(resolved_unstructured.code, "WAITING_FOR_TAKEOVER");
    assert!(resolved_unstructured.explanation.contains("扫码登录"));

    // 2. WaitingForTakeover WITH structured Login reason merges custom bot explanation cleanly.
    let structured_login = TakeoverReason::Login {
        origin: "https://mp.weixin.qq.com".to_string(),
        signal: "qr_login_form".to_string(),
        vault_available: false,
    };
    let resolved_login = resolve_browser_takeover_banner_model(
        &waiting_mode,
        Some(&structured_login),
        "https://mp.weixin.qq.com/cgi-bin/home",
        "我的空间",
        true,
        false,
        true,
    )
    .expect("structured login takeover banner");
    assert_eq!(resolved_login.code, "AUTH_REQUIRED");
    assert!(resolved_login.show_login_import_cta);
    assert!(resolved_login.explanation.contains("扫码登录"));

    // 3. DomainApproval structured reason is suppressed when dedicated domain approval banner is already pending.
    let domain_reason = TakeoverReason::DomainApproval {
        origin: "https://mp.weixin.qq.com".to_string(),
        host: "mp.weixin.qq.com".to_string(),
        is_loopback: false,
        display_warning: None,
    };
    assert!(
        resolve_browser_takeover_banner_model(
            &BrowserControlMode::AiControlling {
                active_step: 1,
                status_text: "opening".to_string(),
            },
            Some(&domain_reason),
            "https://mp.weixin.qq.com",
            "我的空间",
            true,
            true,
            true,
        )
        .is_none(),
        "must not duplicate DomainApproval banner when has_pending_domain_approval is true"
    );

    // 4. Idle mode with no structured reason shows no banner.
    assert!(
        resolve_browser_takeover_banner_model(
            &BrowserControlMode::Idle,
            None,
            "https://mp.weixin.qq.com",
            "我的空间",
            true,
            false,
            true,
        )
        .is_none()
    );
}

#[test]
fn test_side_chat_browser_takeover_card_routes_to_thread_and_resumes_cleanly() {
    let mut stage = ConversationStage::new();
    stage.set_chat(42, "微信公众号", "online", "WX", 0x0A84FF);
    stage.append_and_focus_thread_tab("登录 Gemini。");
    let thread_id = stage
        .active_thread_id
        .clone()
        .expect("active Side Chat thread_id");
    assert!(stage.messages.is_empty());

    let session_id = "btab_mp_gemini";
    let card_id_1 = stage.next_browser_live_card_id_for_session_in_thread(
        42,
        Some(thread_id.as_str()),
        session_id,
    );
    assert!(card_id_1.contains(session_id));

    let payload = AssistCardPayload::BrowserLivePreview {
        card_id: card_id_1.clone(),
        task_id: "task-1".to_string(),
        session_id: session_id.to_string(),
        chat_id: Some(42),
        origin: "https://mp.weixin.qq.com".to_string(),
        target_url: "https://mp.weixin.qq.com/cgi-bin/home".to_string(),
        page_title: "微信公众平台".to_string(),
        status_label: "等待你在浏览器中确认".to_string(),
        reason: Some("请扫码登录微信公众号，完成后点击“我已完成”".to_string()),
        png_bytes: vec![0x89, 0x50, 0x4E, 0x47],
        status: AssistCardStatus::AwaitingUser,
        status_note: None,
        created_at_ms: 1_700_000_000_000,
    };
    let structured = TakeoverReason::Login {
        origin: "https://mp.weixin.qq.com".to_string(),
        signal: "qr_code_login".to_string(),
        vault_available: false,
    };

    stage.upsert_bot_assist_card_with_takeover_reason_in_thread(
        42,
        Some(thread_id.as_str()),
        9_000_001,
        payload,
        Some(structured),
        "10:15".to_string(),
    );

    // Must appear immediately in active Side Chat `stage.messages` and `thread_messages`, NOT in Main Chat `chat_histories[42]`.
    assert_eq!(stage.messages.len(), 1);
    assert!(matches!(
        &stage.messages[0].content,
        MessageContent::LocalBotAssistCard(card) if card.card_id() == card_id_1 && card.takeover_reason.is_some()
    ));
    assert!(
        stage
            .thread_messages
            .get(&(42, thread_id.clone()))
            .is_some_and(|msgs| msgs.len() == 1),
        "takeover card must be stored in Side Chat thread_messages"
    );
    assert!(
        stage
            .chat_histories
            .get(&42)
            .map(|msgs| msgs.is_empty())
            .unwrap_or(true),
        "Side Chat takeover card must NOT leak into Main Chat chat_histories"
    );
    assert!(stage.has_pending_browser_takeover());

    let found = stage
        .find_bot_assist_card_message_with_thread(Some(42), &card_id_1)
        .expect("must find Side Chat takeover card with its thread_id");
    assert_eq!(found.0, 42);
    assert_eq!(found.1.as_deref(), Some(thread_id.as_str()));
    assert_eq!(
        stage
            .find_pending_browser_live_card_id_any_in_thread(
                42,
                Some(thread_id.as_str()),
                session_id,
            )
            .as_deref(),
        Some(card_id_1.as_str())
    );

    // Completing the takeover card must mark it Completed in BOTH `messages` and `thread_messages`.
    let updated = stage.update_bot_assist_card_status(
        Some(42),
        &card_id_1,
        AssistCardStatus::Completed,
        Some("已完成登录".to_string()),
        None,
        None,
        None,
    );
    assert!(updated);
    assert!(!stage.has_pending_browser_takeover());
    assert!(matches!(
        &stage.messages[0].content,
        MessageContent::LocalBotAssistCard(card) if card.status() == AssistCardStatus::Completed
    ));
    let thread_card = &stage.thread_messages[&(42, thread_id.clone())][0];
    assert!(matches!(
        &thread_card.content,
        MessageContent::LocalBotAssistCard(card) if card.status() == AssistCardStatus::Completed
    ));

    // A subsequent takeover on the same session in the same Side Chat must allocate `#2`.
    let card_id_2 = stage.next_browser_live_card_id_for_session_in_thread(
        42,
        Some(thread_id.as_str()),
        session_id,
    );
    assert_ne!(card_id_2, card_id_1);
    assert!(
        card_id_2.ends_with("#2"),
        "expected second takeover card to end with #2, got {card_id_2}"
    );
}

