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
