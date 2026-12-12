//! Unit & async tests for editorial feed Bot author identity, schema v5 -> v6 migration,
//! engagement counters (`like_count`, `reply_count`, `repost_count`, `is_bookmarked`, `is_reposted`),
//! rename/avatar propagation (`sync_author_bot_identity`), and backward-compatible serde.

use std::sync::Arc;

use async_trait::async_trait;
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::json;

use super::*;
use crate::storage::{CURRENT_SCHEMA_VERSION, FabushiStateDb};

struct AttributedMockDriver {
    author: FeedAuthorIdentity,
    reply_json: String,
}

#[async_trait]
impl FeedGenerationDriver for AttributedMockDriver {
    async fn gather_context(
        &self,
        _req: &FeedContextGatherRequest,
    ) -> Result<FeedExternalContext, FeedDriverError> {
        Ok(FeedExternalContext {
            preferred_language: Some("zh-CN".into()),
            active_entities: vec!["Rust".into()],
            active_tasks: vec!["Rust 异步唤醒链路功耗调优".into()],
            ..Default::default()
        })
    }

    async fn synthesize_post(
        &self,
        _system_prompt: &str,
        _user_prompt: &str,
    ) -> Result<String, FeedDriverError> {
        Ok(self.reply_json.clone())
    }

    fn author_identity(&self) -> Option<FeedAuthorIdentity> {
        Some(self.author.clone())
    }
}

fn open_feed_service() -> (tempfile::TempDir, Arc<FabushiStateDb>, Arc<FabushiFeedService>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("open db"));
    let svc = Arc::new(FabushiFeedService::new(Arc::clone(&db), None));
    (dir, db, svc)
}

#[test]
fn schema_v5_database_upgrades_to_v6_and_backfills_like_and_reply_counts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("legacy_v5.db");
    let now = 1_760_000_000_000i64;

    {
        let mut conn = Connection::open(&path).expect("open raw sqlite");
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("tx");
        tx.execute_batch(
            "CREATE TABLE harness_tasks (
                task_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                status TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                recovery_note TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE idempotency_receipts (
                caller_scope TEXT NOT NULL,
                request_id TEXT NOT NULL,
                status TEXT NOT NULL,
                response_json TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (caller_scope, request_id)
            );
            CREATE TABLE kv_state (
                key TEXT PRIMARY KEY,
                value_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE scheduled_jobs (
                job_id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                schedule_json TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                next_run_at_ms INTEGER,
                lease_owner TEXT,
                lease_until_ms INTEGER,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                misfire_policy_json TEXT NOT NULL DEFAULT '{\"kind\":\"run_once_on_wake\"}'
            );
            CREATE TABLE job_runs (
                run_id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL,
                status TEXT NOT NULL,
                started_at_ms INTEGER NOT NULL,
                finished_at_ms INTEGER,
                error TEXT,
                output_json TEXT,
                dry_run INTEGER NOT NULL DEFAULT 0,
                trigger_source TEXT NOT NULL DEFAULT 'schedule'
            );
            CREATE TABLE fabushi_app_submission_drafts (
                draft_id TEXT PRIMARY KEY,
                app_id TEXT NOT NULL,
                slug TEXT NOT NULL,
                distribution_kind TEXT NOT NULL,
                source_track TEXT NOT NULL,
                status TEXT NOT NULL,
                content_sha256 TEXT,
                payload_json TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );",
        )
        .expect("seed base v5 tables");
        crate::feed::schema::migrate_v4(&tx).expect("seed v4 feed");
        tx.execute(
            "INSERT INTO feed_posts (
                id, title, body, icon, category, why_shown,
                source_links_json, preview_cards_json,
                action_kind, action_label, action_prompt, deadline_at_ms,
                is_read, is_liked, manual_rank, author_name, trigger_kind,
                created_at_ms, updated_at_ms, deleted_at_ms
             ) VALUES (
                'fpost_legacy_1', 'Legacy Liked Post', 'Written before v6.', '💬', 'tech', 'Old item.',
                '[]', '[]', 'discuss', '讨论', NULL, NULL,
                1, 1, NULL, 'Fabushi', 'scheduled_morning',
                ?1, ?1, NULL
             )",
            params![now],
        )
        .expect("insert legacy post");
        tx.execute(
            "INSERT INTO feed_engagements (id, post_id, kind, note, created_at_ms)
             VALUES ('e1', 'fpost_legacy_1', 'discuss', NULL, ?1),
                    ('e2', 'fpost_legacy_1', 'act', NULL, ?1),
                    ('e3', 'fpost_legacy_1', 'like', NULL, ?1)",
            params![now],
        )
        .expect("insert legacy engagements");
        tx.pragma_update(None, "user_version", 5u32)
            .expect("set user_version=5");
        tx.commit().expect("commit v5");
    }

    let db = Arc::new(FabushiStateDb::open(&path).expect("upgrade v5 -> v10"));
    assert_eq!(db.schema_version().expect("version"), CURRENT_SCHEMA_VERSION);
    assert_eq!(CURRENT_SCHEMA_VERSION, 11);

    let svc = FabushiFeedService::new(db, None);
    let post = svc
        .get_post("fpost_legacy_1")
        .expect("get legacy")
        .expect("legacy post survives upgrade");
    assert!(post.is_liked);
    assert_eq!(post.like_count, 1, "liked legacy post should backfill like_count=1");
    assert_eq!(
        post.reply_count, 2,
        "discuss+act engagements should backfill reply_count=2"
    );
    assert!(!post.is_bookmarked);
    assert!(!post.is_reposted);
    assert_eq!(post.repost_count, 0);
    assert_eq!(post.author_bot_id, None);
    assert_eq!(post.author_name, "Fabushi");
    assert!(!post.dismissed);
    assert_eq!(post.signal_kind, FeedSignalKind::DigestBriefing);
    assert_eq!(post.severity, FeedSeverity::Normal);
}

#[tokio::test]
async fn generated_and_tool_created_posts_stamp_authoritative_bot_identity() {
    let (_dir, _db, svc) = open_feed_service();

    let bot_author = FeedAuthorIdentity {
        bot_id: Some(777_000),
        agent_id: Some("fabushi-ai-bot".into()),
        display_name: "法布施小助手".into(),
        handle: Some("@fabushi_ai_bot".into()),
        avatar_shape: Some("fox".into()),
        avatar_color: Some("cobalt".into()),
        avatar_url: Some("http://127.0.0.1:8080/evil.png".into()), // must be stripped by SSRF guard
    };

    svc.set_driver(Arc::new(AttributedMockDriver {
        author: bot_author.clone(),
        reply_json: json!({
            "title": "Rust 异步调优笔记",
            "body": "精简唤醒链路可显著降低桌面空闲功耗。",
            "icon": "⚡",
            "category": "rust",
            "why_shown": "契合你的系统工程主题。"
        })
        .to_string(),
    }));

    let generated = svc
        .generate_now(None, FeedTriggerKind::OnDemand)
        .await
        .expect("generate");
    let gen_post = match generated {
        FeedGenerationOutcome::Created { post } => post,
        other => panic!("expected Created, got {other:?}"),
    };
    assert_eq!(gen_post.author_bot_id, Some(777_000));
    assert_eq!(gen_post.author_agent_id.as_deref(), Some("fabushi-ai-bot"));
    assert_eq!(gen_post.author_name, "法布施小助手");
    assert_eq!(gen_post.author_handle.as_deref(), Some("fabushi_ai_bot"));
    assert_eq!(gen_post.author_avatar_shape.as_deref(), Some("fox"));
    assert_eq!(gen_post.author_avatar_color.as_deref(), Some("cobalt"));
    assert_eq!(gen_post.author_avatar_url, None, "loopback avatar_url must be rejected");

    // Host-authoritative tool creation: LLM args attempting to spoof author fields must be ignored.
    let research_bot = FeedAuthorIdentity {
        bot_id: Some(600_005),
        agent_id: Some("research-bot".into()),
        display_name: "研究雷达".into(),
        handle: Some("research_bot".into()),
        avatar_shape: Some("owl".into()),
        avatar_color: Some("teal".into()),
        avatar_url: Some("https://cdn.example.com/owl.png".into()),
    };
    let tool_val = execute_feed_tool_with_author(
        &svc,
        "fabushi_feed_create",
        &json!({
            "title": "GPU 渲染管线观察",
            "body": "整理了本周三条图形学更新。",
            "author_bot_id": 999999,
            "author_name": "Spoofed Bot"
        }),
        Some(&research_bot),
    )
    .await
    .expect("tool create");
    assert_eq!(tool_val["author_bot_id"], 600_005);
    assert_eq!(tool_val["author_name"], "研究雷达");
    assert_eq!(tool_val["author_handle"], "research_bot");
    assert_eq!(tool_val["author_avatar_shape"], "owl");
    assert_eq!(tool_val["author_avatar_color"], "teal");
    assert_eq!(tool_val["author_avatar_url"], "https://cdn.example.com/owl.png");

    // Filter by bot_id via fabushi_feed_list.
    let filtered = execute_feed_tool(&svc, "fabushi_feed_list", &json!({ "bot_id": 600_005 }))
        .await
        .expect("list filtered");
    assert_eq!(filtered["items"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["items"][0]["post"]["author_name"], "研究雷达");
}

#[test]
fn bookmark_repost_like_reply_counts_and_bot_identity_sync_work() {
    let (_dir, _db, svc) = open_feed_service();

    // Unattributed legacy automated post (bot_id = None, author_name = "Fabushi")
    let legacy_auto = svc
        .create_post(CreateFeedPostInput {
            title: "Legacy Official Briefing".into(),
            body: "Created before bot attribution.".into(),
            trigger_kind: Some(FeedTriggerKind::ScheduledMorning),
            ..Default::default()
        })
        .expect("create legacy auto");

    // Manual user-authored post (should NOT be claimed by official bot sync!)
    let user_post = svc
        .create_post(CreateFeedPostInput {
            title: "My Personal Note".into(),
            body: "Written manually by the user.".into(),
            trigger_kind: Some(FeedTriggerKind::UserCreated),
            ..Default::default()
        })
        .expect("create user post");

    // Explicit bot-authored post
    let bot_post = svc
        .create_post(CreateFeedPostInput {
            title: "Compiler Perf Check".into(),
            body: "Rust build times dropped 12%.".into(),
            category: Some("rust".into()),
            author_bot_id: Some(777_000),
            author_agent_id: Some("fabushi-ai-bot".into()),
            author_name: Some("Old Bot Name".into()),
            author_handle: Some("fabushi_ai_bot".into()),
            author_avatar_shape: Some("orb".into()),
            author_avatar_color: Some("indigo".into()),
            trigger_kind: Some(FeedTriggerKind::AgentCreated),
            ..Default::default()
        })
        .expect("create bot post");

    // Engagement counters: like / unlike, bookmark / unbookmark, repost / unrepost, discuss / act.
    let liked = svc.toggle_like(&bot_post.id).expect("like");
    assert!(liked.is_liked);
    assert_eq!(liked.like_count, 1);
    let unliked = svc.toggle_like(&bot_post.id).expect("unlike");
    assert!(!unliked.is_liked);
    assert_eq!(unliked.like_count, 0);

    let saved = svc.toggle_bookmark(&bot_post.id).expect("bookmark");
    assert!(saved.is_bookmarked);
    let unsaved = svc.toggle_bookmark(&bot_post.id).expect("unbookmark");
    assert!(!unsaved.is_bookmarked);

    let reposted = svc.toggle_repost(&bot_post.id).expect("repost");
    assert!(reposted.is_reposted);
    assert_eq!(reposted.repost_count, 1);
    let unreposted = svc.toggle_repost(&bot_post.id).expect("unrepost");
    assert!(!unreposted.is_reposted);
    assert_eq!(unreposted.repost_count, 0);

    let discussed = svc
        .record_discussion(&bot_post.id, Some("check cargo timings"))
        .expect("discuss");
    assert!(discussed.is_read);
    assert_eq!(discussed.reply_count, 1);
    let acted = svc.record_action(&bot_post.id, None).expect("act");
    assert_eq!(acted.reply_count, 2);

    // Sync renamed bot & updated avatar across persisted posts, claiming unattributed official posts
    // while leaving manual user-authored posts untouched.
    let mut rx = svc.subscribe_events();
    let renamed = FeedAuthorIdentity {
        bot_id: Some(777_000),
        agent_id: Some("fabushi-ai-bot".into()),
        display_name: "星澜助手".into(),
        handle: Some("xinglan_bot".into()),
        avatar_shape: Some("cat".into()),
        avatar_color: Some("rose".into()),
        avatar_url: Some("/api/v1/files/avatar_777000.png".into()),
    };
    let updated_count = svc
        .sync_author_bot_identity(&renamed, true)
        .expect("sync bot identity");
    assert_eq!(updated_count, 2);

    let ev = rx.try_recv().expect("expected PostsChanged event");
    assert!(matches!(ev, FeedEvent::PostsChanged { ref reason, .. } if reason == "bot_identity_synced"));

    let bot_after = svc.get_post(&bot_post.id).expect("get").expect("exists");
    assert_eq!(bot_after.author_name, "星澜助手");
    assert_eq!(bot_after.author_handle.as_deref(), Some("xinglan_bot"));
    assert_eq!(bot_after.author_avatar_shape.as_deref(), Some("cat"));
    assert_eq!(bot_after.author_avatar_color.as_deref(), Some("rose"));
    assert_eq!(
        bot_after.author_avatar_url.as_deref(),
        Some("/api/v1/files/avatar_777000.png")
    );

    let legacy_after = svc.get_post(&legacy_auto.id).expect("get").expect("exists");
    assert_eq!(legacy_after.author_bot_id, Some(777_000));
    assert_eq!(legacy_after.author_name, "星澜助手");
    assert_eq!(legacy_after.author_avatar_shape.as_deref(), Some("cat"));

    let user_after = svc.get_post(&user_post.id).expect("get").expect("exists");
    assert_eq!(user_after.author_bot_id, None, "user-created post must not be reassigned");
    assert_eq!(user_after.author_name, "Fabushi");

    // Re-running sync with identical identity is a zero-write idempotent no-op.
    assert_eq!(
        svc.sync_author_bot_identity(&renamed, true)
            .expect("idempotent sync"),
        0
    );
}

#[test]
fn legacy_feed_post_json_deserializes_with_safe_defaults() {
    let legacy_json = json!({
        "id": "fpost_old",
        "title": "Old Wire Payload",
        "body": "Missing all v6 fields.",
        "icon": "📰",
        "category": "general",
        "why_shown": "Legacy",
        "action_kind": "discuss",
        "action_label": "讨论",
        "is_read": false,
        "is_liked": false,
        "author_name": "Fabushi",
        "trigger_kind": "on_demand",
        "created_at_ms": 1_700_000_000_000i64,
        "updated_at_ms": 1_700_000_000_000i64
    });
    let parsed: FeedPost = serde_json::from_value(legacy_json).expect("deserialize legacy FeedPost");
    assert_eq!(parsed.author_bot_id, None);
    assert_eq!(parsed.author_agent_id, None);
    assert_eq!(parsed.author_handle, None);
    assert_eq!(parsed.author_avatar_shape, None);
    assert_eq!(parsed.author_avatar_color, None);
    assert_eq!(parsed.author_avatar_url, None);
    assert!(!parsed.is_bookmarked);
    assert!(!parsed.is_reposted);
    assert_eq!(parsed.like_count, 0);
    assert_eq!(parsed.reply_count, 0);
    assert_eq!(parsed.repost_count, 0);
}

#[test]
fn sync_author_bot_identity_does_not_hijack_other_bot_with_same_agent_id() {
    let (_dir, _db, svc) = open_feed_service();

    let bot_a_post = svc
        .create_post(CreateFeedPostInput {
            title: "Bot A Post".into(),
            body: "Owned by Bot A.".into(),
            author_bot_id: Some(600_001),
            author_agent_id: Some("shared-slug".into()),
            author_name: Some("Bot A Old".into()),
            author_handle: Some("bot_a".into()),
            trigger_kind: Some(FeedTriggerKind::AgentCreated),
            ..Default::default()
        })
        .expect("create bot A post");

    let bot_b_post = svc
        .create_post(CreateFeedPostInput {
            title: "Bot B Post".into(),
            body: "Owned by Bot B.".into(),
            author_bot_id: Some(600_002),
            author_agent_id: Some("shared-slug".into()),
            author_name: Some("Bot B Keep".into()),
            author_handle: Some("bot_b".into()),
            trigger_kind: Some(FeedTriggerKind::AgentCreated),
            ..Default::default()
        })
        .expect("create bot B post");

    let unattributed_slug_post = svc
        .create_post(CreateFeedPostInput {
            title: "Unattributed Slug Post".into(),
            body: "Only had agent_id set before bot_id existed.".into(),
            author_bot_id: None,
            author_agent_id: Some("shared-slug".into()),
            author_name: Some("Old Slug Name".into()),
            trigger_kind: Some(FeedTriggerKind::AgentCreated),
            ..Default::default()
        })
        .expect("create unattributed slug post");

    let synced = svc
        .sync_author_bot_identity(
            &FeedAuthorIdentity {
                bot_id: Some(600_001),
                agent_id: Some("shared-slug".into()),
                display_name: "Bot A Renamed".into(),
                handle: Some("bot_a_new".into()),
                avatar_shape: Some("cloud".into()),
                avatar_color: Some("cyan".into()),
                avatar_url: None,
            },
            false,
        )
        .expect("sync Bot A");
    assert_eq!(synced, 2, "must update Bot A + unattributed slug row only");

    let after_a = svc.get_post(&bot_a_post.id).expect("get A").expect("A");
    assert_eq!(after_a.author_bot_id, Some(600_001));
    assert_eq!(after_a.author_name, "Bot A Renamed");
    assert_eq!(after_a.author_handle.as_deref(), Some("bot_a_new"));

    let after_unattr = svc
        .get_post(&unattributed_slug_post.id)
        .expect("get unattr")
        .expect("unattr");
    assert_eq!(after_unattr.author_bot_id, Some(600_001));
    assert_eq!(after_unattr.author_name, "Bot A Renamed");

    let after_b = svc.get_post(&bot_b_post.id).expect("get B").expect("B");
    assert_eq!(
        after_b.author_bot_id,
        Some(600_002),
        "Bot B post must never be hijacked by Bot A"
    );
    assert_eq!(after_b.author_name, "Bot B Keep");
    assert_eq!(after_b.author_handle.as_deref(), Some("bot_b"));
}
