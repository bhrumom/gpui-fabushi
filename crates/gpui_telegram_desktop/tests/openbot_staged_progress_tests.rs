//! Regression test suite for OpenBot-aligned staged bot progress, live collapsible task
//! checklist cards (`任务 3/3`), `remap_message_id` trace/step persistence, and interactive
//! `追踪` (`TraceWaterfallDialog`) state & formatting.

use gpui_telegram_desktop::views::conversation_stage::ConversationStage;
use gpui_telegram_desktop::views::openbot::steps_and_trace::{
    format_compact_tokens, format_trace_cost_usd, format_trace_duration, format_turn_duration,
    AgentStepEntry, AgentStepKind, TraceSpanIcon, TraceSpanItem, TraceSpanKind,
    TraceWaterfallState,
};
use gpui_telegram_desktop::views::stage::cards::{
    AgentPlanCardModel, AgentPlanStepItem, AgentPlanStepStatus, MessageContent,
};

#[test]
fn openbot_duration_token_and_cost_formatters_match_cn_and_en() {
    assert_eq!(format_turn_duration(420, true), "420ms");
    assert_eq!(format_turn_duration(12_000, true), "12 秒");
    assert_eq!(format_turn_duration(334_000, true), "5 分 34 秒");
    assert_eq!(format_turn_duration(334_000, false), "5m 34s");
    assert_eq!(format_turn_duration(12_000, false), "12s");

    assert_eq!(format_trace_duration(0, true), "0秒");
    assert_eq!(format_trace_duration(27, true), "27ms");
    assert_eq!(format_trace_duration(5_900, true), "5.9秒");
    assert_eq!(format_trace_duration(112_000, true), "1分钟 52秒");
    assert_eq!(format_trace_duration(112_000, false), "1m 52s");

    assert_eq!(format_compact_tokens(38_000, true), "3.8万");
    assert_eq!(format_compact_tokens(636_000, true), "63.6万");
    assert_eq!(format_compact_tokens(38_000, false), "38.0k");
    assert_eq!(format_compact_tokens(1_250_000, false), "1.2M");

    assert_eq!(format_trace_cost_usd(0.16, true), "US$0.16");
    assert_eq!(format_trace_cost_usd(0.16, false), "$0.16");
    assert_eq!(format_trace_cost_usd(0.0, true), "—");
}

#[test]
fn agent_plan_card_upserts_in_place_preserves_collapse_and_is_local_only() {
    let mut stage = ConversationStage::new();
    stage.set_chat(77, "Fabushi", "bot", "FA", 0x007CF7);

    let initial_plan = AgentPlanCardModel {
        plan_id: "turn-1:plan".into(),
        title: Some("任务".into()),
        steps: vec![
            AgentPlanStepItem {
                id: "1".into(),
                text: "检查磁盘、运行内存及主要垃圾来源".into(),
                status: AgentPlanStepStatus::InProgress,
            },
            AgentPlanStepItem {
                id: "2".into(),
                text: "清理已确认的可再生缓存和临时文件".into(),
                status: AgentPlanStepStatus::Pending,
            },
            AgentPlanStepItem {
                id: "3".into(),
                text: "复核空间变化并说明运行内存状况".into(),
                status: AgentPlanStepStatus::Pending,
            },
        ],
        collapsed: false,
    };
    assert_eq!(initial_plan.progress_counts(), (0, 3));
    assert_eq!(initial_plan.summary_text(true), "任务 (0/3)");

    stage.upsert_agent_plan_card(77, 9001, 500, "Fabushi", "FA", 0x007CF7, "10:42", initial_plan);
    assert_eq!(stage.messages.len(), 1);
    assert!(stage.messages[0].is_local_only());

    // User collapses the task checklist card
    assert!(stage.toggle_plan_card(9001));
    match &stage.messages[0].content {
        MessageContent::AgentPlanCard(p) => assert!(p.collapsed),
        other => panic!("expected AgentPlanCard, got {other:?}"),
    }

    // Subsequent PlanUpdated updates counts in-place WITHOUT duplicating or losing collapse state
    let finished_plan = AgentPlanCardModel {
        plan_id: "turn-1:plan".into(),
        title: Some("任务".into()),
        steps: vec![
            AgentPlanStepItem {
                id: "1".into(),
                text: "检查磁盘、运行内存及主要垃圾来源".into(),
                status: AgentPlanStepStatus::Completed,
            },
            AgentPlanStepItem {
                id: "2".into(),
                text: "清理已确认的可再生缓存和临时文件".into(),
                status: AgentPlanStepStatus::Completed,
            },
            AgentPlanStepItem {
                id: "3".into(),
                text: "复核空间变化并说明运行内存状况".into(),
                status: AgentPlanStepStatus::Completed,
            },
        ],
        collapsed: false,
    };
    stage.upsert_agent_plan_card(77, 9001, 500, "Fabushi", "FA", 0x007CF7, "10:45", finished_plan);
    assert_eq!(stage.messages.len(), 1);
    match &stage.messages[0].content {
        MessageContent::AgentPlanCard(p) => {
            assert_eq!(p.progress_counts(), (3, 3));
            assert!(p.collapsed, "in-place plan update must preserve user's collapsed toggle");
        }
        other => panic!("expected AgentPlanCard, got {other:?}"),
    }
}

#[test]
fn staged_bubbles_and_trace_metadata_survive_remap_message_id_on_cloud_archive() {
    let mut stage = ConversationStage::new();
    stage.set_chat(88, "New agent", "bot", "NA", 0x7C3AED);

    // 1. Staged commentary bubble 1 streams and finalizes
    stage.upsert_streaming_bot_message(
        88,
        1001,
        501,
        "New agent",
        "NA",
        0x7C3AED,
        "10:42",
        "我先检查运行内存、磁盘空间和缓存占用。".into(),
    );
    // 2. Final answer bubble streams in a separate message
    stage.upsert_streaming_bot_message(
        88,
        1002,
        501,
        "New agent",
        "NA",
        0x7C3AED,
        "10:47",
        "已清理约 6.6 GB 旧缓存，磁盘可用空间从 6.3 GB 增至 13 GB。".into(),
    );
    assert_eq!(stage.messages.len(), 2);

    // 3. Attach steps and TraceWaterfall to local nonce 1002
    let steps = vec![
        AgentStepEntry {
            id: "s1".into(),
            kind: AgentStepKind::Thinking,
            label: "Preparing cache cleanup".into(),
            detail: None,
            failed: false,
            stderr: None,
            memory_op: None,
            previous_text: None,
            duration_ms: Some(5_900),
        },
        AgentStepEntry {
            id: "s2".into(),
            kind: AgentStepKind::Progress,
            label: "正在清理浏览器缓存".into(),
            detail: Some("/bin/zsh -lc \"python3 - <...\"".into()),
            failed: true,
            stderr: Some("Operation not permitted".into()),
            memory_op: None,
            previous_text: None,
            duration_ms: Some(112_000),
        },
    ];
    let trace = TraceWaterfallState {
        open: false,
        title: "追踪".into(),
        agent_name: "New agent".into(),
        spans: vec![
            TraceSpanItem {
                id: "sp1".into(),
                parent_id: None,
                depth: 0,
                kind: TraceSpanKind::Model,
                icon: TraceSpanIcon::Thinking,
                label: "Preparing cache cleanup".into(),
                detail: None,
                start_ms: 0,
                end_ms: 5_900,
                hue_band: 0,
                failed: false,
                tokens: None,
                cached_input: None,
                cost_usd: None,
                collapsed: false,
            },
            TraceSpanItem {
                id: "sp2".into(),
                parent_id: None,
                depth: 0,
                kind: TraceSpanKind::Tool,
                icon: TraceSpanIcon::Command,
                label: "/bin/zsh -lc \"python3 - <...\"".into(),
                detail: Some("Operation not permitted".into()),
                start_ms: 6_000,
                end_ms: 118_000,
                hue_band: 1,
                failed: true,
                tokens: None,
                cached_input: None,
                cost_usd: None,
                collapsed: false,
            },
        ],
        total_tokens: 38_000,
        cached_input_tokens: 636_000,
        total_cost_usd: 0.16,
        llm_calls: 18,
        tool_calls: 6,
        error_count: 1,
        total_duration_ms_override: Some(334_000),
        ..TraceWaterfallState::default()
    };

    stage.attach_steps_to_message(1002, steps);
    stage.attach_trace_to_message(1002, trace, 334_000);
    stage.expanded_steps_msg_ids.insert(1002);

    // 4. Cloud archive promotes local nonce 1002 -> authoritative server_id 555_888
    stage.remap_message_id(1002, 555_888);
    assert!(!stage.message_agent_steps.contains_key(&1002));
    assert!(!stage.message_turn_traces.contains_key(&1002));
    assert_eq!(stage.message_agent_steps.get(&555_888).map(Vec::len), Some(2));
    assert_eq!(stage.message_turn_durations_ms.get(&555_888), Some(&334_000));
    assert!(stage.expanded_steps_msg_ids.contains(&555_888));

    // 5. Open Trace modal using server_id and inspect metrics, slowest span, search, collapse & replay
    assert!(stage.open_turn_trace_modal(555_888));
    let modal = stage.active_trace_modal.as_mut().expect("trace modal must open");
    assert_eq!(modal.effective_llm_calls(), 18);
    assert_eq!(modal.effective_tool_calls(), 6);
    assert_eq!(modal.effective_error_count(), 1);
    assert_eq!(modal.slowest_span_id(), Some("sp2"));
    assert_eq!(modal.total_duration_ms(), 334_000);

    // Search filters spans accurately
    modal.search_query = "python3".into();
    assert_eq!(modal.filtered_spans().len(), 1);
    assert_eq!(modal.filtered_spans()[0].id, "sp2");

    // Collapsing root hides spans when search is empty, but search reveals matches
    modal.search_query.clear();
    modal.root_collapsed = true;
    assert!(modal.filtered_spans().is_empty());
    modal.search_query = "cleanup".into();
    assert_eq!(modal.filtered_spans().len(), 1);

    // Speed cycles through 1 -> 2 -> 5 -> 10 -> 1
    assert_eq!(modal.cycle_replay_speed(), "2");
    assert_eq!(modal.cycle_replay_speed(), "5");
    assert_eq!(modal.cycle_replay_speed(), "10");
    assert_eq!(modal.cycle_replay_speed(), "1");

    assert!(stage.close_turn_trace_modal());
    assert!(stage.active_trace_modal.is_none());
}

#[test]
fn active_sleep_and_waiting_bot_activity_labels() {
    let mut stage = ConversationStage::new();
    stage.lang_id = "zh-CN".to_string();
    stage.set_bot_activity("sleeping", None);
    assert_eq!(stage.format_bot_activity_label(), "后台等待自动唤醒…");

    stage.set_bot_activity("waiting", Some("后台监听中 · 运行测试".to_string()));
    assert_eq!(stage.format_bot_activity_label(), "后台监听中 · 运行测试");

    stage.lang_id = "en".to_string();
    stage.set_bot_activity("sleeping", None);
    assert_eq!(
        stage.format_bot_activity_label(),
        "Sleeping · waiting for wakeup…"
    );
}

#[test]
fn streaming_reply_never_truncates_on_commentary_done_switch_or_second_bubble() {
    let mut stage = ConversationStage::new();
    stage.set_chat(88, "x运营", "bot", "XY", 0x7C3AED);

    let commentary_partial =
        "可以，我可以在已登录的 X 账号 @sarvakosa 上真实发帖，并在发布后核验、回传链接。\n\n你也可以直接给我一段内容，我帮你整理后发";
    let commentary_final =
        "可以，我可以在已登录的 X 账号 @sarvakosa 上真实发帖，并在发布后核验、回传链接。\n\n你也可以直接给我一段内容，我帮你整理后发布。";

    // 1. Live CommentaryDelta streams in: canonical storage must ALREADY have the full received
    //    text (for copy & chat_histories), while transient drip overlay is strictly render-time.
    stage.upsert_streaming_bot_message(
        88,
        1001,
        501,
        "x运营",
        "XY",
        0x7C3AED,
        "21:58",
        commentary_partial.into(),
    );
    assert_eq!(
        stage.copy_message_text(1001).as_deref(),
        Some(commentary_partial)
    );
    assert!(
        stage
            .streaming_reveal_display_text(1001, commentary_partial)
            .is_some(),
        "actively streaming bubble should expose a transient drip slice before draining"
    );

    // 2. Final Commentary commits authoritative full text including trailing punctuation `。`.
    stage.finalize_streaming_bot_message(
        88,
        1001,
        501,
        "x运营",
        "XY",
        0x7C3AED,
        "21:58",
        commentary_final.into(),
    );
    assert_eq!(
        stage.copy_message_text(1001).as_deref(),
        Some(commentary_final)
    );
    assert_eq!(
        stage.streaming_reveal_display_text(1001, commentary_final),
        None,
        "finalized commentary bubble must render 100% verbatim with no LineReveal clip"
    );

    // 3. Final answer streams via TextDelta chunks, then Done calls set_bot_activity("idle")
    //    followed by finalize_streaming_bot_message with the last un-flushed tail `录状态。`.
    let reply_chunk_1 = "**我能执行真实发帖，但这次没能发出。**\n\n刚尝试打开 X 发帖页，访问被浏览器安全检查拦截。";
    let reply_chunk_2 = "**我能执行真实发帖，但这次没能发出。**\n\n刚尝试打开 X 发帖页，访问被浏览器安全检查拦截。需要先恢复正常的 X 浏览器访问，再确认登";
    let reply_final = "**我能执行真实发帖，但这次没能发出。**\n\n刚尝试打开 X 发帖页，访问被浏览器安全检查拦截。需要先恢复正常的 X 浏览器访问，再确认登录状态。";

    stage.upsert_streaming_bot_message(
        88,
        1002,
        501,
        "x运营",
        "XY",
        0x7C3AED,
        "21:59",
        reply_chunk_1.into(),
    );
    // Simulate stale pre-growth row measurement captured by prepaint on an earlier frame.
    stage.row_heights_probe.borrow_mut().insert(1002, 72.0);
    stage.row_height_cache.measured_heights.insert(1002, 72.0);

    stage.upsert_streaming_bot_message(
        88,
        1002,
        501,
        "x运营",
        "XY",
        0x7C3AED,
        "21:59",
        reply_chunk_2.into(),
    );
    assert!(
        !stage.row_heights_probe.borrow().contains_key(&1002),
        "updating streaming bubble text must invalidate stale row_heights_probe measurement"
    );

    // Exact HermesEvent::Done order: set_bot_activity("idle") then finalize_streaming_bot_message.
    stage.set_bot_activity("idle", None);
    stage.finalize_streaming_bot_message(
        88,
        1002,
        501,
        "x运营",
        "XY",
        0x7C3AED,
        "21:59",
        reply_final.into(),
    );
    assert_eq!(stage.copy_message_text(1002).as_deref(), Some(reply_final));
    assert_eq!(
        stage.streaming_reveal_display_text(1002, reply_final),
        None,
        "finalized Done reply must render 100% verbatim including final characters"
    );

    // 4. Single-shot finalized message (e.g. fast reply <80ms or chunk #2 of >4096-char answer)
    //    must also render 100% verbatim immediately, never truncated to 26.7%.
    let fast_reply = "已确认完成，所有状态均正常。";
    stage.finalize_streaming_bot_message(
        88,
        1003,
        501,
        "x运营",
        "XY",
        0x7C3AED,
        "22:00",
        fast_reply.into(),
    );
    assert_eq!(stage.copy_message_text(1003).as_deref(), Some(fast_reply));
    assert_eq!(stage.streaming_reveal_display_text(1003, fast_reply), None);

    // 5. Starting a second streaming bubble while a first bubble is still mid-drip must NEVER
    //    leave the first bubble permanently clipped, and switching away & back preserves full text.
    let bubble_a = "第一条正在流式输出的完整回复内容。";
    let bubble_b = "第二条开始流式输出的回复内容。";
    stage.upsert_streaming_bot_message(
        88,
        1004,
        501,
        "x运营",
        "XY",
        0x7C3AED,
        "22:01",
        bubble_a.into(),
    );
    assert!(stage.streaming_reveal_display_text(1004, bubble_a).is_some());

    stage.upsert_streaming_bot_message(
        88,
        1005,
        501,
        "x运营",
        "XY",
        0x7C3AED,
        "22:01",
        bubble_b.into(),
    );
    assert_eq!(
        stage.streaming_reveal_display_text(1004, bubble_a),
        None,
        "previous bubble must immediately show 100% full text once a newer bubble starts streaming"
    );
    assert_eq!(stage.copy_message_text(1004).as_deref(), Some(bubble_a));
    assert_eq!(stage.copy_message_text(1005).as_deref(), Some(bubble_b));

    // Switch to another chat mid-stream and switch back: canonical history must retain full text
    // and reveal overlay must be cleared.
    stage.set_chat(99, "其他会话", "bot", "QT", 0x007CF7);
    stage.set_chat(88, "x运营", "bot", "XY", 0x7C3AED);
    assert_eq!(stage.copy_message_text(1005).as_deref(), Some(bubble_b));
    assert_eq!(stage.streaming_reveal_display_text(1005, bubble_b), None);

    // 6. Advance reveal ticker to full drain: overlay clears cleanly once LineReveal catches up.
    let bubble_c = "流式滴灌完成后应自动显示完整消息内容。";
    stage.upsert_streaming_bot_message(
        88,
        1006,
        501,
        "x运营",
        "XY",
        0x7C3AED,
        "22:02",
        bubble_c.into(),
    );
    for _ in 0..30 {
        let _ = stage.advance_line_reveal(16.0);
    }
    assert_eq!(
        stage.streaming_reveal_display_text(1006, bubble_c),
        None,
        "once LineReveal drains all buffered bytes, full text must render verbatim"
    );
}

