//! Integration tests for `FabushiProactiveService`, scheduler prefix routing,
//! workflow signal ingestion, sleep-time dreaming, and `fabushi_proactive_*` trust boundaries.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Value, json};

use crate::proactive::PROACTIVE_JOB_PREFIX;
use crate::proactive::tests::make_test_stack;
use crate::proactive::tools::{
    ProactiveToolContext, execute_proactive_tool, register_proactive_tools_into_catalog,
};
use crate::proactive::types::{
    ButlerMomentArchetype, CommitmentKind, CommitmentStatus, CreateCommitmentInput,
    DeliveryChannel, MAX_ACTIVE_COMMITMENTS_PER_BOT, OccurrenceKind, ProactiveError,
    ProactiveEvent, ProactiveFeedbackKind, ProactiveTurnDecision, ProactiveTurnExecutor,
    ProactiveTurnRequest, Tier0ProbeKind, Tier0ProbeSpec,
};
use crate::scheduler::{JobExecutor, ScheduleSpec, ScheduledJob};
use crate::tools::catalog::FabushiToolCatalog;
use crate::workflows::{
    FABUSHI_INTERNAL_RUNTIME, WorkflowRunReport, WorkflowRunStatus, WorkflowRuntimeEvent,
};

struct CountingExecutor(Arc<AtomicUsize>);

#[async_trait]
impl JobExecutor for CountingExecutor {
    async fn execute(&self, _job: &ScheduledJob, _run_id: &str) -> Result<Value, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "ok": true }))
    }
}

#[tokio::test]
async fn scheduler_prefix_routing_coexists_with_exact_and_default_executors() {
    let (_dir, _db, scheduler, _pol, _feed, _svc) = make_test_stack();
    let default_hits = Arc::new(AtomicUsize::new(0));
    let exact_hits = Arc::new(AtomicUsize::new(0));
    let prefix_hits = Arc::new(AtomicUsize::new(0));

    scheduler.set_executor(Arc::new(CountingExecutor(Arc::clone(&default_hits))));
    scheduler.register_job_executor(
        "fabushi.feed.autonomous_editorial",
        Arc::new(CountingExecutor(Arc::clone(&exact_hits))),
    );
    scheduler.register_job_executor_prefix(
        PROACTIVE_JOB_PREFIX,
        Arc::new(CountingExecutor(Arc::clone(&prefix_hits))),
    );

    let future = ScheduleSpec::after_secs(3_600);
    scheduler
        .schedule_job("proactive:tick", "Proactive Tick", future.clone(), &json!({}))
        .expect("schedule proactive");
    scheduler
        .schedule_job(
            "fabushi.feed.autonomous_editorial",
            "Feed Editorial",
            future.clone(),
            &json!({}),
        )
        .expect("schedule feed");
    scheduler
        .schedule_job("wf:daily", "Workflow Job", future, &json!({}))
        .expect("schedule wf");

    scheduler.trigger_now("proactive:tick", false).await.expect("run proactive");
    scheduler
        .trigger_now("fabushi.feed.autonomous_editorial", false)
        .await
        .expect("run feed");
    scheduler.trigger_now("wf:daily", false).await.expect("run wf");

    assert_eq!(prefix_hits.load(Ordering::SeqCst), 1);
    assert_eq!(exact_hits.load(Ordering::SeqCst), 1);
    assert_eq!(default_hits.load(Ordering::SeqCst), 1);
}

struct TestTurnExecutor;

#[async_trait]
impl ProactiveTurnExecutor for TestTurnExecutor {
    async fn execute_proactive_turn(
        &self,
        request: ProactiveTurnRequest,
    ) -> Result<ProactiveTurnDecision, ProactiveError> {
        Ok(ProactiveTurnDecision {
            channel: DeliveryChannel::Moments,
            title: Some(format!("进展整理：{}", request.commitment.title)),
            body: Some("已确认文件更新并记录要点，随时可在动态中查看。".to_string()),
            archetype: Some(ButlerMomentArchetype::MilestoneArtifact),
            updated_scratch_json: Some(json!({ "checked": true }).to_string()),
            resolve: true,
            tokens_used: 420,
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn service_evaluates_commitments_routes_workflows_and_runs_dreaming() {
    let (dir, _db, _sched, _pol, _feed, svc) = make_test_stack();
    svc.set_turn_executor(Some(Arc::new(TestTurnExecutor)));
    svc.update_policy("777000", |p| {
        p.quiet_hours_enabled = false;
    })
    .expect("policy");

    let mut rx = svc.subscribe();
    let watched = dir.path().join("notes.md");
    tokio::fs::write(&watched, "v1 summary ready").await.expect("write");

    let created = svc
        .create_commitment(CreateCommitmentInput {
            bot_id: "777000".to_string(),
            chat_id: Some("chat_main".to_string()),
            title: "研究报告跟踪".to_string(),
            goal: "监控研究笔记更新并在完成后整理摘要".to_string(),
            kind: CommitmentKind::WatchJob,
            occurrence: OccurrenceKind::Once,
            priority: Some(3),
            probe: Some(Tier0ProbeSpec {
                kind: Tier0ProbeKind::FilePath,
                target: watched.to_string_lossy().to_string(),
                expected_pattern: None,
                interval_secs: 60,
            }),
            next_check_at_ms: Some(Utc::now().timestamp_millis() - 500),
            ..Default::default()
        })
        .expect("create");

    let report = svc
        .evaluate_commitment_now(&created.id)
        .await
        .expect("evaluate");
    assert_eq!(report.tier_reached, 2);
    assert_eq!(report.tokens_used, 420);
    assert_eq!(report.delivery_channel, DeliveryChannel::Moments);
    assert!(report.published_post_id.is_some());
    assert_eq!(report.commitment.status, CommitmentStatus::Resolved);
    assert_eq!(report.commitment.goal, "监控研究笔记更新并在完成后整理摘要");
    assert!(report.commitment.scratch_json.contains("\"checked\":true"));

    let mut saw_moment = false;
    while let Ok(evt) = rx.try_recv() {
        if matches!(evt, ProactiveEvent::MomentPublished { .. }) {
            saw_moment = true;
        }
    }
    assert!(saw_moment);

    let wf_evt = WorkflowRuntimeEvent::RunCompleted {
        workflow_id: "wf_digest".to_string(),
        workflow_name: "每日竞品研报".to_string(),
        owner_bot_id: Some("777000".to_string()),
        owner_user_id: None,
        target_chat_id: Some(1001),
        deliver_to_chat: true,
        trigger_source: "schedule".to_string(),
        output_summary: "已汇总今日 3 条核心行业动态并附上对比结论。".to_string(),
        report: WorkflowRunReport {
            run_id: "wfrun_1".to_string(),
            workflow_id: "wf_digest".to_string(),
            runtime: FABUSHI_INTERNAL_RUNTIME.to_string(),
            status: WorkflowRunStatus::Completed,
            dry_run: false,
            trigger_source: "schedule".to_string(),
            llm_tokens_used: 0,
            steps_executed: 2,
            steps_skipped: 0,
            steps_replayed_from_checkpoint: 0,
            started_at_ms: Utc::now().timestamp_millis(),
            finished_at_ms: Some(Utc::now().timestamp_millis()),
            duration_ms: 120,
            step_outputs: BTreeMap::new(),
            traces: Vec::new(),
            pending_takeover: None,
            pending_approval_reason: None,
            pending_event_key: None,
            resume_after_ms: None,
            next_run_at_ms: None,
            error: None,
            self_heal_proposal: None,
        },
    };
    let wf_channel = svc.ingest_workflow_event(&wf_evt).expect("ingest wf");
    assert_eq!(wf_channel, DeliveryChannel::ProactiveChat);

    let dream = svc.run_dreaming_now(Some("777000")).await.expect("dreaming");
    assert!(dream.published_moment_id.is_some());

    let quiet_dream = svc.run_dreaming_now(Some("bot_quiet")).await.expect("quiet dream");
    assert!(quiet_dream.published_moment_id.is_none());

    let fb_rows = svc
        .record_feedback(
            "777000",
            Some(&created.id),
            None,
            Some("watch_job"),
            ProactiveFeedbackKind::Dismissed,
            Some(7),
        )
        .expect("record feedback");
    assert!(fb_rows >= 1);
}

#[test]
fn proactive_tools_enforce_trust_boundaries_ownership_and_caps() {
    let (_dir, _db, _sched, _pol, _feed, svc) = make_test_stack();
    let mut catalog = FabushiToolCatalog::new();
    let added = register_proactive_tools_into_catalog(&mut catalog).expect("register tools");
    assert_eq!(added, 5);

    let ctx_a = ProactiveToolContext::new("bot_a", Some("chat_a".to_string()));
    let ctx_b = ProactiveToolContext::new("bot_b", Some("chat_b".to_string()));

    for key in [
        "bot_id",
        "user_id",
        "bypass_quiet_hours",
        "budget_override",
        "auto_approve",
        "allowed_roots",
    ] {
        let mut obj = json!({
            "title": "Spoof Attempt",
            "goal": "Try to bypass host policy",
        });
        obj.as_object_mut()
            .unwrap()
            .insert(key.to_string(), json!(true));
        let res = execute_proactive_tool(&svc, &ctx_a, "fabushi_proactive_schedule", &obj);
        assert!(res.is_err(), "expected trust boundary rejection for `{key}`");
    }

    assert!(
        execute_proactive_tool(
            &svc,
            &ctx_a,
            "fabushi_proactive_schedule",
            &json!({ "title": "Fast", "goal": "Too fast", "interval_secs": 10 })
        )
        .is_err()
    );
    assert!(
        execute_proactive_tool(
            &svc,
            &ctx_a,
            "fabushi_proactive_schedule",
            &json!({ "title": "Loop", "goal": "Too many", "max_checks": 150 })
        )
        .is_err()
    );

    let created = execute_proactive_tool(
        &svc,
        &ctx_a,
        "fabushi_proactive_schedule",
        &json!({
            "title": "Follow up GPU render",
            "goal": "Check when preview finishes",
            "interval_secs": 120,
            "max_checks": 12
        }),
    )
    .expect("schedule ok");
    let cid = created["id"].as_str().expect("id").to_string();
    assert_eq!(created["bot_id"].as_str(), Some("bot_a"));

    assert!(
        execute_proactive_tool(
            &svc,
            &ctx_b,
            "fabushi_proactive_cancel",
            &json!({ "commitment_id": cid })
        )
        .is_err()
    );

    for i in 1..MAX_ACTIVE_COMMITMENTS_PER_BOT {
        execute_proactive_tool(
            &svc,
            &ctx_a,
            "fabushi_proactive_schedule",
            &json!({
                "title": format!("Item {i}"),
                "goal": "Bounded agenda item"
            }),
        )
        .expect("within cap");
    }
    let overflow = execute_proactive_tool(
        &svc,
        &ctx_a,
        "fabushi_proactive_schedule",
        &json!({ "title": "Overflow 33", "goal": "Should exceed cap" }),
    );
    assert!(overflow.is_err());

    let hint = svc.build_butler_system_prompt_hint("bot_a");
    assert!(hint.contains("[FABUSHI_BUTLER_CONTEXT]"));
    assert!(hint.contains("active_commitments=32"));
    assert!(hint.len() < 1_024);
}
