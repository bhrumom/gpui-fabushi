use super::*;

fn mk_event(
    id: &str,
    kind: BotActivityKind,
    title: &str,
    detail: &str,
    status: BotActivityStatus,
    source_ref: Option<&str>,
    topic_id: Option<&str>,
    ts: i64,
) -> BotActivityRecord {
    BotActivityRecord {
        event_id: id.to_string(),
        bot_id: "bot_1".to_string(),
        kind,
        title: title.to_string(),
        detail: detail.to_string(),
        status,
        source_ref: source_ref.map(ToString::to_string),
        topic_id: topic_id.map(ToString::to_string),
        created_at_ms: ts,
    }
}

#[test]
fn clusters_legacy_flat_tool_bursts_into_summarized_topics() {
    // Exact scenario from user's screenshot: two separate tool bursts 10 minutes apart
    let base = 1_765_511_340_000i64; // 11:49
    let events = vec![
        mk_event(
            "act_4",
            BotActivityKind::Tool,
            "执行 tool_describe",
            "browser_navigate",
            BotActivityStatus::Completed,
            Some("tool_describe"),
            None,
            base + 10 * 60_000 + 2_000,
        ),
        mk_event(
            "act_3",
            BotActivityKind::Tool,
            "执行 tool_search",
            "Found 8 matching tool(s) for 'browser_na",
            BotActivityStatus::Completed,
            Some("tool_search"),
            None,
            base + 10 * 60_000,
        ),
        mk_event(
            "act_2",
            BotActivityKind::Tool,
            "运行 osascript",
            "osascript <<'APPLESCRIPT'",
            BotActivityStatus::Completed,
            Some("osascript"),
            None,
            base + 1_500,
        ),
        mk_event(
            "act_1",
            BotActivityKind::Tool,
            "执行 computer_window_state",
            "WeChat main window active",
            BotActivityStatus::Completed,
            Some("computer_window_state"),
            None,
            base,
        ),
    ];

    let topics = merge_explicit_and_legacy_topics("bot_1", Vec::new(), events, 20, true);
    assert_eq!(
        topics.len(),
        2,
        "two 10-min separated bursts must cluster into 2 topics"
    );

    // Newest topic first (11:59 browser lookup burst)
    assert!(topics[0].is_synthetic);
    assert_eq!(topics[0].topic.title, "网页浏览与操作任务");
    assert_eq!(topics[0].steps.len(), 2);
    assert_eq!(topics[0].steps[0].title, "检索可用工具");
    assert_eq!(topics[0].steps[1].title, "查看工具参数");
    assert!(topics[0].steps[0].created_at_ms <= topics[0].steps[1].created_at_ms);

    // Earlier topic second (11:49 desktop automation burst)
    assert_eq!(topics[1].topic.title, "桌面应用与窗口自动化");
    assert_eq!(topics[1].steps.len(), 2);
    assert_eq!(topics[1].steps[0].title, "获取桌面窗口状态");
    assert_eq!(topics[1].steps[1].title, "运行桌面自动化脚本");
}

#[test]
fn explicit_topics_preserve_chronological_steps_and_rank_with_legacy() {
    let explicit = vec![BotActivityTopicRecord {
        topic_id: "turn:1:9".to_string(),
        bot_id: "bot_1".to_string(),
        kind: BotActivityKind::Chat,
        title: "制作与验收《极乐世界》3D 游戏".to_string(),
        summary: "持续重做造像与环境。".to_string(),
        status: BotActivityStatus::Running,
        is_scheduled: false,
        source_ref: Some("turn:1:9".to_string()),
        created_at_ms: 10_000,
        updated_at_ms: 50_000,
    }];
    let events = vec![
        mk_event(
            "act_b",
            BotActivityKind::Tool,
            "整合 3D 场景",
            "已交付首章",
            BotActivityStatus::Completed,
            None,
            Some("turn:1:9"),
            30_000,
        ),
        mk_event(
            "act_a",
            BotActivityKind::Chat,
            "任务已发起",
            "",
            BotActivityStatus::Completed,
            None,
            Some("turn:1:9"),
            10_000,
        ),
        mk_event(
            "act_old",
            BotActivityKind::Routine,
            "每日简报",
            "已发送",
            BotActivityStatus::Completed,
            Some("routine:daily"),
            None,
            5_000,
        ),
    ];

    let threads = merge_explicit_and_legacy_topics("bot_1", explicit, events, 10, true);
    assert_eq!(threads.len(), 2);
    assert!(!threads[0].is_synthetic);
    assert_eq!(threads[0].topic.topic_id, "turn:1:9");
    assert_eq!(threads[0].steps.len(), 2);
    assert_eq!(threads[0].steps[0].event_id, "act_a");
    assert_eq!(threads[0].steps[1].event_id, "act_b");
    assert!(threads[1].is_synthetic);
    assert!(threads[1].topic.is_scheduled);
}

#[test]
fn derive_topic_title_strips_mentions_and_markdown() {
    assert_eq!(
        derive_topic_title_from_prompt(
            "@fabushi_bot 帮我检查微信公众号草稿箱！然后汇总一下",
            true
        ),
        "帮我检查微信公众号草稿箱"
    );
    assert_eq!(
        derive_topic_title_from_prompt("## **Audit Google Workspace privacy settings**", false),
        "Audit Google Workspace privacy settings"
    );
    assert_eq!(derive_topic_title_from_prompt("   \n  ", true), "助手任务");
}

#[test]
fn sqlite_topic_upsert_links_steps_and_supports_delete() {
    use std::sync::Arc;

    use crate::activity::{BotActivityStore, RecordBotActivityInput};
    use crate::storage::FabushiStateDb;

    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("topics.db")).expect("open"));
    let store = BotActivityStore::new(db);

    let created = store
        .upsert_topic(UpsertBotActivityTopicInput {
            topic_id: "turn:100:1".to_string(),
            bot_id: "bot_wx".to_string(),
            kind: BotActivityKind::Chat,
            title: "核对微信公众号草稿箱".to_string(),
            summary: "正在检索可用工具…".to_string(),
            status: BotActivityStatus::Running,
            is_scheduled: false,
            source_ref: Some("turn:100:1".to_string()),
            created_at_ms: Some(1_000),
            updated_at_ms: Some(1_000),
        })
        .expect("create topic");
    assert_eq!(created.status, BotActivityStatus::Running);

    store
        .record(RecordBotActivityInput {
            bot_id: "bot_wx".to_string(),
            kind: BotActivityKind::Chat,
            title: "任务已发起".to_string(),
            detail: String::new(),
            status: BotActivityStatus::Completed,
            source_ref: Some("turn:100:1".to_string()),
            topic_id: Some("turn:100:1".to_string()),
            created_at_ms: Some(1_000),
        })
        .expect("step 1");
    store
        .record(RecordBotActivityInput {
            bot_id: "bot_wx".to_string(),
            kind: BotActivityKind::Tool,
            title: "打开目标网页".to_string(),
            detail: "https://mp.weixin.qq.com".to_string(),
            status: BotActivityStatus::Completed,
            source_ref: Some("browser_navigate".to_string()),
            topic_id: Some("turn:100:1".to_string()),
            created_at_ms: Some(2_500),
        })
        .expect("step 2");

    // Update topic to Completed with final summary
    let updated = store
        .upsert_topic(UpsertBotActivityTopicInput {
            topic_id: "turn:100:1".to_string(),
            bot_id: "bot_wx".to_string(),
            kind: BotActivityKind::Chat,
            title: String::new(), // blank preserves existing title
            summary: "共找到 3 篇待发草稿并完成汇总。".to_string(),
            status: BotActivityStatus::Completed,
            is_scheduled: false,
            source_ref: None,
            created_at_ms: None,
            updated_at_ms: Some(4_000),
        })
        .expect("update topic");
    assert_eq!(updated.title, "核对微信公众号草稿箱");
    assert_eq!(updated.summary, "共找到 3 篇待发草稿并完成汇总。");
    assert_eq!(updated.status, BotActivityStatus::Completed);
    assert_eq!(updated.created_at_ms, 1_000);
    assert_eq!(updated.updated_at_ms, 4_000);

    // Also seed a legacy ungrouped event for another bot to verify isolation
    let legacy_ev = store
        .record(RecordBotActivityInput {
            bot_id: "bot_other".to_string(),
            kind: BotActivityKind::Tool,
            title: "执行 computer_window_state".to_string(),
            detail: "WeChat".to_string(),
            status: BotActivityStatus::Completed,
            source_ref: Some("computer_window_state".to_string()),
            topic_id: None,
            created_at_ms: Some(5_000),
        })
        .expect("legacy");

    let wx_topics = store
        .list_topics_for_bot("bot_wx", 20, true)
        .expect("list wx");
    assert_eq!(wx_topics.len(), 1);
    assert!(!wx_topics[0].is_synthetic);
    assert_eq!(wx_topics[0].steps.len(), 2);
    assert_eq!(wx_topics[0].steps[0].title, "任务已发起");
    assert_eq!(wx_topics[0].steps[1].title, "打开目标网页");

    let other_topics = store
        .list_topics_for_bot("bot_other", 20, true)
        .expect("list other");
    assert_eq!(other_topics.len(), 1);
    assert!(other_topics[0].is_synthetic);

    // Delete explicit topic and legacy event cleanly
    assert_eq!(
        store.delete_topic("bot_wx", "turn:100:1").expect("del topic"),
        3
    );
    assert!(
        store
            .list_topics_for_bot("bot_wx", 20, true)
            .expect("empty wx")
            .is_empty()
    );
    assert_eq!(
        store
            .delete_events_for_bot("bot_other", &[legacy_ev.event_id])
            .expect("del legacy"),
        1
    );
    assert!(
        store
            .list_topics_for_bot("bot_other", 20, true)
            .expect("empty other")
            .is_empty()
    );
}

#[test]
fn derive_topic_title_extracts_task_from_reactive_wakeup_prompt() {
    let prompt = "[REACTIVE_WAKEUP]\nwatch_id: watch_12\ntask: 等待《金刚经》开场动画渲染\nkind: browser\nreason: browser_condition_met\nelapsed: 88s\nresume_goal: 检查动画样片\nsummary: done\n";
    assert_eq!(
        derive_topic_title_from_prompt(prompt, true),
        "等待《金刚经》开场动画渲染"
    );

    let goal_only = "[REACTIVE_WAKEUP]\nwatch_id: watch_13\ntask:   \nresume_goal: Verify deployment finished!\n";
    assert_eq!(
        derive_topic_title_from_prompt(goal_only, false),
        "Verify deployment finished!"
    );

    let bare = "[REACTIVE_WAKEUP]\nwatch_id: watch_14\n";
    assert_eq!(derive_topic_title_from_prompt(bare, true), "后台任务跟进");
    assert_eq!(
        derive_topic_title_from_prompt(bare, false),
        "Background task follow-up"
    );
}

#[test]
fn humanize_tool_activity_title_handles_watch_tools_and_raw_tool_call() {
    assert_eq!(
        humanize_tool_activity_title("sleep_and_watch", Some("sleep_and_watch"), true),
        "进入后台监听"
    );
    assert_eq!(
        humanize_tool_activity_title("watch_cancel", Some("watch_cancel"), false),
        "Cancel background watch"
    );
    assert_eq!(
        humanize_tool_activity_title("已执行 tool_call", Some("tool_call"), true),
        "调用扩展工具"
    );
}

#[test]
fn boot_recovery_and_live_reconciliation_heal_stale_running_topics_and_preserve_timestamps() {
    use std::collections::HashSet;
    use std::sync::Arc;

    use crate::activity::{BotActivityStore, RecordBotActivityInput};
    use crate::storage::FabushiStateDb;

    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("recover.db")).expect("open"));
    let store = BotActivityStore::new(db);

    // Seed exact scenarios from screenshot:
    // 1. Stale sleeping [REACTIVE_WAKEUP] topic
    store
        .upsert_topic(UpsertBotActivityTopicInput {
            topic_id: "turn:99:1".to_string(),
            bot_id: "bot_wx".to_string(),
            kind: BotActivityKind::Chat,
            title: "[REACTIVE_WAKEUP]".to_string(),
            summary: "后台监听中 · 等待《金刚经》开场动画渲染".to_string(),
            status: BotActivityStatus::Running,
            is_scheduled: false,
            source_ref: Some("turn:99:1".to_string()),
            created_at_ms: Some(10_000),
            updated_at_ms: Some(15_000),
        })
        .expect("seed topic 1");

    // 2. Stale sleeping user-titled topic
    store
        .upsert_topic(UpsertBotActivityTopicInput {
            topic_id: "turn:99:2".to_string(),
            bot_id: "bot_wx".to_string(),
            kind: BotActivityKind::Chat,
            title: "为什么是以《金刚经》为精神原点".to_string(),
            summary: "后台监听中 · 等待《金刚经》原文改编动画样片".to_string(),
            status: BotActivityStatus::Running,
            is_scheduled: false,
            source_ref: Some("turn:99:2".to_string()),
            created_at_ms: Some(20_000),
            updated_at_ms: Some(25_000),
        })
        .expect("seed topic 2");

    // 3. Stale interrupted [REACTIVE_WAKEUP] tool_call topic
    store
        .upsert_topic(UpsertBotActivityTopicInput {
            topic_id: "turn:99:3".to_string(),
            bot_id: "bot_wx".to_string(),
            kind: BotActivityKind::Chat,
            title: "[REACTIVE_WAKEUP]".to_string(),
            summary: "已执行 tool_call · URL: https://gemini.google.com/app/5abc".to_string(),
            status: BotActivityStatus::Running,
            is_scheduled: false,
            source_ref: Some("turn:99:3".to_string()),
            created_at_ms: Some(30_000),
            updated_at_ms: Some(35_000),
        })
        .expect("seed topic 3");

    // 4. Stale in-memory turn approval (paused) vs durable workflow checkpoint (paused)
    store
        .upsert_topic(UpsertBotActivityTopicInput {
            topic_id: "turn:99:4".to_string(),
            bot_id: "bot_wx".to_string(),
            kind: BotActivityKind::Checkpoint,
            title: "需要确认的旧对话".to_string(),
            summary: "等待审批".to_string(),
            status: BotActivityStatus::Paused,
            is_scheduled: false,
            source_ref: Some("turn:99:4".to_string()),
            created_at_ms: Some(40_000),
            updated_at_ms: Some(45_000),
        })
        .expect("seed stale turn paused");
    store
        .upsert_topic(UpsertBotActivityTopicInput {
            topic_id: "wfrun:durable_1".to_string(),
            bot_id: "bot_wx".to_string(),
            kind: BotActivityKind::Checkpoint,
            title: "定时巡检工作流".to_string(),
            summary: "等待人工接管登录".to_string(),
            status: BotActivityStatus::Paused,
            is_scheduled: true,
            source_ref: Some("wf_1".to_string()),
            created_at_ms: Some(50_000),
            updated_at_ms: Some(55_000),
        })
        .expect("seed durable wf paused");

    // 5. Dangling running step event
    store
        .record(RecordBotActivityInput {
            bot_id: "bot_wx".to_string(),
            kind: BotActivityKind::Tool,
            title: "打开目标网页".to_string(),
            detail: "https://gemini.google.com".to_string(),
            status: BotActivityStatus::Running,
            source_ref: Some("browser_navigate".to_string()),
            topic_id: Some("turn:99:3".to_string()),
            created_at_ms: Some(34_000),
        })
        .expect("seed running step");

    let recovered = store.recover_stale_on_boot().expect("recover on boot");
    assert!(recovered >= 5, "expected >=5 recovered rows, got {recovered}");

    let topics = store
        .list_topics_for_bot("bot_wx", 20, true)
        .expect("list recovered");
    let by_id: HashMap<&str, &BotActivityTopicThread> = topics
        .iter()
        .map(|t| (t.topic.topic_id.as_str(), t))
        .collect();

    let t1 = by_id["turn:99:1"];
    assert_eq!(t1.topic.status, BotActivityStatus::Completed);
    assert_eq!(t1.topic.title, "等待《金刚经》开场动画渲染");
    assert_eq!(t1.topic.summary, "等待《金刚经》开场动画渲染");
    assert_eq!(t1.topic.updated_at_ms, 15_000);

    let t2 = by_id["turn:99:2"];
    assert_eq!(t2.topic.status, BotActivityStatus::Completed);
    assert_eq!(t2.topic.title, "为什么是以《金刚经》为精神原点");
    assert_eq!(t2.topic.summary, "等待《金刚经》原文改编动画样片");
    assert_eq!(t2.topic.updated_at_ms, 25_000);

    let t3 = by_id["turn:99:3"];
    assert_eq!(t3.topic.status, BotActivityStatus::Completed);
    assert_eq!(t3.topic.title, "网页任务跟进 · gemini.google.com");
    assert_eq!(
        t3.topic.summary,
        "已执行工具 · URL: https://gemini.google.com/app/5abc"
    );
    assert_eq!(t3.steps[0].status, BotActivityStatus::Completed);

    // Stale turn paused recovered; durable workflow checkpoint preserved
    assert_eq!(by_id["turn:99:4"].topic.status, BotActivityStatus::Completed);
    assert_eq!(by_id["wfrun:durable_1"].topic.status, BotActivityStatus::Paused);

    // Live runtime reconciliation keeps live_topic_ids running and settles orphaned ones
    store
        .upsert_topic(UpsertBotActivityTopicInput {
            topic_id: "turn:99:live".to_string(),
            bot_id: "bot_wx".to_string(),
            kind: BotActivityKind::Chat,
            title: "正在进行的任务".to_string(),
            summary: "后台监听中 · 渲染中".to_string(),
            status: BotActivityStatus::Running,
            is_scheduled: false,
            source_ref: None,
            created_at_ms: Some(60_000),
            updated_at_ms: Some(65_000),
        })
        .expect("seed live");
    store
        .upsert_topic(UpsertBotActivityTopicInput {
            topic_id: "turn:99:orphan".to_string(),
            bot_id: "bot_wx".to_string(),
            kind: BotActivityKind::Chat,
            title: "孤立的旧监听".to_string(),
            summary: "后台监听中 · 已超时".to_string(),
            status: BotActivityStatus::Running,
            is_scheduled: false,
            source_ref: None,
            created_at_ms: Some(70_000),
            updated_at_ms: Some(75_000),
        })
        .expect("seed orphan");

    let mut live_ids = HashSet::new();
    live_ids.insert("turn:99:live".to_string());
    let reconciled = store
        .reconcile_bot_running_topics("bot_wx", &live_ids)
        .expect("reconcile");
    assert_eq!(reconciled, 1);

    let after = store
        .list_topics_for_bot("bot_wx", 20, true)
        .expect("list after reconcile");
    let after_map: HashMap<&str, &BotActivityTopicThread> = after
        .iter()
        .map(|t| (t.topic.topic_id.as_str(), t))
        .collect();
    assert_eq!(after_map["turn:99:live"].topic.status, BotActivityStatus::Running);
    assert_eq!(
        after_map["turn:99:orphan"].topic.status,
        BotActivityStatus::Completed
    );
    assert_eq!(after_map["turn:99:orphan"].topic.summary, "已超时");

    // finalize_topic_if_active updates active topic and never clobbers already-settled topic
    assert!(
        store
            .finalize_topic_if_active(
                "bot_wx",
                "turn:99:live",
                BotActivityStatus::Failed,
                Some("渲染进程退出"),
                80_000,
            )
            .expect("finalize live")
    );
    assert!(
        !store
            .finalize_topic_if_active(
                "bot_wx",
                "turn:99:live",
                BotActivityStatus::Completed,
                Some("should not overwrite failed"),
                90_000,
            )
            .expect("no clobber")
    );
    let final_list = store
        .list_topics_for_bot("bot_wx", 20, true)
        .expect("list final");
    let live_final = final_list
        .iter()
        .find(|t| t.topic.topic_id == "turn:99:live")
        .expect("find live");
    assert_eq!(live_final.topic.status, BotActivityStatus::Failed);
    assert_eq!(live_final.topic.summary, "渲染进程退出");
}

