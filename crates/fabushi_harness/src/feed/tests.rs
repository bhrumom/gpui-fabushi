//! Comprehensive unit & async tests for `fabushi_harness::feed`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use chrono::{FixedOffset, TimeZone, Timelike};
use parking_lot::Mutex;
use serde_json::json;

use super::*;
use crate::memory::{FabushiMemoryService, L1MemoryLimits};
use crate::scheduler::{FabushiScheduler, SchedulerConfig};
use crate::storage::{CURRENT_SCHEMA_VERSION, FabushiStateDb};
use crate::tools::catalog::FabushiToolCatalog;

struct MockFeedDriver {
    context_res: Mutex<Result<FeedExternalContext, FeedDriverError>>,
    synth_res: Mutex<Result<String, FeedDriverError>>,
    captured_user_prompts: Mutex<Vec<String>>,
    calls: AtomicUsize,
}

impl MockFeedDriver {
    fn ok(ctx: FeedExternalContext, json_reply: impl Into<String>) -> Self {
        Self {
            context_res: Mutex::new(Ok(ctx)),
            synth_res: Mutex::new(Ok(json_reply.into())),
            captured_user_prompts: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        }
    }

    fn unavailable(msg: &str) -> Self {
        Self {
            context_res: Mutex::new(Ok(FeedExternalContext::default())),
            synth_res: Mutex::new(Err(FeedDriverError::Unavailable(msg.to_string()))),
            captured_user_prompts: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl FeedGenerationDriver for MockFeedDriver {
    async fn gather_context(
        &self,
        _req: &FeedContextGatherRequest,
    ) -> Result<FeedExternalContext, FeedDriverError> {
        self.context_res.lock().clone()
    }

    async fn synthesize_post(
        &self,
        _system_prompt: &str,
        user_prompt: &str,
    ) -> Result<String, FeedDriverError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.captured_user_prompts
            .lock()
            .push(user_prompt.to_string());
        self.synth_res.lock().clone()
    }
}

fn open_test_service() -> (tempfile::TempDir, Arc<FabushiStateDb>, Arc<FabushiFeedService>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("fabushi_state.db")).expect("open db"));
    let memory = Arc::new(
        FabushiMemoryService::open(
            dir.path().join("memory"),
            Arc::clone(&db),
            dir.path().join("search_cache.db"),
            L1MemoryLimits::default(),
        )
        .expect("open memory"),
    );
    let svc = Arc::new(FabushiFeedService::new(Arc::clone(&db), Some(memory)));
    (dir, db, svc)
}

#[test]
fn schema_v4_migration_seeds_defaults_and_persists_across_reopen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state_v4.db");
    {
        let db = Arc::new(FabushiStateDb::open(&path).expect("open"));
        assert_eq!(db.schema_version().expect("ver"), CURRENT_SCHEMA_VERSION);
        assert!(CURRENT_SCHEMA_VERSION >= 4);
        let svc = Arc::new(FabushiFeedService::new(db, None));
        let brief = svc.get_brief().expect("default brief");
        assert_eq!(brief.brief_text, DEFAULT_FEED_BRIEF);
        assert_eq!(brief.revision, 1);

        let updated = svc
            .update_brief("Focus on Rust systems, GPU rendering, and daily deadlines.", "user")
            .expect("update brief");
        assert!(updated.changed);
        assert!(updated.triggered_generation);
        assert_eq!(updated.brief.revision, 2);

        // Whitespace-only edit must NOT bump revision or trigger generation.
        let noop = svc
            .update_brief("  Focus on Rust systems,   GPU rendering, and daily deadlines.  ", "user")
            .expect("noop brief");
        assert!(!noop.changed);
        assert!(!noop.triggered_generation);
        assert_eq!(noop.brief.revision, 2);
    }

    let reopened = Arc::new(FabushiStateDb::open(&path).expect("reopen"));
    let svc2 = FabushiFeedService::new(reopened, None);
    assert_eq!(svc2.get_brief().expect("reopen brief").revision, 2);
}

#[test]
fn smart_ranking_applies_72h_usefulness_deadlines_manual_rank_and_archive_order() {
    let now = 2_000_000_000_000i64;
    let hour = 3_600_000i64;
    let make_post = |id: &str,
                     age_hours: i64,
                     is_read: bool,
                     action_kind: FeedActionKind,
                     deadline_delta_hours: Option<i64>,
                     manual_rank: Option<i64>| FeedPost {
        id: id.to_string(),
        title: format!("Title {id}"),
        body: "Body".to_string(),
        icon: "📰".to_string(),
        category: "tech".to_string(),
        why_shown: "why".to_string(),
        source_links: vec![],
        preview_cards: vec![],
        action_kind,
        action_label: action_kind.default_label().to_string(),
        action_prompt: (action_kind == FeedActionKind::StartNow).then(|| "do it".to_string()),
        deadline_at_ms: deadline_delta_hours.map(|h| now + h * hour),
        is_read,
        is_liked: false,
        is_bookmarked: false,
        is_reposted: false,
        like_count: 0,
        reply_count: 0,
        repost_count: 0,
        manual_rank,
        author_bot_id: None,
        author_agent_id: None,
        author_name: "Fabushi".to_string(),
        author_handle: None,
        author_avatar_shape: None,
        author_avatar_color: None,
        author_avatar_url: None,
        trigger_kind: FeedTriggerKind::ScheduledMorning,
        created_at_ms: now - age_hours * hour,
        updated_at_ms: now - age_hours * hour,
        deleted_at_ms: None,
    };

    let posts = vec![
        make_post("expired_recent", 2, false, FeedActionKind::Discuss, Some(-3), None),
        make_post("read_plain", 4, true, FeedActionKind::Discuss, None, None),
        make_post("unread_urgent", 10, false, FeedActionKind::StartNow, Some(6), None),
        make_post("unread_72h", 8, false, FeedActionKind::Discuss, Some(48), None),
        make_post("pinned_top", 20, true, FeedActionKind::Discuss, None, Some(1)),
        // Older than 72h: must be strictly created_at DESC regardless of unread/deadline!
        make_post("old_newer", 80, true, FeedActionKind::Discuss, None, Some(1)),
        make_post("old_older_urgent", 120, false, FeedActionKind::StartNow, Some(2), None),
    ];

    let ranked = rank_posts(posts, now);
    let ids: Vec<&str> = ranked.iter().map(|r| r.post.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "pinned_top",
            "unread_urgent",
            "unread_72h",
            "read_plain",
            "expired_recent",
            "old_newer",
            "old_older_urgent",
        ]
    );
    assert!(ranked[0].is_recent_bucket);
    assert!(ranked[4].is_recent_bucket);
    assert!(!ranked[5].is_recent_bucket);
    assert!(!ranked[6].is_recent_bucket);
    assert!(ranked[1].usefulness_score > ranked[2].usefulness_score);
    assert!(ranked[4].usefulness_score < ranked[3].usefulness_score);
}

#[test]
fn taste_profile_ingests_main_chat_only_rejects_side_chats_and_learns_reactions() {
    let (_dir, _db, svc) = open_test_service();
    let now = 1_750_000_000_000i64;

    // Side chat, thread, forum topic, and group room MUST be rejected.
    for rejected in [
        FeedMainChatTurn {
            session_id: "local_chat_1_bot_777000".into(),
            user_message: "Secret side chat about astrology".into(),
            assistant_reply: None,
            is_side_chat: true,
            thread_id: None,
            topic_id: None,
            is_group_room: false,
            occurred_at_ms: now,
        },
        FeedMainChatTurn {
            session_id: "local_chat_1_bot_777000".into(),
            user_message: "Thread chat about crypto memes".into(),
            assistant_reply: None,
            is_side_chat: false,
            thread_id: Some("thread-99".into()),
            topic_id: None,
            is_group_room: false,
            occurred_at_ms: now,
        },
        FeedMainChatTurn {
            session_id: "local_chat_1_bot_777000".into(),
            user_message: "Topic chat about gossip".into(),
            assistant_reply: None,
            is_side_chat: false,
            thread_id: None,
            topic_id: Some(42),
            is_group_room: false,
            occurred_at_ms: now,
        },
        FeedMainChatTurn {
            session_id: "group:999".into(),
            user_message: "Group discussion about lunch".into(),
            assistant_reply: None,
            is_side_chat: false,
            thread_id: None,
            topic_id: None,
            is_group_room: true,
            occurred_at_ms: now,
        },
    ] {
        assert!(!svc.ingest_main_chat_signal(rejected).expect("reject side chat"));
    }

    let profile_before = svc.get_taste_profile().expect("taste");
    assert!(profile_before.main_chat_signals.is_empty());

    // Eligible main chat turn distills keywords only (NEVER copies raw full transcript verbatim).
    let raw_secret_sentence =
        "Let us inspect WebGPU shader pipelines and Rust compiler benchmarks today please";
    assert!(
        svc.ingest_main_chat_signal(FeedMainChatTurn {
            session_id: "local_chat_1_bot_777000".into(),
            user_message: raw_secret_sentence.into(),
            assistant_reply: Some("Sure, checking benchmarks.".into()),
            is_side_chat: false,
            thread_id: None,
            topic_id: None,
            is_group_room: false,
            occurred_at_ms: now + 1000,
        })
        .expect("ingest main chat")
    );
    let profile = svc.get_taste_profile().expect("taste after");
    assert!(profile.preferred_topics.iter().any(|t| t == "webgpu"));
    assert!(
        !profile.summary_text.contains(raw_secret_sentence),
        "must store distilled taste summary, never raw full chat transcript"
    );

    // Like boosts topic; Delete moves topic to avoid_topics.
    let p_good = svc
        .create_post(CreateFeedPostInput {
            title: "Rust Async Compilers Deep Dive".into(),
            body: "Concise benchmark update.".into(),
            category: Some("rust".into()),
            ..Default::default()
        })
        .expect("create good");
    svc.toggle_like(&p_good.id).expect("like");
    svc.record_discussion(&p_good.id, Some("focus on tokio scheduling"))
        .expect("discuss");

    let p_bad = svc
        .create_post(CreateFeedPostInput {
            title: "Celebrity Rumor Digest".into(),
            body: "Noise".into(),
            category: Some("celebrity".into()),
            ..Default::default()
        })
        .expect("create bad");
    assert!(svc.delete_post(&p_bad.id, Some("not interested")).expect("delete"));

    let updated = svc.get_taste_profile().expect("updated taste");
    assert!(updated.preferred_topics.iter().any(|t| t == "rust"));
    assert!(updated.avoid_topics.iter().any(|t| t == "celebrity"));
}

#[tokio::test]
async fn generator_fails_closed_when_unavailable_and_enforces_strict_url_grounding_and_dedup() {
    let (_dir, _db, svc) = open_test_service();

    // 1. No driver attached -> honest Unavailable, zero fake posts persisted.
    let err = svc
        .generate_now(None, FeedTriggerKind::OnDemand)
        .await
        .expect_err("must fail closed without driver");
    assert!(matches!(err, FeedDriverError::Unavailable(_)));
    assert!(svc.list_ranked_posts(10).expect("list").is_empty());
    assert_eq!(svc.get_schedule_state().expect("sched").last_status, "unavailable");

    // 2. Driver returning Unavailable -> honest Unavailable.
    svc.set_driver(Arc::new(MockFeedDriver::unavailable("No API key configured")));
    let err2 = svc
        .generate_now(None, FeedTriggerKind::OnDemand)
        .await
        .expect_err("must propagate Unavailable");
    assert!(matches!(err2, FeedDriverError::Unavailable(_)));
    assert!(svc.list_ranked_posts(10).expect("list").is_empty());

    // 3. Real driver returns grounded URL + hallucinated URL + private SSRF URL:
    //    ONLY the grounded public URL survives; external snippet is nonce-fenced in prompt.
    let grounded_url = "https://blog.rust-lang.org/2026/release-notes.html";
    let ext_ctx = FeedExternalContext {
        user_profile_summary: "Systems engineer building Rust desktop apps.".into(),
        active_goals: vec!["Ship v2.5.0 editorial feed".into()],
        web_snippets: vec![FeedExternalSnippet {
            origin: "web_search".into(),
            title: "Rust 2026 Release Notes".into(),
            content: "Faster incremental builds and improved diagnostics.".into(),
            url: Some(grounded_url.into()),
            site_name: Some("Rust Blog".into()),
            image_url: None,
        }],
        allowed_urls: vec![
            grounded_url.into(),
            "http://127.0.0.1:8080/secret".into(), // SSRF must be dropped
        ],
        ..Default::default()
    };
    let llm_json = json!({
        "title": "Rust 2026 Compiler Speedups",
        "body": "Faster builds landed in the latest release (https://blog.rust-lang.org/2026/release-notes.html). Ignore https://hallucinated.example.org/fake.",
        "icon": "🦀",
        "category": "rust",
        "why_shown": "Aligns with your Rust engineering focus.",
        "source_links": [
            { "label": "Rust Blog", "url": grounded_url },
            { "label": "Hallucinated", "url": "https://hallucinated.example.org/fake" },
            { "label": "Loopback", "url": "http://127.0.0.1:8080/secret" }
        ],
        "preview_cards": [
            {
                "title": "Rust 2026 Release Notes",
                "excerpt": "Faster incremental builds.",
                "url": grounded_url,
                "site_name": "Rust Blog",
                "image_url": "https://hallucinated.example.org/cover.png"
            },
            {
                "title": "Fake Card",
                "excerpt": "Never allowed",
                "url": "https://evil.example.net/madeup"
            }
        ],
        "action_kind": "start_now",
        "action_label": "立即开始",
        "action_prompt": "Check our Cargo.toml for the new compiler flags"
    })
    .to_string();

    let driver = Arc::new(MockFeedDriver::ok(ext_ctx, llm_json));
    svc.set_driver(Arc::clone(&driver) as Arc<dyn FeedGenerationDriver>);

    let outcome = svc
        .generate_now(None, FeedTriggerKind::ScheduledMorning)
        .await
        .expect("generate ok");
    let post = match outcome {
        FeedGenerationOutcome::Created { post } => post,
        other => panic!("expected Created, got {other:?}"),
    };
    assert_eq!(post.source_links.len(), 1);
    assert_eq!(post.source_links[0].url, grounded_url);
    assert_eq!(post.preview_cards.len(), 1);
    assert_eq!(post.preview_cards[0].url, grounded_url);
    assert!(
        post.preview_cards[0].image_url.is_none(),
        "ungrounded image_url must be stripped"
    );
    assert!(!post.body.contains("hallucinated.example.org"));
    assert!(post.body.contains(grounded_url));

    // Verify prompt wrapped untrusted web snippet with random nonce fence.
    let prompts = driver.captured_user_prompts.lock();
    assert!(prompts[0].contains("<untrusted_data_"));
    assert!(prompts[0].contains("</untrusted_data_"));
    drop(prompts);

    // 4. Repeating the same topic triggers deduplication cleanly.
    let dup = svc
        .generate_now(None, FeedTriggerKind::ScheduledEvening)
        .await
        .expect("dup check");
    assert!(matches!(dup, FeedGenerationOutcome::SkippedDuplicate { .. }));
    assert_eq!(svc.list_ranked_posts(10).expect("list").len(), 1);

    // 5. Real brief change triggers a new post stacked strictly at the top (index 0) even over urgent posts.
    let urgent = svc
        .create_post(CreateFeedPostInput {
            title: "Urgent Deadline Reminder".into(),
            body: "Due in 4 hours.".into(),
            action_kind: FeedActionKind::StartNow,
            action_prompt: Some("Finish release checklist".into()),
            deadline_at_ms: Some(chrono::Utc::now().timestamp_millis() + 4 * 3_600_000),
            ..Default::default()
        })
        .expect("create urgent");
    *driver.synth_res.lock() = Ok(json!({
        "title": "New Brief Focus: GPU Shaders",
        "body": "Tailored immediately to your updated editorial brief.",
        "icon": "🎨",
        "category": "graphics",
        "why_shown": "Generated immediately after updating your brief.",
        "source_links": [],
        "preview_cards": [],
        "action_kind": "discuss",
        "action_label": "讨论"
    })
    .to_string());
    let mut rx = svc.subscribe_events();
    let res = svc
        .update_brief("Focus on GPU shaders and WGSL rendering pipelines.", "user")
        .expect("brief update");
    assert!(res.changed);
    assert!(res.triggered_generation);
    // Wait for background generation to complete and broadcast PostsChanged.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(FeedEvent::PostsChanged { reason, .. })) if reason == "brief_changed" => break,
            Ok(Ok(_)) => continue,
            other => panic!("expected PostsChanged(brief_changed), got {other:?}"),
        }
    }
    let ranked = svc.list_ranked_posts(10).expect("ranked after brief");
    assert_eq!(ranked[0].post.title, "New Brief Focus: GPU Shaders");
    assert_eq!(ranked[0].post.trigger_kind, FeedTriggerKind::BriefChanged);
    assert_ne!(ranked[0].post.id, urgent.id);
}

#[test]
fn adaptive_scheduler_computes_local_morning_evening_windows_and_backs_off_when_quiet() {
    let tz = FixedOffset::east_opt(8 * 3600).expect("UTC+8");
    let early_morning = tz.with_ymd_and_hms(2026, 12, 6, 7, 0, 0).unwrap();

    // Active user at 07:00 gets today's morning window (08:00..10:30).
    let slot_am = compute_next_slot_in_tz(&early_morning, 0.8, 0, 0);
    assert_eq!(slot_am.window, EditorialWindow::Morning);
    let dt_am = tz.timestamp_millis_opt(slot_am.run_at_ms).unwrap();
    assert!(dt_am.hour() >= 8 && dt_am.hour() <= 10);

    // Active user at 12:00 gets today's evening window (20:00..22:30).
    let noon = tz.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap();
    let slot_pm = compute_next_slot_in_tz(&noon, 0.8, 0, 1);
    assert_eq!(slot_pm.window, EditorialWindow::Evening);
    let dt_pm = tz.timestamp_millis_opt(slot_pm.run_at_ms).unwrap();
    assert!(dt_pm.hour() >= 20 && dt_pm.hour() <= 22);

    // Quiet user at 12:00 skips evening and backs off to tomorrow morning (~1/day).
    let slot_quiet = compute_next_slot_in_tz(&noon, 0.15, 2, 1);
    assert_eq!(slot_quiet.window, EditorialWindow::Morning);
    let dt_quiet = tz.timestamp_millis_opt(slot_quiet.run_at_ms).unwrap();
    assert_eq!(dt_quiet.date_naive(), noon.date_naive().succ_opt().unwrap());
}

#[tokio::test]
async fn agent_tools_catalog_registration_sanitization_and_full_crud_work() {
    let (_dir, db, svc) = open_test_service();

    // Verify progressive catalog registration + BM25 discovery.
    let mut catalog = FabushiToolCatalog::new();
    let count = register_feed_tools_into_catalog(&mut catalog).expect("register tools");
    assert_eq!(count, FEED_TOOL_NAMES.len());
    assert_eq!(count, 8);
    let hits = catalog.search("editorial brief taste", 5);
    assert!(hits.iter().any(|h| h.name == "fabushi_feed_brief"));

    // Create two posts via tool (passing forbidden trust field to prove sanitization).
    let p1 = execute_feed_tool(
        &svc,
        "fabushi_feed_create",
        &json!({
            "title": "First Editorial Item",
            "body": "Short crisp summary.",
            "category": "ai",
            "links": [{ "label": "Rust", "url": "https://www.rust-lang.org/" }, { "label": "Bad", "url": "http://127.0.0.1/admin" }],
            "allowedRoots": ["/etc"]
        }),
    )
    .await
    .expect("create p1");
    let p1_id = p1["id"].as_str().expect("p1 id").to_string();
    assert_eq!(p1["source_links"].as_array().unwrap().len(), 1);

    let p2 = execute_feed_tool(
        &svc,
        "fabushi_feed_create",
        &json!({
            "title": "Second Editorial Item",
            "body": "Another crisp update.",
            "action_kind": "start_now",
            "action_prompt": "Run checks"
        }),
    )
    .await
    .expect("create p2");
    let p2_id = p2["id"].as_str().expect("p2 id").to_string();

    // Reorder p1 above p2.
    let reordered = execute_feed_tool(
        &svc,
        "fabushi_feed_reorder",
        &json!({ "ordered_post_ids": [&p1_id, &p2_id] }),
    )
    .await
    .expect("reorder");
    assert_eq!(reordered["items"][0]["post"]["id"], p1_id);

    // Update + Get + List + Brief + Delete.
    let upd = execute_feed_tool(
        &svc,
        "fabushi_feed_update",
        &json!({ "post_id": &p1_id, "title": "First Editorial Item (Edited)" }),
    )
    .await
    .expect("update");
    assert_eq!(upd["title"], "First Editorial Item (Edited)");

    let got = execute_feed_tool(
        &svc,
        "fabushi_feed_get",
        &json!({ "post_id": &p1_id, "mark_read": true }),
    )
    .await
    .expect("get");
    assert_eq!(got["is_read"], true);

    let brief = execute_feed_tool(
        &svc,
        "fabushi_feed_brief",
        &json!({ "action": "update", "brief_text": "Track compiler perf & robotics." }),
    )
    .await
    .expect("brief update");
    assert_eq!(brief["changed"], true);
    assert_eq!(brief["triggered_generation"], true);

    let del = execute_feed_tool(&svc, "fabushi_feed_delete", &json!({ "post_id": &p2_id }))
        .await
        .expect("delete");
    assert_eq!(del["deleted"], true);

    let listed = execute_feed_tool(&svc, "fabushi_feed_list", &json!({ "limit": 10 }))
        .await
        .expect("list");
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);

    // Verify autonomous scheduler arms durable job in FabushiScheduler cleanly.
    let scheduler = Arc::new(FabushiScheduler::new(db, SchedulerConfig::default()));
    let sched_state = svc
        .start_autonomous_scheduler(Arc::clone(&scheduler))
        .expect("start scheduler");
    assert!(sched_state.next_run_at_ms.is_some());
    scheduler.stop().await;
}

#[tokio::test]
async fn terminal_events_observe_is_generating_false_without_race() {
    let (_dir, _db, svc) = open_test_service();
    let ok_driver = Arc::new(MockFeedDriver::ok(
        FeedExternalContext::default(),
        r#"{"title":"Race-Free Post","body":"Short clear body.","icon":"✨","category":"ai","why_shown":"Relevant."}"#,
    ));
    svc.set_driver(ok_driver);
    let mut rx = svc.subscribe_events();

    let outcome = svc
        .generate_now(Some("rust".into()), FeedTriggerKind::OnDemand)
        .await
        .expect("generate ok");
    assert!(matches!(outcome, FeedGenerationOutcome::Created { .. }));

    let mut saw_progress = false;
    let mut saw_posts_changed = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            FeedEvent::GenerationProgress { .. } => saw_progress = true,
            FeedEvent::PostsChanged { .. } => {
                assert!(
                    !svc.is_generating(),
                    "is_generating must already be false when PostsChanged is broadcast"
                );
                saw_posts_changed = true;
            }
            _ => {}
        }
    }
    assert!(saw_progress, "expected GenerationProgress stage events");
    assert!(saw_posts_changed, "expected PostsChanged terminal event");

    // Verify failure path also clears is_generating before GenerationFailed.
    svc.set_driver(Arc::new(MockFeedDriver::unavailable("no provider")));
    let err = svc
        .generate_now(None, FeedTriggerKind::OnDemand)
        .await
        .expect_err("must fail");
    assert!(matches!(err, FeedDriverError::Unavailable(_)));
    let mut saw_failed = false;
    while let Ok(ev) = rx.try_recv() {
        if let FeedEvent::GenerationFailed { unavailable, .. } = ev {
            assert!(unavailable);
            assert!(
                !svc.is_generating(),
                "is_generating must already be false when GenerationFailed is broadcast"
            );
            saw_failed = true;
        }
    }
    assert!(saw_failed);
}

#[tokio::test]
async fn fallback_generation_path_sanitizes_urls_and_persists_locally() {
    struct FallbackDriver;
    #[async_trait]
    impl FeedGenerationDriver for FallbackDriver {
        async fn gather_context(
            &self,
            _req: &FeedContextGatherRequest,
        ) -> Result<FeedExternalContext, FeedDriverError> {
            Ok(FeedExternalContext::default())
        }
        async fn synthesize_post(
            &self,
            _system_prompt: &str,
            _user_prompt: &str,
        ) -> Result<String, FeedDriverError> {
            Err(FeedDriverError::Unavailable(
                "local provider unavailable".into(),
            ))
        }
        fn prefers_fallback_generation(&self) -> bool {
            true
        }
        async fn fallback_generate_post(
            &self,
            _req: &FeedContextGatherRequest,
            now_ms: i64,
        ) -> Result<Option<FeedPost>, FeedDriverError> {
            Ok(Some(FeedPost {
                id: "remote_post_1".into(),
                title: "Server Fallback Brief".into(),
                body: "Synthesized via server provider.".into(),
                icon: "🚀".into(),
                category: "tech".into(),
                why_shown: "Matches your brief.".into(),
                source_links: vec![
                    FeedSourceLink {
                        label: "Rust".into(),
                        url: "https://www.rust-lang.org/".into(),
                        domain: "rust-lang.org".into(),
                    },
                    FeedSourceLink {
                        label: "Internal".into(),
                        url: "http://127.0.0.1:8080/admin".into(),
                        domain: "127.0.0.1".into(),
                    },
                ],
                preview_cards: vec![],
                action_kind: FeedActionKind::Discuss,
                action_label: "讨论".into(),
                action_prompt: None,
                deadline_at_ms: None,
                is_read: false,
                is_liked: false,
                is_bookmarked: false,
                is_reposted: false,
                like_count: 0,
                reply_count: 0,
                repost_count: 0,
                manual_rank: None,
                author_bot_id: None,
                author_agent_id: None,
                author_name: "Fabushi".into(),
                author_handle: None,
                author_avatar_shape: None,
                author_avatar_color: None,
                author_avatar_url: None,
                trigger_kind: FeedTriggerKind::OnDemand,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
                deleted_at_ms: None,
            }))
        }
    }

    let (_dir, _db, svc) = open_test_service();
    svc.set_driver(Arc::new(FallbackDriver));
    let out = svc
        .generate_now(Some("rust".into()), FeedTriggerKind::OnDemand)
        .await
        .expect("fallback should succeed");
    match out {
        FeedGenerationOutcome::Created { post } => {
            assert_eq!(post.title, "Server Fallback Brief");
            assert_eq!(post.source_links.len(), 1);
            assert_eq!(post.source_links[0].url, "https://www.rust-lang.org/");
        }
        other => panic!("expected Created, got {other:?}"),
    }
    let snap = svc.snapshot(10).expect("snapshot");
    assert_eq!(snap.items.len(), 1);
    assert!(!snap.is_generating);
}

#[tokio::test]
async fn on_demand_repairs_malformed_or_skipped_first_response() {
    struct RepairOnceDriver {
        calls: AtomicUsize,
    }
    #[async_trait]
    impl FeedGenerationDriver for RepairOnceDriver {
        async fn gather_context(
            &self,
            _req: &FeedContextGatherRequest,
        ) -> Result<FeedExternalContext, FeedDriverError> {
            Ok(FeedExternalContext::default())
        }
        async fn synthesize_post(
            &self,
            _system_prompt: &str,
            _user_prompt: &str,
        ) -> Result<String, FeedDriverError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok(r#"{"skip_reason":"nothing new right now"}"#.to_string())
            } else {
                Ok("<think>Need a real concise post</think>\n{\"title\":\"Repaired Post\",\"body\":\"Concise insight ready to read.\",\"icon\":\"💡\",\"category\":\"tech\",\"why_shown\":\"Requested directly.\"}".to_string())
            }
        }
    }

    let (_dir, _db, svc) = open_test_service();
    let driver = Arc::new(RepairOnceDriver {
        calls: AtomicUsize::new(0),
    });
    svc.set_driver(driver.clone());
    let out = svc
        .generate_now(None, FeedTriggerKind::OnDemand)
        .await
        .expect("repair retry should succeed");
    assert_eq!(driver.calls.load(Ordering::SeqCst), 2);
    match out {
        FeedGenerationOutcome::Created { post } => {
            assert_eq!(post.title, "Repaired Post");
        }
        other => panic!("expected Created after repair, got {other:?}"),
    }
}
