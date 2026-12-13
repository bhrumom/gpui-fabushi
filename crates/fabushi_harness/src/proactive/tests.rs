//! Unit tests for Schema v12 migration, ProactiveStore, Horvitz/PRISM/GUM delivery gate,
//! Tier-0 deterministic watchers, and Living Moments coalescing.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use serde_json::Value;

use crate::feed::{AddMomentCommentInput, FabushiFeedService, FeedError, MomentActorIdentity};
use crate::proactive::gate::{
    DeliveryGateInput, compute_next_backoff_secs, evaluate_delivery_gate, is_quiet_hours_active,
};
use crate::proactive::types::{
    ButlerMomentArchetype, ButlerMomentDraft, CommitmentKind, CommitmentStatus, DeliveryChannel,
    InterventionAction, OccurrenceKind, ProactiveBudgetSnapshot, ProactiveCommitment, ProbeOutcome,
    Tier0ProbeKind, Tier0ProbeSpec,
};
use crate::proactive::watchers::run_tier0_probe;
use crate::proactive::{FabushiProactiveService, ProactiveStore};
use crate::scheduler::{FabushiScheduler, SchedulerConfig};
use crate::security::{BotPolicyStore, BotRuntimePolicy};
use crate::storage::{CURRENT_SCHEMA_VERSION, FabushiStateDb};
use crate::workflows::{WorkflowRunState, WorkflowRunStatus, WorkflowStateStore};

pub(super) fn make_test_stack() -> (
    tempfile::TempDir,
    Arc<FabushiStateDb>,
    Arc<FabushiScheduler>,
    Arc<BotPolicyStore>,
    Arc<FabushiFeedService>,
    Arc<FabushiProactiveService>,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("open db"));
    let scheduler = Arc::new(FabushiScheduler::new(Arc::clone(&db), SchedulerConfig::default()));
    let policy_store = Arc::new(BotPolicyStore::new(Arc::clone(&db)));
    let feed = Arc::new(FabushiFeedService::new(Arc::clone(&db), None));
    let svc = Arc::new(FabushiProactiveService::new(
        Arc::clone(&db),
        Arc::clone(&scheduler),
        Arc::clone(&policy_store),
        Some(Arc::clone(&feed)),
        None,
    ));
    (dir, db, scheduler, policy_store, feed, svc)
}

pub(super) fn sample_commitment(bot_id: &str) -> ProactiveCommitment {
    let now = Utc::now().timestamp_millis();
    ProactiveCommitment {
        id: "pcmt_test_1".to_string(),
        bot_id: bot_id.to_string(),
        chat_id: Some("chat_1".to_string()),
        title: "Colab 20s Video Render".to_string(),
        goal: "Notify once final 20s video render finishes or requires re-auth".to_string(),
        kind: CommitmentKind::WatchJob,
        occurrence: OccurrenceKind::Once,
        status: CommitmentStatus::Scheduled,
        priority: 4,
        probe: Tier0ProbeSpec::default(),
        next_check_at_ms: now - 1_000,
        expires_at_ms: None,
        last_checked_at_ms: None,
        last_seen_fingerprint: None,
        last_summary: None,
        scratch_json: "{}".to_string(),
        evidence_refs_json: "[]".to_string(),
        coalesce_key: Some("project:colab-video".to_string()),
        check_count: 0,
        max_checks: 24,
        backoff_step: 0,
        consecutive_failures: 0,
        created_at_ms: now,
        updated_at_ms: now,
    }
}

#[test]
fn schema_v12_migration_and_startup_recovers_stale_evaluating_commitments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("proactive_v12.db");
    let commitment_id = {
        let db = Arc::new(FabushiStateDb::open(&db_path).expect("open v12 db"));
        assert_eq!(db.schema_version().expect("schema_version"), CURRENT_SCHEMA_VERSION);
        assert_eq!(CURRENT_SCHEMA_VERSION, 12);

        let store = ProactiveStore::new(Arc::clone(&db));
        let mut c = sample_commitment("777000");
        c.status = CommitmentStatus::Evaluating;
        store.create_commitment(&c).expect("insert evaluating");
        c.id
    };

    let reopened = Arc::new(FabushiStateDb::open(&db_path).expect("reopen v12 db"));
    let store2 = ProactiveStore::new(Arc::clone(&reopened));
    let recovered = store2
        .get_commitment(&commitment_id)
        .expect("load")
        .expect("exists");
    assert_eq!(recovered.status, CommitmentStatus::Scheduled);
}

#[test]
fn store_atomic_retire_once_prevents_double_delivery() {
    let (_dir, db, _sched, _pol, _feed, _svc) = make_test_stack();
    let store = ProactiveStore::new(db);
    let c = sample_commitment("bot_1");
    store.create_commitment(&c).expect("create");

    let now = Utc::now().timestamp_millis();
    assert!(store.atomic_retire_once(&c.id, now).expect("first retire"));
    assert!(!store.atomic_retire_once(&c.id, now + 1).expect("second retire"));

    let reloaded = store.get_commitment(&c.id).expect("get").expect("exists");
    assert_eq!(reloaded.status, CommitmentStatus::Resolved);
}

#[test]
fn horvitz_prism_gum_gate_enforces_quiet_hours_cooldown_caps_and_suppression() {
    let c = sample_commitment("bot_gate");
    let daytime_ms = Utc
        .with_ymd_and_hms(2026, 12, 13, 14, 0, 0)
        .unwrap()
        .timestamp_millis();
    let night_ms = Utc
        .with_ymd_and_hms(2026, 12, 13, 1, 30, 0)
        .unwrap()
        .timestamp_millis();

    let mut policy = BotRuntimePolicy::default();
    policy.quiet_hours_enabled = true;
    policy.quiet_hours_start_hour = 23;
    policy.quiet_hours_end_hour = 8;
    policy.quiet_hours_tz = "UTC".to_string();
    assert!(!is_quiet_hours_active(&policy, daytime_ms));
    assert!(is_quiet_hours_active(&policy, night_ms));

    let budget = ProactiveBudgetSnapshot {
        bot_id: "bot_gate".to_string(),
        day_key: "2026-12-13".to_string(),
        tokens_used: 1_000,
        tokens_cap: 30_000,
        chat_nudges_used: 0,
        chat_nudges_cap: 4,
        moments_used: 0,
        moments_cap: 3,
        tier0_checks: 5,
        tier2_llm_wakes: 0,
        quiet_hours_active: false,
        active_commitments: 1,
        waiting_user_commitments: 0,
    };

    let delta = ProbeOutcome::MaterialDelta {
        fingerprint: "fp1".to_string(),
        summary: "Preview clip ready".to_string(),
        urgency_hint: 4,
        evidence: vec![],
    };

    let no_change = ProbeOutcome::NoChange {
        fingerprint: "fp0".to_string(),
        detail: None,
    };
    let dec0 = evaluate_delivery_gate(&DeliveryGateInput {
        commitment: &c,
        probe_outcome: &no_change,
        policy: &policy,
        budget: &budget,
        last_chat_nudge_at_ms: None,
        already_surfaced: false,
        category_suppressed: false,
        foreground_chat_active: false,
        now_ms: daytime_ms,
        urgency: 4,
        value_score: 0.9,
        acceptance_prob: 0.9,
        deadline_within_secs: None,
    });
    assert_eq!(dec0.channel, DeliveryChannel::Silent);
    assert!(!dec0.needs_tier2_llm);

    let dec_day = evaluate_delivery_gate(&DeliveryGateInput {
        commitment: &c,
        probe_outcome: &delta,
        policy: &policy,
        budget: &budget,
        last_chat_nudge_at_ms: None,
        already_surfaced: false,
        category_suppressed: false,
        foreground_chat_active: false,
        now_ms: daytime_ms,
        urgency: 4,
        value_score: 0.9,
        acceptance_prob: 0.9,
        deadline_within_secs: Some(1_800),
    });
    assert_eq!(dec_day.channel, DeliveryChannel::ProactiveChat);
    assert!(dec_day.needs_tier2_llm);

    let dec_night = evaluate_delivery_gate(&DeliveryGateInput {
        commitment: &c,
        probe_outcome: &delta,
        policy: &policy,
        budget: &budget,
        last_chat_nudge_at_ms: None,
        already_surfaced: false,
        category_suppressed: false,
        foreground_chat_active: false,
        now_ms: night_ms,
        urgency: 3,
        value_score: 0.85,
        acceptance_prob: 0.85,
        deadline_within_secs: None,
    });
    assert_eq!(dec_night.channel, DeliveryChannel::Moments);
    assert!(dec_night.quiet_hours_active);

    let auth_block = ProbeOutcome::NeedsUserIntervention {
        fingerprint: "fp_auth".to_string(),
        last_verified_state: "4s preview rendered, GPU session disconnected".to_string(),
        reason: "Google Colab login expired".to_string(),
        recommendation: "Re-authenticate instead of restarting GPU blindly".to_string(),
        actions: InterventionAction::default_reauth_actions(&c.id),
    };
    let dec_auth = evaluate_delivery_gate(&DeliveryGateInput {
        commitment: &c,
        probe_outcome: &auth_block,
        policy: &policy,
        budget: &budget,
        last_chat_nudge_at_ms: Some(night_ms - 60_000),
        already_surfaced: false,
        category_suppressed: true,
        foreground_chat_active: true,
        now_ms: night_ms,
        urgency: 4,
        value_score: 0.95,
        acceptance_prob: 0.9,
        deadline_within_secs: None,
    });
    assert_eq!(dec_auth.channel, DeliveryChannel::InterventionCard);
    assert!(!dec_auth.needs_tier2_llm);

    let dec_sup = evaluate_delivery_gate(&DeliveryGateInput {
        commitment: &c,
        probe_outcome: &delta,
        policy: &policy,
        budget: &budget,
        last_chat_nudge_at_ms: None,
        already_surfaced: false,
        category_suppressed: true,
        foreground_chat_active: false,
        now_ms: daytime_ms,
        urgency: 4,
        value_score: 0.9,
        acceptance_prob: 0.9,
        deadline_within_secs: None,
    });
    assert_eq!(dec_sup.channel, DeliveryChannel::Silent);

    let dec_emerg = evaluate_delivery_gate(&DeliveryGateInput {
        commitment: &c,
        probe_outcome: &delta,
        policy: &policy,
        budget: &budget,
        last_chat_nudge_at_ms: None,
        already_surfaced: false,
        category_suppressed: true,
        foreground_chat_active: false,
        now_ms: daytime_ms,
        urgency: 5,
        value_score: 0.95,
        acceptance_prob: 0.95,
        deadline_within_secs: Some(600),
    });
    assert_eq!(dec_emerg.channel, DeliveryChannel::ProactiveChat);

    assert_eq!(compute_next_backoff_secs(300, 0), 300);
    assert_eq!(compute_next_backoff_secs(300, 1), 600);
    assert_eq!(compute_next_backoff_secs(300, 4), 3_600);
    assert_eq!(compute_next_backoff_secs(300, 9), 3_600);
}

#[tokio::test]
async fn tier0_file_path_probe_detects_no_change_delta_pattern_and_rejects_traversal() {
    let (dir, db, _sched, _pol, _feed, _svc) = make_test_stack();
    let watched = dir.path().join("render_status.log");
    tokio::fs::write(&watched, "frame 10/100\n").await.expect("write");

    let mut c = sample_commitment("bot_file");
    c.probe = Tier0ProbeSpec {
        kind: Tier0ProbeKind::FilePath,
        target: watched.to_string_lossy().to_string(),
        expected_pattern: Some("FINAL_VIDEO_SAVED".to_string()),
        interval_secs: 60,
    };

    let now = Utc::now().timestamp_millis();
    let first = run_tier0_probe(&c, &db, None, now).await;
    let fp1 = match first {
        ProbeOutcome::MaterialDelta { fingerprint, .. } => fingerprint,
        other => panic!("expected MaterialDelta on first observation, got {other:?}"),
    };
    c.last_seen_fingerprint = Some(fp1);

    let second = run_tier0_probe(&c, &db, None, now + 1_000).await;
    assert!(matches!(second, ProbeOutcome::NoChange { .. }));

    tokio::fs::write(&watched, "frame 100/100\nFINAL_VIDEO_SAVED\n")
        .await
        .expect("write final");
    let third = run_tier0_probe(&c, &db, None, now + 2_000).await;
    assert!(matches!(third, ProbeOutcome::Completed { .. }));

    c.probe.target = "../etc/passwd".to_string();
    let bad = run_tier0_probe(&c, &db, None, now + 3_000).await;
    assert!(matches!(bad, ProbeOutcome::Unavailable { .. }));
}

#[tokio::test]
async fn tier0_workflow_run_probe_maps_running_paused_and_completed() {
    let (_dir, db, _sched, _pol, _feed, _svc) = make_test_stack();
    let wf_store = WorkflowStateStore::new(Arc::clone(&db));
    let now = Utc::now().timestamp_millis();

    let mut run = WorkflowRunState {
        run_id: "wfrun_colab_1".to_string(),
        workflow_id: "wf_colab".to_string(),
        status: WorkflowRunStatus::Running,
        trigger_payload: Value::Null,
        dry_run: false,
        trigger_source: "manual".to_string(),
        strict_zero_token: true,
        owner_bot_id: Some("777000".to_string()),
        owner_user_id: None,
        target_chat_id: None,
        next_node_index: 1,
        resume_browser_step_index: None,
        step_outputs: BTreeMap::new(),
        skipped_nodes: Vec::new(),
        traces: Vec::new(),
        llm_tokens_used: 0,
        pending_takeover: None,
        pending_approval_reason: None,
        pending_event_key: None,
        resume_after_ms: None,
        last_error: None,
        self_heal_proposal: None,
        started_at_ms: now,
        finished_at_ms: None,
        updated_at_ms: now,
    };
    wf_store.save_run(&run).expect("save running");

    let mut c = sample_commitment("777000");
    c.probe = Tier0ProbeSpec {
        kind: Tier0ProbeKind::WorkflowRun,
        target: "wfrun_colab_1".to_string(),
        expected_pattern: None,
        interval_secs: 60,
    };

    let out_running = run_tier0_probe(&c, &db, None, now).await;
    assert!(matches!(out_running, ProbeOutcome::NoChange { .. }));

    run.status = WorkflowRunStatus::PausedForTakeover;
    run.pending_approval_reason = Some("Colab login expired".to_string());
    run.updated_at_ms = now + 5_000;
    wf_store.save_run(&run).expect("save paused");
    let out_paused = run_tier0_probe(&c, &db, None, now + 5_000).await;
    assert!(matches!(out_paused, ProbeOutcome::NeedsUserIntervention { .. }));

    run.status = WorkflowRunStatus::Completed;
    run.finished_at_ms = Some(now + 10_000);
    run.updated_at_ms = now + 10_000;
    wf_store.save_run(&run).expect("save completed");
    let out_done = run_tier0_probe(&c, &db, None, now + 10_000).await;
    assert!(matches!(out_done, ProbeOutcome::Completed { .. }));
}

#[test]
fn butler_moment_coalesces_evolving_milestones_rejects_plumbing_and_respects_dismissal() {
    let (_dir, _db, _sched, _pol, feed, _svc) = make_test_stack();

    let plumbing_res = feed.upsert_butler_moment(ButlerMomentDraft {
        bot_id: "777000".to_string(),
        archetype: ButlerMomentArchetype::QuietObservation,
        title: "启动超时，先查状态再重试".to_string(),
        body: "我启动小程序后发现循环开关已开，暂存不等于已发送，已完成0轮发送任务。".to_string(),
        dedup_key: Some("plumbing:1".to_string()),
        ..Default::default()
    });
    assert!(matches!(plumbing_res, Err(FeedError::QualityRejected(_))));

    let first = feed
        .upsert_butler_moment(ButlerMomentDraft {
            bot_id: "777000".to_string(),
            archetype: ButlerMomentArchetype::MilestoneArtifact,
            title: "Colab 视频渲染进展".to_string(),
            body: "已先生成 4 秒预览片段供确认构图与光线，20 秒高清成片正在继续渲染。".to_string(),
            dedup_key: Some("project:colab-video".to_string()),
            tags: vec!["视频渲染".to_string()],
            ..Default::default()
        })
        .expect("first publish");
    assert!(!first.coalesced);

    let human = MomentActorIdentity::human(42, "Alice");
    feed.toggle_moment_like(&first.post.id, human.clone()).expect("like");
    feed.add_moment_comment(AddMomentCommentInput {
        post_id: first.post.id.clone(),
        author: human,
        body: "光线很好看，等最终版！".to_string(),
        reply_to_comment_id: None,
        reply_to_author_name: None,
    })
    .expect("comment");

    let second = feed
        .upsert_butler_moment(ButlerMomentDraft {
            bot_id: "777000".to_string(),
            archetype: ButlerMomentArchetype::MilestoneArtifact,
            title: "Colab 视频渲染完成".to_string(),
            body: "20 秒高清成片已导出并保存到本地项目目录。".to_string(),
            dedup_key: Some("project:colab-video".to_string()),
            tags: vec!["视频渲染".to_string()],
            ..Default::default()
        })
        .expect("second coalesce");
    assert!(second.coalesced);
    assert_eq!(second.post.id, first.post.id);
    assert!(second.post.body.contains("4 秒预览片段"));
    assert!(second.post.body.contains("20 秒高清成片"));
    assert_eq!(second.post.likes.len(), 1);
    assert_eq!(second.post.comments.len(), 1);

    feed.dismiss_post(&first.post.id).expect("dismiss");
    let after_dismiss = feed.upsert_butler_moment(ButlerMomentDraft {
        bot_id: "777000".to_string(),
        archetype: ButlerMomentArchetype::MilestoneArtifact,
        title: "Colab 视频补充".to_string(),
        body: "补充说明".to_string(),
        dedup_key: Some("project:colab-video".to_string()),
        ..Default::default()
    });
    assert!(matches!(after_dismiss, Err(FeedError::RateLimited(_))));
}
