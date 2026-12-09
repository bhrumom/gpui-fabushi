//! Feed v2 tests: SQLite v5->v6->v7 upgrade, anti-platitude & evidence quality gate,
//! canonical CTA enforcement, paragraph-preserving URL sanitization, taste hygiene,
//! structured attachment cards, dismiss + dedup protection, operational signals, and ranking.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use chrono::Utc;
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::json;

use super::tests::{MockFeedDriver, open_test_service};
use super::*;

#[test]
fn v5_to_v7_migration_preserves_existing_posts_and_upgrades_untouched_default_brief() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("upgrade_v5_to_v7.db");
    let now_ms = 1_760_000_000_000i64;

    // Seed an authentic pre-v6 database (v1..v5 tables) with legacy default brief and a v4 feed_posts row.
    {
        let mut conn = Connection::open(&path).expect("open raw");
        crate::storage_pool::seed_v5_schema_for_test(&mut conn).expect("seed v5 schema");
        {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .expect("tx seed legacy");
            tx.execute(
                "UPDATE feed_brief SET brief_text = ?1, updated_by = 'system' WHERE id = 'default'",
                params![LEGACY_DEFAULT_FEED_BRIEF],
            )
            .expect("seed legacy brief");
            tx.execute(
                "INSERT INTO feed_posts (
                    id, title, body, icon, category, why_shown,
                    source_links_json, preview_cards_json,
                    action_kind, action_label, action_prompt, deadline_at_ms,
                    is_read, is_liked, manual_rank, author_name, trigger_kind,
                    created_at_ms, updated_at_ms, deleted_at_ms
                 ) VALUES (
                    'legacy_post_1', 'Legacy Post', 'Kept across migration.', '📅', 'ops', 'why',
                    '[]', '[]', 'start_now', '立即开始', NULL, NULL,
                    0, 1, NULL, 'Fabushi', 'on_demand', ?1, ?1, NULL
                 )",
                params![now_ms],
            )
            .expect("insert legacy post");
            tx.commit().expect("commit legacy row");
        }
    }

    let db = Arc::new(crate::storage::FabushiStateDb::open(&path).expect("open upgraded"));
    assert_eq!(db.schema_version().expect("ver"), crate::storage::CURRENT_SCHEMA_VERSION);
    let svc = FabushiFeedService::new(db, None);

    let brief = svc.get_brief().expect("upgraded brief");
    assert_eq!(brief.brief_text, DEFAULT_FEED_BRIEF);

    let post = svc
        .get_post("legacy_post_1")
        .expect("get legacy post")
        .expect("legacy post survives");
    assert_eq!(post.title, "Legacy Post");
    assert!(post.is_liked);
    assert_eq!(post.like_count, 1, "v6 migration backfills like_count");
    assert!(!post.is_bookmarked);
    assert!(!post.is_reposted);
    assert_eq!(post.author_bot_id, None);
    assert!(!post.dismissed);
    assert_eq!(post.signal_kind, FeedSignalKind::DigestBriefing);
    assert_eq!(post.severity, FeedSeverity::Normal);
    assert_eq!(post.icon_kind, FeedIconKind::CalendarDeadline);
}

#[test]
fn anti_platitude_quality_gate_rejects_terrible_phrasing_coach_card_and_rewrite_cta() {
    let now_ms = Utc::now().timestamp_millis();
    let brief = FeedBrief {
        id: "default".into(),
        brief_text: DEFAULT_FEED_BRIEF.into(),
        updated_at_ms: now_ms,
        updated_by: "system".into(),
        revision: 1,
    };
    let ext = FeedExternalContext {
        active_entities: vec!["Simular Box".into()],
        ..Default::default()
    };
    let allowed_urls = HashSet::new();
    let qctx = QualityContext {
        external: &ext,
        brief: &brief,
        topic_instruction: None,
        has_concrete_evidence: true,
        allowed_urls: &allowed_urls,
        now_ms,
    };

    let bad_raw = json!({
        "title": "问「现在呢？」时，带上刚改的那一步",
        "body": "如果对方在帮你排查，把「现在呢？」换成「我重新发了链接，你现在能打开吗？」能让对方更快定位问题。",
        "action_kind": "discuss",
        "action_label": "试着改写"
    })
    .to_string();
    let bad_draft = parse_llm_post_payload(&bad_raw).expect("parse bad draft");
    let verdict = evaluate_draft_quality(&bad_draft, &qctx);
    assert!(!verdict.passed, "phrasing-coach card must be rejected");
    assert!(
        verdict
            .reasons
            .iter()
            .any(|r| r.contains("communication-coaching") || r.contains("generic coaching CTA")),
        "expected coaching rejection reason, got {:?}",
        verdict.reasons
    );

    // Even when a grounded HTTPS URL and fabushi:// link are attached, coaching cards MUST still be rejected.
    let mut grounded_urls = HashSet::new();
    grounded_urls.insert("https://simular.ai/boxes/main".to_string());
    let qctx_with_url = QualityContext {
        external: &ext,
        brief: &brief,
        topic_instruction: None,
        has_concrete_evidence: true,
        allowed_urls: &grounded_urls,
        now_ms,
    };
    let bad_with_url_raw = json!({
        "title": "问「现在呢？」时，带上刚改的那一步",
        "body": "如果对方在帮你排查，把「现在呢？」换成「我重新发了链接，你现在能打开吗？」详情见 https://simular.ai/boxes/main",
        "source_links": [{"label": "Box", "url": "https://simular.ai/boxes/main"}],
        "action_kind": "discuss",
        "action_label": "讨论"
    })
    .to_string();
    let bad_with_url = parse_llm_post_payload(&bad_with_url_raw).expect("parse bad with url");
    let verdict_with_url = evaluate_draft_quality(&bad_with_url, &qctx_with_url);
    assert!(
        !verdict_with_url.passed,
        "coaching card MUST be rejected even when grounded URLs are present"
    );

    // Benign operational alert quoting an entity name with an allowlisted fabushi:// link passes even when allowed_urls is empty.
    let good_fabushi_raw = json!({
        "title": "工作流「财务汇总」需要人工确认",
        "body": "检测到定时任务在登录验证处暂停，请前往 fabushi://workflows/wf_finance 确认后继续。",
        "source_links": [{"label": "Workflows", "url": "fabushi://workflows/wf_finance"}],
        "action_kind": "start_now",
        "action_label": "立即开始"
    })
    .to_string();
    let good_fabushi = parse_llm_post_payload(&good_fabushi_raw).expect("parse good fabushi");
    let good_verdict = evaluate_draft_quality(&good_fabushi, &qctx);
    assert!(
        good_verdict.passed,
        "valid fabushi:// workflow alert must pass quality gate, got {:?}",
        good_verdict.reasons
    );
}

#[tokio::test]
async fn zero_evidence_workspace_honestly_skips_without_calling_llm() {
    let (_dir, _db, svc) = open_test_service();
    let driver = Arc::new(MockFeedDriver::ok(
        FeedExternalContext::default(),
        r#"{"title":"Should Never Run","body":"Should never be called when evidence is empty."}"#,
    ));
    svc.set_driver(Arc::clone(&driver) as Arc<dyn FeedGenerationDriver>);

    let out = svc
        .generate_now(None, FeedTriggerKind::OnDemand)
        .await
        .expect("honest skip");
    assert!(matches!(out, FeedGenerationOutcome::SkippedDuplicate { .. }));
    assert!(svc.list_ranked_posts(10).expect("list").is_empty());
}

#[tokio::test]
async fn quality_gate_triggers_repair_pass_and_enforces_canonical_cta_and_deadline_card() {
    struct CoachThenGroundedDriver {
        calls: AtomicUsize,
        due_ms: i64,
    }
    #[async_trait]
    impl FeedGenerationDriver for CoachThenGroundedDriver {
        async fn gather_context(
            &self,
            _req: &FeedContextGatherRequest,
        ) -> Result<FeedExternalContext, FeedDriverError> {
            Ok(FeedExternalContext {
                preferred_language: Some("zh-CN".into()),
                active_entities: vec!["Simular Box".into()],
                signals: vec![FeedSignalItem {
                    id: "sig_box_1".into(),
                    signal_kind: FeedSignalKind::Deadline,
                    severity: FeedSeverity::Urgent,
                    icon_kind: FeedIconKind::CloudServer,
                    source_origin: "Cloud Box".into(),
                    title: "Simular Box main 即将自动删除".into(),
                    summary: "闲置容器将于明天 18:42 自动销毁，启动一次 main 即可保留。".into(),
                    observed_at_ms: self.due_ms - 24 * 3_600_000,
                    deadline_at_ms: Some(self.due_ms),
                    url: Some("https://simular.ai/boxes/main".into()),
                    target_chat_hint: Some("ops_bot".into()),
                    suggested_action: FeedActionKind::StartNow,
                    suggested_action_prompt: Some("帮我启动 Simular Box main".into()),
                    dedup_key: Some("simular:box:main:delete".into()),
                    attachment_cards: Vec::new(),
                    direct_surface_eligible: false,
                }],
                allowed_urls: vec!["https://simular.ai/boxes/main".into()],
                ..Default::default()
            })
        }

        async fn synthesize_post(
            &self,
            _system_prompt: &str,
            user_prompt: &str,
        ) -> Result<String, FeedDriverError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // First attempt returns the terrible meta-tip card -> must be rejected!
                Ok(json!({
                    "title": "问「现在呢？」时，带上刚改的那一步",
                    "body": "如果对方在帮你排查，把「现在呢？」换成「我重新发了链接，你现在能打开吗？」",
                    "action_kind": "start_now",
                    "action_label": "试着改写"
                })
                .to_string())
            } else {
                // Repair prompt must cite the exact rejection reason.
                assert!(user_prompt.contains("Quality & Format Correction Required"));
                Ok(json!({
                    "title": "Simular Box main 将在明天 18:42 删除",
                    "body": "检测到 Simular Box main 长期未启动，将于明天 18:42 自动清理。\n\n前往 https://simular.ai/boxes/main 启动一次即可保住这台 Box。",
                    "signal_kind": "deadline",
                    "severity": "urgent",
                    "icon_kind": "cloud_server",
                    "source_origin": "Cloud Box",
                    "target_chat_hint": "ops_bot",
                    "source_links": [{"label": "Simular Box", "url": "https://simular.ai/boxes/main"}],
                    "action_kind": "start_now",
                    "action_label": "自定义按钮文案",
                    "action_prompt": "启动 Simular Box main 并确认状态",
                    "deadline_at_ms": self.due_ms
                })
                .to_string())
            }
        }
    }

    let due_ms = Utc::now().timestamp_millis() + 20 * 3_600_000;
    let driver = Arc::new(CoachThenGroundedDriver {
        calls: AtomicUsize::new(0),
        due_ms,
    });
    let (_dir, _db, svc) = open_test_service();
    svc.set_driver(Arc::clone(&driver) as Arc<dyn FeedGenerationDriver>);

    let out = svc
        .generate_now(None, FeedTriggerKind::OnDemand)
        .await
        .expect("repaired generate");
    assert_eq!(driver.calls.load(Ordering::SeqCst), 2);
    let post = match out {
        FeedGenerationOutcome::Created { post } => post,
        other => panic!("expected Created, got {other:?}"),
    };
    assert_eq!(post.action_label, "立即开始", "must enforce canonical CTA label");
    assert_eq!(post.signal_kind, FeedSignalKind::Deadline);
    assert_eq!(post.severity, FeedSeverity::Urgent);
    assert_eq!(post.icon_kind, FeedIconKind::CloudServer);
    assert_eq!(post.target_chat_hint.as_deref(), Some("ops_bot"));
    assert!(
        post.body.contains("\n\n"),
        "paragraph breaks must be preserved in body: {:?}",
        post.body
    );
    assert!(
        post.attachment_cards
            .iter()
            .any(|c| matches!(c, FeedAttachmentCard::Deadline { due_at_ms, .. } if *due_at_ms == due_ms)),
        "must auto-attach structured Deadline card when deadline_at_ms is present"
    );
}

#[test]
fn strip_ungrounded_urls_preserves_paragraphs_and_validates_fabushi_deep_links() {
    let mut allowed = HashSet::new();
    allowed.insert("https://docs.rs/tokio".to_string());

    let raw = "第一段提到 https://docs.rs/tokio 与内部入口 fabushi://workflows/wf_1。\n\n\
               第二段混入了假链接 https://fake.evil.example/phish 以及非法协议 fabushi://admin/../secret。";
    let cleaned = strip_ungrounded_urls_from_text(raw, &allowed);
    assert!(cleaned.contains("\n\n"), "must preserve paragraph break");
    assert!(cleaned.contains("https://docs.rs/tokio"));
    assert!(cleaned.contains("fabushi://workflows/wf_1"));
    assert!(!cleaned.contains("fake.evil.example"));
    assert!(!cleaned.contains("admin/../secret"));

    assert!(is_allowed_feed_link_url("https://github.com/bhrumom/gpui-fabushi"));
    assert!(is_allowed_feed_link_url("fabushi://settings/connectors"));
    assert!(is_allowed_feed_link_url("fabushi://chat/ops_bot"));
    assert!(!is_allowed_feed_link_url("http://127.0.0.1:8080/internal"));
    assert!(!is_allowed_feed_link_url("fabushi://unknown/path"));
    assert!(!is_allowed_feed_link_url("javascript:alert(1)"));
}

#[test]
fn taste_hygiene_blocks_casual_chat_filler_and_heals_polluted_legacy_profiles() {
    let (_dir, _db, svc) = open_test_service();
    let now = 1_760_000_000_000i64;

    // Seed a polluted legacy profile directly into SQLite.
    svc.store()
        .save_taste_profile(&FeedTasteProfile {
            id: "default".into(),
            summary_text: "Preferred topics: 现在呢, 排查, 链接, Rust".into(),
            preferred_topics: vec![
                "现在呢".into(),
                "排查".into(),
                "链接".into(),
                "试着改写".into(),
                "Rust".into(),
            ],
            avoid_topics: vec!["好的".into(), "gossip".into()],
            reaction_signals: Vec::new(),
            main_chat_signals: vec![
                "main-chat focus: 现在呢, 链接".into(),
                "main-chat focus: Kubernetes, Rust".into(),
            ],
            activity_score: 0.6,
            updated_at_ms: now,
        })
        .expect("seed polluted");

    // Loading taste heals polluted tokens automatically.
    let healed = svc.get_taste_profile().expect("healed");
    assert_eq!(healed.preferred_topics, vec!["Rust".to_string()]);
    assert_eq!(healed.avoid_topics, vec!["gossip".to_string()]);
    assert_eq!(healed.main_chat_signals.len(), 1);
    assert!(healed.main_chat_signals[0].contains("Kubernetes"));

    // Casual debugging check-in does NOT pollute preferred_topics.
    svc.ingest_main_chat_signal(FeedMainChatTurn {
        session_id: "local_chat_1_bot_1".into(),
        user_message: "现在呢？我重新发了链接，你现在能打开吗？".into(),
        occurred_at_ms: now + 1_000,
        ..Default::default()
    })
    .expect("ingest casual");

    let after_casual = svc.get_taste_profile().expect("after casual");
    assert_eq!(after_casual.preferred_topics, vec!["Rust".to_string()]);

    // Substantive turn with thread_title extracts clean domain topics.
    svc.ingest_main_chat_signal(FeedMainChatTurn {
        session_id: "local_chat_1_bot_1".into(),
        user_message: "帮我检查一下 PostgreSQL 迁移脚本".into(),
        thread_title: Some("PostgreSQL 生产集群运维".into()),
        bot_id: Some("ops_bot".into()),
        occurred_at_ms: now + 2_000,
        ..Default::default()
    })
    .expect("ingest substantive");

    let after_real = svc.get_taste_profile().expect("after real");
    assert!(after_real
        .preferred_topics
        .iter()
        .any(|t| t == "postgresql"));
    assert!(after_real
        .preferred_topics
        .iter()
        .any(|t| t == "生产集群运维"));
    assert!(!after_real
        .preferred_topics
        .iter()
        .any(|t| t.contains("帮我")));
}

#[test]
fn operational_signals_upsert_dedup_dismiss_and_ranking_priority() {
    let (_dir, _db, svc) = open_test_service();
    let now = Utc::now().timestamp_millis();
    let mut rx = svc.subscribe_events();

    let wf_signal = FeedSignalItem {
        id: "run_42".into(),
        signal_kind: FeedSignalKind::WorkflowAlert,
        severity: FeedSeverity::High,
        icon_kind: FeedIconKind::WorkflowAlert,
        source_origin: "Workflows".into(),
        title: "每日财报抓取工作流执行失败".into(),
        summary: "登录态已过期，需要在浏览器中重新确认验证码后继续。".into(),
        observed_at_ms: now,
        deadline_at_ms: None,
        url: Some("fabushi://workflows/wf_finance".into()),
        target_chat_hint: Some("finance_bot".into()),
        suggested_action: FeedActionKind::StartNow,
        suggested_action_prompt: Some("打开财报工作流检查失败节点".into()),
        dedup_key: Some("wf:wf_finance:failed".into()),
        attachment_cards: Vec::new(),
        direct_surface_eligible: true,
    };

    let created = svc
        .ingest_operational_signals(std::slice::from_ref(&wf_signal))
        .expect("ingest first");
    assert_eq!(created.len(), 1);
    let post_id = created[0].id.clone();
    assert_eq!(created[0].action_label, "立即开始");
    assert!(matches!(
        created[0].attachment_cards.first(),
        Some(FeedAttachmentCard::Status { .. })
    ));

    // Re-ingesting identical signal is a no-op.
    let noop = svc
        .ingest_operational_signals(std::slice::from_ref(&wf_signal))
        .expect("ingest unchanged");
    assert!(noop.is_empty());

    // Escalating severity updates the existing post in place.
    let mut escalated = wf_signal.clone();
    escalated.severity = FeedSeverity::Urgent;
    escalated.summary = "连续 3 次执行失败，人工检查点等待接管。".into();
    let updated = svc
        .ingest_operational_signals(&[escalated.clone()])
        .expect("ingest escalated");
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0].id, post_id);
    assert_eq!(updated[0].severity, FeedSeverity::Urgent);

    // Ranking puts Urgent WorkflowAlert with Status card ahead of plain Normal digest.
    let _plain = svc
        .create_post(CreateFeedPostInput {
            title: "常规行业动态简报".into(),
            body: "一条普通的参考资讯。".into(),
            signal_kind: Some(FeedSignalKind::DigestBriefing),
            severity: Some(FeedSeverity::Normal),
            ..Default::default()
        })
        .expect("create plain");
    let ranked = svc.list_ranked_posts(10).expect("ranked");
    assert_eq!(ranked[0].post.id, post_id);

    // Dismiss hides the post, emits PostDismissed, records avoid topics, and blocks resurrection.
    let dismissed = svc
        .dismiss_post(&post_id)
        .expect("dismiss")
        .expect("found");
    assert!(dismissed.dismissed);
    let mut saw_dismissed_ev = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, FeedEvent::PostDismissed { post_id: ref pid } if pid == &post_id) {
            saw_dismissed_ev = true;
        }
    }
    assert!(saw_dismissed_ev, "expected FeedEvent::PostDismissed");
    assert!(
        svc.list_ranked_posts(10)
            .expect("list after dismiss")
            .iter()
            .all(|i| i.post.id != post_id)
    );

    // Re-ingesting same dedup_key MUST NOT resurrect the dismissed alert.
    let resurrected = svc
        .ingest_operational_signals(&[escalated])
        .expect("no resurrect");
    assert!(resurrected.is_empty());
}
