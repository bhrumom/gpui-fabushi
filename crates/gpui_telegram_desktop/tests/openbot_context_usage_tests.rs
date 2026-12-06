//! Regression test suite for OpenBot-aligned Context Utilization Ring, Context Popover,
//! Compaction Notice progress math, and inline `ContextCompactionMarker` timeline rows.

use gpui_telegram_agent::{
    ContextCategory, ContextCategoryUsage, ContextCompactionReason, ContextCompactionSnapshot,
    ContextCompactionStatus, ContextUsageSnapshot, SessionContextState,
    CONTEXT_COMPACTION_THRESHOLD,
};
use gpui_telegram_desktop::views::conversation_stage::{ConversationStage, StageAction};
use gpui_telegram_desktop::views::openbot::context_usage::{
    category_display_label, compaction_status_label, estimated_compaction_fraction,
    format_compact_tokens, format_compaction_progress, ContextCompactionMarkerModel,
    ContextMeterLevel, ContextPopoverUiAction, ContextUsageViewModel,
};
use gpui_telegram_desktop::views::stage::cards::MessageContent;
use gpui_telegram_desktop::views::stage::stage_bars::TopBarUiAction;

#[test]
fn openbot_compact_token_formatter_matches_zh_and_en_expectations() {
    // Chinese locale mirrors screenshot ("3.1万 / 47.5万 个 token")
    assert_eq!(format_compact_tokens(0, true), "0");
    assert_eq!(format_compact_tokens(850, true), "850");
    assert_eq!(format_compact_tokens(8_420, true), "8,420");
    assert_eq!(format_compact_tokens(31_000, true), "3.1万");
    assert_eq!(format_compact_tokens(200_000, true), "20万");
    assert_eq!(format_compact_tokens(475_000, true), "47.5万");
    assert_eq!(format_compact_tokens(120_000_000, true), "1.2亿");

    // English locale mirrors OpenBot Intl compact ("31K of 475K tokens")
    assert_eq!(format_compact_tokens(0, false), "0");
    assert_eq!(format_compact_tokens(850, false), "850");
    assert_eq!(format_compact_tokens(31_000, false), "31K");
    assert_eq!(format_compact_tokens(475_000, false), "475K");
    assert_eq!(format_compact_tokens(1_048_576, false), "1M");
    assert_eq!(format_compact_tokens(1_500_000_000, false), "1.5B");
}

#[test]
fn meter_level_follows_openbot_four_tier_thresholds() {
    let mut vm = ContextUsageViewModel {
        used_tokens: 31_000,
        window_tokens: 475_000,
        auto_compact_at: Some(CONTEXT_COMPACTION_THRESHOLD),
        ..Default::default()
    };
    assert_eq!(vm.used_percent_rounded(), 7);
    assert_eq!(vm.meter_level(), ContextMeterLevel::Quiet);

    // 55% -> Normal
    vm.used_tokens = 261_250;
    assert_eq!(vm.meter_level(), ContextMeterLevel::Normal);

    // 72% (>= auto_compact_at 80% - 10% = 70%) -> Warning
    vm.used_tokens = 342_000;
    assert_eq!(vm.meter_level(), ContextMeterLevel::Warning);

    // 92% with auto-compaction active stays Warning (not Danger)
    vm.used_tokens = 437_000;
    assert_eq!(vm.meter_level(), ContextMeterLevel::Warning);

    // 92% when auto-compaction is paused -> Danger
    vm.auto_compact_paused = true;
    assert_eq!(vm.meter_level(), ContextMeterLevel::Danger);

    // 92% when unmanaged (auto_compact_at = None, native_managed = false) -> Danger
    vm.auto_compact_paused = false;
    vm.auto_compact_at = None;
    vm.native_managed = false;
    assert_eq!(vm.meter_level(), ContextMeterLevel::Danger);
}

#[test]
fn compaction_progress_follows_exponential_curve_and_slow_mode_timer() {
    assert_eq!(estimated_compaction_fraction(0, 30_000), 0.0);
    let mid = estimated_compaction_fraction(15_000, 30_000);
    assert!(mid > 0.60 && mid < 0.75, "expected ~0.68, got {mid}");

    assert_eq!(
        format_compaction_progress(ContextCompactionStatus::Running, 0, Some(30_000)),
        "0%"
    );
    assert_eq!(
        format_compaction_progress(ContextCompactionStatus::Running, 15_000, Some(30_000)),
        "67%"
    );
    // Past 2 * expected (60s) switches from percentage to M:SS elapsed timer
    assert_eq!(
        format_compaction_progress(ContextCompactionStatus::Running, 65_000, Some(30_000)),
        "1:05"
    );
    // Completed snaps cleanly to 100%
    assert_eq!(
        format_compaction_progress(ContextCompactionStatus::Completed, 4_200, Some(30_000)),
        "100%"
    );

    assert_eq!(
        compaction_status_label(
            ContextCompactionStatus::Running,
            Some(ContextCompactionReason::CacheExpiry),
            true
        ),
        "正在提示缓存过期前压缩上下文"
    );
    assert_eq!(category_display_label(ContextCategory::Skills, true), "技能与子助手");
    assert_eq!(
        category_display_label(ContextCategory::ToolResults, false),
        "Tool calls and results"
    );
}

#[test]
fn context_popover_actions_mutual_exclusion_and_per_chat_isolation() {
    let mut stage = ConversationStage::new();
    stage.set_chat(101, "Fabushi", "bot", "FA", 0x007CF7);
    stage.is_bot_chat = true;

    let state = SessionContextState {
        session_id: "local_chat_101_bot_500".into(),
        model: "gpt-6.1".into(),
        usage: ContextUsageSnapshot {
            used_tokens: 31_000,
            window_tokens: 475_000,
            auto_compact_at: Some(0.80),
            native_managed: false,
            estimated: false,
            categories: vec![
                ContextCategoryUsage {
                    category: ContextCategory::SystemPrompt,
                    tokens: 6_000,
                },
                ContextCategoryUsage {
                    category: ContextCategory::Messages,
                    tokens: 25_000,
                },
            ],
        },
        compaction: None,
        auto_compact_paused: false,
        auto_compact_pause_reason: None,
    };
    let vm = ContextUsageViewModel::from_session_state(&state);
    stage.set_context_usage_for_chat(101, Some(vm));
    assert_eq!(
        stage.context_usage.as_ref().map(|u| u.used_percent_rounded()),
        Some(7)
    );

    // Open model picker, then toggle context popover -> model picker must close cleanly
    stage.apply_topbar_action(TopBarUiAction::ToggleModelPicker);
    assert!(stage.model_picker_open);
    stage.apply_topbar_action(TopBarUiAction::ToggleContextUsagePopover);
    assert!(stage.context_popover_open);
    assert!(!stage.model_picker_open);

    // Toggle category breakdown
    assert!(!stage.context_breakdown_expanded);
    stage.apply_topbar_action(TopBarUiAction::ContextPopoverAction(
        ContextPopoverUiAction::ToggleBreakdown,
    ));
    assert!(stage.context_breakdown_expanded);

    // CompactNow emits StageAction::CompactActiveContext
    stage.apply_topbar_action(TopBarUiAction::ContextPopoverAction(
        ContextPopoverUiAction::CompactNow,
    ));
    assert!(matches!(
        stage.pending_stage_action.take(),
        Some(StageAction::CompactActiveContext)
    ));

    // StartNewChat closes popover and emits StageAction::StartFreshBotChat
    stage.apply_topbar_action(TopBarUiAction::ContextPopoverAction(
        ContextPopoverUiAction::StartNewChat,
    ));
    assert!(!stage.context_popover_open);
    assert!(matches!(
        stage.pending_stage_action.take(),
        Some(StageAction::StartFreshBotChat)
    ));

    // Switching to another chat isolates context usage without leaking chat 101's meter
    stage.set_chat(202, "Alice", "online", "AL", 0x10B981);
    assert!(stage.context_usage.is_none());
    assert!(!stage.context_popover_open);

    // Switching back to chat 101 restores its cached usage immediately
    stage.set_chat(101, "Fabushi", "bot", "FA", 0x007CF7);
    assert_eq!(stage.context_usage.as_ref().map(|u| u.used_tokens), Some(31_000));

    // Logout reset wipes all cached per-chat context state
    stage.reset();
    assert!(stage.context_usage.is_none());
    assert!(stage.context_usage_by_chat.is_empty());
}

#[test]
fn inline_compaction_marker_upserts_in_place_and_supports_removal() {
    let mut stage = ConversationStage::new();
    stage.set_chat(303, "Fabushi", "bot", "FA", 0x007CF7);

    let running = ContextCompactionSnapshot {
        id: "cmp-99".into(),
        started_at_ms: 1_700_000_000_000,
        status: ContextCompactionStatus::Running,
        before_tokens: Some(184_000),
        after_tokens: None,
        expected_ms: Some(10_000),
        reason: Some(ContextCompactionReason::Auto),
        summarized_messages: None,
        error_message: None,
    };
    stage.upsert_context_compaction_marker(
        303,
        ContextCompactionMarkerModel::from_snapshot(&running),
        "14:20",
    );
    assert_eq!(stage.messages.len(), 1);
    assert!(stage.messages[0].is_local_only());

    // Completing the same compaction ID updates the exact same timeline pill in-place
    let done = ContextCompactionSnapshot {
        status: ContextCompactionStatus::Completed,
        after_tokens: Some(23_000),
        ..running
    };
    stage.upsert_context_compaction_marker(
        303,
        ContextCompactionMarkerModel::from_snapshot(&done),
        "14:21",
    );
    assert_eq!(stage.messages.len(), 1);
    match &stage.messages[0].content {
        MessageContent::ContextCompactionMarker(m) => {
            assert_eq!(m.status, ContextCompactionStatus::Completed);
            assert_eq!(m.summary_text(true), "上下文已压缩 · 18.4万 → 2.3万 个 token");
            assert_eq!(m.summary_text(false), "Context compacted · 184K → 23K tokens");
        }
        other => panic!("expected ContextCompactionMarker, got {other:?}"),
    }

    // Removing by compaction_id cleanly deletes the provisional pill
    stage.remove_context_compaction_marker(303, "cmp-99");
    assert!(stage.messages.is_empty());
}

#[test]
fn compaction_completion_replaces_running_marker_even_with_different_id_and_prunes_duplicates() {
    let mut stage = ConversationStage::new();
    stage.set_chat(404, "Fabushi", "bot", "FA", 0x007CF7);

    let running_1 = ContextCompactionSnapshot {
        id: "cmp-run-1".into(),
        started_at_ms: 1_700_000_000_000,
        status: ContextCompactionStatus::Running,
        before_tokens: Some(177_000),
        after_tokens: None,
        expected_ms: Some(8_000),
        reason: Some(ContextCompactionReason::Auto),
        summarized_messages: None,
        error_message: None,
    };
    let running_id = stage.upsert_context_compaction_marker(
        404,
        ContextCompactionMarkerModel::from_snapshot(&running_1),
        "02:16",
    );
    assert_eq!(stage.messages.len(), 1);

    // Even if a Completed snapshot arrives with a different compaction_id, it must replace the
    // Running spinner in-place instead of leaving a spinning "正在压缩上下文" pill above it.
    let done = ContextCompactionSnapshot {
        id: "cmp-done-different-id".into(),
        started_at_ms: 1_700_000_060_000,
        status: ContextCompactionStatus::Completed,
        before_tokens: Some(177_000),
        after_tokens: Some(10_000),
        expected_ms: Some(8_000),
        reason: Some(ContextCompactionReason::Auto),
        summarized_messages: Some(12),
        error_message: None,
    };
    let done_id = stage.upsert_context_compaction_marker(
        404,
        ContextCompactionMarkerModel::from_snapshot(&done),
        "02:17",
    );
    assert_eq!(done_id, running_id);
    assert_eq!(stage.messages.len(), 1);
    match &stage.messages[0].content {
        MessageContent::ContextCompactionMarker(m) => {
            assert_eq!(m.status, ContextCompactionStatus::Completed);
            assert_eq!(m.compaction_id, "cmp-done-different-id");
            assert_eq!(m.summary_text(true), "上下文已压缩 · 17.7万 → 1万 个 token");
        }
        other => panic!("expected completed ContextCompactionMarker, got {other:?}"),
    }
}

#[test]
fn decode_persisted_local_chat_messages_filters_stale_running_compaction_markers() {
    let mut stage = ConversationStage::new();
    stage.set_chat(505, "Fabushi", "bot", "FA", 0x007CF7);

    let running_marker = ContextCompactionMarkerModel {
        compaction_id: "cmp-stale-run".into(),
        status: ContextCompactionStatus::Running,
        before_tokens: Some(177_000),
        after_tokens: None,
        reason: Some(ContextCompactionReason::Auto),
    };
    let completed_marker = ContextCompactionMarkerModel {
        compaction_id: "cmp-finished".into(),
        status: ContextCompactionStatus::Completed,
        before_tokens: Some(177_000),
        after_tokens: Some(10_000),
        reason: Some(ContextCompactionReason::Auto),
    };
    stage.upsert_context_compaction_marker(505, running_marker, "02:16");
    let running_msg = stage.messages[0].clone();
    stage.remove_context_compaction_marker(505, "cmp-stale-run");
    stage.upsert_context_compaction_marker(505, completed_marker, "02:17");
    let completed_msg = stage.messages[0].clone();

    let entries = vec![
        gpui_telegram_client::cache::PersistedLocalChatMessage {
            chat_id: 505,
            local_msg_id: running_msg.id,
            anchor_remote_msg_id: 100,
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
            payload_json: serde_json::to_string(&running_msg).unwrap(),
        },
        gpui_telegram_client::cache::PersistedLocalChatMessage {
            chat_id: 505,
            local_msg_id: completed_msg.id,
            anchor_remote_msg_id: 100,
            created_at_ms: 1_700_000_060_000,
            updated_at_ms: 1_700_000_060_000,
            payload_json: serde_json::to_string(&completed_msg).unwrap(),
        },
    ];

    let (decoded, anchors) =
        gpui_telegram_desktop::views::app_shell::shell_truth::decode_persisted_local_chat_messages(
            &entries,
        );
    assert_eq!(decoded.len(), 1);
    assert_eq!(anchors.len(), 1);
    match &decoded[0].content {
        MessageContent::ContextCompactionMarker(m) => {
            assert_eq!(m.status, ContextCompactionStatus::Completed);
            assert_eq!(m.compaction_id, "cmp-finished");
        }
        other => panic!("expected completed marker only, got {other:?}"),
    }
}

#[test]
fn stage_and_composer_omit_duplicate_thinking_capsule_and_agent_mode_strip() {
    let crate_dir = env!("CARGO_MANIFEST_DIR");
    let stage_src = std::fs::read_to_string(
        std::path::Path::new(crate_dir).join("src/views/conversation_stage.rs"),
    )
    .expect("read conversation_stage.rs");
    assert!(
        !stage_src.contains("render_activity_capsule("),
        "ConversationStage::render must not render duplicate bottom Thinking activity capsule"
    );

    let composer_src = std::fs::read_to_string(
        std::path::Path::new(crate_dir).join("src/views/canonical_composer.rs"),
    )
    .expect("read canonical_composer.rs");
    assert!(
        !composer_src.contains("fabushi-agent-mode-strip"),
        "CanonicalComposer must not render the Build/Plan/Explore mode strip above the input box"
    );
    assert!(
        !composer_src.contains("Tab / Shift+Tab 切换模式"),
        "CanonicalComposer must not render the Tab / Shift+Tab hint above the input box"
    );
}

