#![cfg(test)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::sync::Barrier;

use crate::engine::runner::ToolExecutor;
use crate::storage::FabushiStateDb;
use crate::workflows::browser_bridge::ExecutionSurface;
use crate::workflows::expr::{
    EvalContext, eval_predicate, extract_path, redact_secrets_in_str, redact_secrets_in_value,
};
use crate::workflows::model::{
    DurableWorkflow, FlowNode, FlowNodeKind, PredicateExpr, RunOp, SelfHealPatchProposal,
    SelfHealPolicy, WorkflowRunStatus,
};
use crate::workflows::runtime::{
    AiStepOutcome, DurableWorkflowEngine, WorkflowAiDriver, WorkflowEngineError,
    WorkflowSecretResolver,
};

struct SlowCountingTool {
    calls: AtomicUsize,
    seen_ids: Mutex<Vec<String>>,
    delay: Duration,
}

#[async_trait]
impl ToolExecutor for SlowCountingTool {
    async fn execute(
        &self,
        _session_id: &str,
        _tool_name: &str,
        args: Value,
    ) -> Result<Value, String> {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(id) = args.get("id").and_then(Value::as_str) {
            self.seen_ids.lock().push(id.to_string());
        }
        Ok(json!({ "dispatched": true }))
    }
}

struct MapSecrets(BTreeMap<String, String>);

impl WorkflowSecretResolver for MapSecrets {
    fn get_secret(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }
}

/// Top-5 Corner #2a regression: 12 concurrent `resume()` callers racing on the same paused run
/// MUST execute downstream side effects EXACTLY ONCE; all other 11 callers MUST deterministically
/// receive `WorkflowEngineError::RunNotResumable`. Also rejects mismatched `workflow_id`.
#[tokio::test]
async fn concurrent_resume_executes_downstream_side_effects_exactly_once() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("wf_race.db")).expect("db"));
    let tool = Arc::new(SlowCountingTool {
        calls: AtomicUsize::new(0),
        seen_ids: Mutex::new(Vec::new()),
        delay: Duration::from_millis(40),
    });
    let engine = Arc::new(DurableWorkflowEngine::new(db).with_tool_executor(tool.clone()));

    let workflow = Arc::new(DurableWorkflow {
        workflow_id: "wf_payout".to_string(),
        name: "Approval Gated Payout".to_string(),
        version: 1,
        description: "Must never execute twice on duplicate approval clicks".to_string(),
        self_heal: SelfHealPolicy::default(),
        nodes: vec![
            FlowNode {
                id: "approve".to_string(),
                title: "Approve".to_string(),
                kind: FlowNodeKind::Approval {
                    reason_template: "Approve transfer {{ $trigger.amount }}".to_string(),
                },
                when: None,
            },
            FlowNode {
                id: "execute_transfer".to_string(),
                title: "Transfer".to_string(),
                kind: FlowNodeKind::Run {
                    max_loop_items: 8,
                    ops: vec![RunOp::ToolCall {
                        tool_name: "payments.send".to_string(),
                        args: json!({ "id": "tx-001", "approved": "{{ $steps.approve.ok }}" }),
                        output_key: Some("tx".to_string()),
                    }],
                },
                when: None,
            },
        ],
    });

    let paused = engine
        .run(&workflow, json!({ "amount": 500 }), ExecutionSurface::Desktop)
        .await
        .expect("pause for approval");
    assert_eq!(paused.status, WorkflowRunStatus::PausedForApproval);

    // Mismatched workflow_id MUST fail loudly without mutating run state!
    let mut wrong_wf = (*workflow).clone();
    wrong_wf.workflow_id = "wf_wrong".to_string();
    let mismatch = engine
        .resume(&wrong_wf, &paused.run_id, json!({ "ok": true }), ExecutionSurface::Desktop)
        .await
        .expect_err("wrong workflow_id must be rejected");
    assert!(matches!(
        mismatch,
        WorkflowEngineError::WorkflowMismatch { .. }
    ));

    // Fire 12 concurrent resume() calls synchronized behind a tokio Barrier.
    let barrier = Arc::new(Barrier::new(12));
    let mut tasks = Vec::new();
    for _ in 0..12 {
        let eng = Arc::clone(&engine);
        let wf = Arc::clone(&workflow);
        let run_id = paused.run_id.clone();
        let b = Arc::clone(&barrier);
        tasks.push(tokio::spawn(async move {
            b.wait().await;
            eng.resume(&wf, &run_id, json!({ "ok": true }), ExecutionSurface::Desktop)
                .await
        }));
    }

    let mut successes = 0usize;
    let mut not_resumable = 0usize;
    for t in tasks {
        match t.await.expect("join") {
            Ok(report) => {
                assert_eq!(report.status, WorkflowRunStatus::Completed);
                successes += 1;
            }
            Err(WorkflowEngineError::RunNotResumable { .. }) => {
                not_resumable += 1;
            }
            Err(other) => panic!("unexpected resume error: {other}"),
        }
    }
    assert_eq!(successes, 1, "exactly one concurrent resume must win");
    assert_eq!(not_resumable, 11);
    assert_eq!(
        tool.calls.load(Ordering::SeqCst),
        1,
        "side-effecting tool executed more than once under concurrent resume!"
    );
}

/// Top-5 Corner #2b regression: 12 concurrent workflow runs calling `RunOp::KvDedupe` on overlapping
/// items MUST emit ZERO duplicate notifications, and corrupt KV state / `max_seen == 0` MUST fail
/// loudly instead of silently resetting dedupe history or growing unboundedly.
#[tokio::test]
async fn concurrent_kv_dedupe_emits_zero_duplicates_and_rejects_corrupt_state() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("wf_dedupe.db")).expect("db"));
    let tool = Arc::new(SlowCountingTool {
        calls: AtomicUsize::new(0),
        seen_ids: Mutex::new(Vec::new()),
        delay: Duration::ZERO,
    });
    let engine = Arc::new(DurableWorkflowEngine::new(Arc::clone(&db)).with_tool_executor(tool.clone()));

    let workflow = Arc::new(DurableWorkflow {
        workflow_id: "wf_alerts".to_string(),
        name: "Concurrent Alert Dedupe".to_string(),
        version: 1,
        description: "Dedupe across concurrent triggers".to_string(),
        self_heal: SelfHealPolicy::default(),
        nodes: vec![FlowNode {
            id: "dedupe_and_send".to_string(),
            title: "Dedupe + Notify".to_string(),
            kind: FlowNodeKind::Run {
                max_loop_items: 32,
                ops: vec![
                    RunOp::KvDedupe {
                        items_expr: "$trigger.events".to_string(),
                        id_path: "id".to_string(),
                        state_key: "seen_alerts".to_string(),
                        max_seen: 100,
                        output_key: "fresh".to_string(),
                    },
                    RunOp::ForEach {
                        items_expr: "$locals.fresh".to_string(),
                        output_key: Some("notified".to_string()),
                        body: vec![RunOp::ToolCall {
                            tool_name: "notify".to_string(),
                            args: json!({ "id": "{{ $item.id }}" }),
                            output_key: None,
                        }],
                    },
                ],
            },
            when: None,
        }],
    });

    let barrier = Arc::new(Barrier::new(12));
    let mut tasks = Vec::new();
    for worker in 0..12usize {
        let eng = Arc::clone(&engine);
        let wf = Arc::clone(&workflow);
        let b = Arc::clone(&barrier);
        tasks.push(tokio::spawn(async move {
            // Every worker sees shared events ("shared-0".."shared-4") plus its own unique event.
            let payload = json!({
                "events": [
                    { "id": "shared-0" },
                    { "id": "shared-1" },
                    { "id": "shared-2" },
                    { "id": "shared-3" },
                    { "id": "shared-4" },
                    { "id": format!("unique-{worker}") },
                ]
            });
            b.wait().await;
            eng.run(&wf, payload, ExecutionSurface::Desktop)
                .await
                .expect("run ok")
        }));
    }

    for t in tasks {
        let rep = t.await.expect("join");
        assert_eq!(rep.status, WorkflowRunStatus::Completed);
    }

    // Total unique IDs = 5 shared + 12 unique = 17. Every single one must fire ONCE!
    let mut fired = tool.seen_ids.lock().clone();
    fired.sort();
    let total_fired = fired.len();
    fired.dedup();
    assert_eq!(
        total_fired, 17,
        "concurrent KvDedupe emitted duplicate notifications!"
    );
    assert_eq!(fired.len(), 17, "concurrent KvDedupe lost unseen items!");

    // Corrupt persisted KvDedupe value (object instead of Vec<String>) MUST fail loudly, NOT reset!
    engine
        .state_store()
        .kv_set("wf_alerts", "seen_alerts", &json!({"corrupted": true}))
        .expect("plant corrupt type");
    let failed_corrupt = engine
        .run(
            &workflow,
            json!({ "events": [{ "id": "shared-0" }] }),
            ExecutionSurface::Desktop,
        )
        .await
        .expect("run report");
    assert_eq!(failed_corrupt.status, WorkflowRunStatus::Failed);
    assert!(
        failed_corrupt
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("corrupt KvDedupe state")
    );

    // Corrupt raw JSON in kv_state MUST fail kv_snapshot loudly instead of silently vanishing!
    db.kv_set("wf:kv:wf_corrupt:cursor", "{not-valid-json")
        .expect("inject raw corrupt json");
    assert!(
        engine.state_store().kv_snapshot("wf_corrupt").is_err(),
        "kv_snapshot must fail loudly on corrupt JSON"
    );

    // max_seen == 0 MUST fail loudly instead of growing unboundedly.
    assert!(
        engine
            .state_store()
            .kv_dedupe_atomic("wf_zero", "seen", &["a".to_string()], 0)
            .is_err()
    );
}

/// Top-5 Corner #2c regression: Sleep `u64::MAX` sign-wrap, indexed root path `$locals.items[0].title`,
/// non-finite float guards, longest-first secret redaction + key redaction, nested `ForEach` budget,
/// and `self_heal.max_attempts == 0` enforcement.
#[tokio::test]
async fn sleep_sign_wrap_indexed_paths_secret_redaction_and_foreach_budgets_are_hardened() {
    // 1. Indexed head-segment resolution (`$locals.items[0].title`, `$kv.seen[1]`, `$steps.s[0]`).
    let locals = BTreeMap::from([(
        "items".to_string(),
        json!([{ "title": "First" }, { "title": "Second" }]),
    )]);
    let kv = BTreeMap::from([("seen".to_string(), json!(["id-a", "id-b"]))]);
    let steps = BTreeMap::from([("s".to_string(), json!([{ "id": 99 }]))]);
    let trigger = json!({});
    let no_secrets = |_: &str| None;
    let ctx = EvalContext {
        trigger: &trigger,
        steps: &steps,
        locals: &locals,
        kv: &kv,
        item: None,
        secret_resolver: &no_secrets,
    };
    let mut touched = Vec::new();
    assert_eq!(
        extract_path("$locals.items[0].title", &ctx, &mut touched),
        Some(json!("First"))
    );
    assert_eq!(
        extract_path("$kv.seen[1]", &ctx, &mut touched),
        Some(json!("id-b"))
    );
    assert_eq!(
        extract_path("$steps.s[0].id", &ctx, &mut touched),
        Some(json!(99))
    );

    // Non-finite floats ("inf", "NaN") must NOT satisfy numeric Gt/Lt predicates.
    assert!(!eval_predicate(
        &PredicateExpr::Gt {
            left: json!("inf"),
            right: json!(1_000_000)
        },
        &ctx
    ));
    assert!(!eval_predicate(
        &PredicateExpr::Lt {
            left: json!("-inf"),
            right: json!(0)
        },
        &ctx
    ));

    // Deeply nested PredicateExpr::Not (200 levels) must terminate cleanly without stack overflow.
    let mut deep_pred = PredicateExpr::NonEmpty { value: json!("x") };
    for _ in 0..200 {
        deep_pred = PredicateExpr::Not {
            inner: Box::new(deep_pred),
        };
    }
    let _ = eval_predicate(&deep_pred, &ctx);

    // 2. Overlapping secret redaction (shorter before longer) + object key redaction.
    let secrets = vec!["sk_abc".to_string(), "sk_abcdef_9999".to_string()];
    let redacted_str = redact_secrets_in_str("hdr=sk_abcdef_9999", &secrets);
    assert_eq!(redacted_str, "hdr=[REDACTED_SECRET]");
    assert!(!redacted_str.contains("def_9999"));
    let redacted_val = redact_secrets_in_value(
        &json!({ "key_sk_abcdef_9999": "val_sk_abcdef_9999" }),
        &secrets,
    );
    assert!(!redacted_val.to_string().contains("sk_abc"));
    assert!(!redacted_val.to_string().contains("9999"));

    // 3. Sleep duration_ms = u64::MAX must NEVER wrap to a negative/past timestamp!
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("wf_sleep.db")).expect("db"));
    let mut secret_map = BTreeMap::new();
    secret_map.insert("tok".to_string(), "sec_SUPER_PRIVATE_XYZ".to_string());

    struct CountingAi(AtomicUsize);
    #[async_trait]
    impl WorkflowAiDriver for CountingAi {
        async fn run_ai_step(
            &self,
            _p: &str,
            _m: Option<&str>,
            _t: Option<u32>,
        ) -> Result<AiStepOutcome, String> {
            Ok(AiStepOutcome {
                output: json!({}),
                tokens_used: 10,
            })
        }
        async fn propose_self_heal_patch(
            &self,
            _w: &DurableWorkflow,
            _n: &FlowNode,
            _e: &str,
        ) -> Result<SelfHealPatchProposal, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err("should never be called when max_attempts == 0".to_string())
        }
    }
    let ai = Arc::new(CountingAi(AtomicUsize::new(0)));
    let engine = DurableWorkflowEngine::new(db)
        .with_secret_resolver(Arc::new(MapSecrets(secret_map)))
        .with_ai_driver(ai.clone());

    let before_ms = Utc::now().timestamp_millis();
    let sleep_wf = DurableWorkflow {
        workflow_id: "wf_sleep_max".to_string(),
        name: "Max Sleep".to_string(),
        version: 1,
        description: String::new(),
        self_heal: SelfHealPolicy::default(),
        nodes: vec![FlowNode {
            id: "sleep".to_string(),
            title: "Sleep".to_string(),
            kind: FlowNodeKind::Run {
                max_loop_items: 4,
                ops: vec![RunOp::Sleep {
                    duration_ms: u64::MAX,
                }],
            },
            when: None,
        }],
    };
    let slept = engine
        .run(&sleep_wf, json!({}), ExecutionSurface::Desktop)
        .await
        .expect("sleep run");
    assert_eq!(slept.status, WorkflowRunStatus::PausedForSleep);
    assert!(
        slept.resume_after_ms.expect("resume_after_ms") > before_ms,
        "u64::MAX sleep duration wrapped into the past!"
    );

    // 4. WaitEvent redacts secrets AND nested ForEach depth > 16 fails loudly AND max_attempts == 0 spends 0 AI calls.
    let wait_wf = DurableWorkflow {
        workflow_id: "wf_wait_secret".to_string(),
        name: "Wait Secret".to_string(),
        version: 1,
        description: String::new(),
        self_heal: SelfHealPolicy::default(),
        nodes: vec![FlowNode {
            id: "wait".to_string(),
            title: "Wait".to_string(),
            kind: FlowNodeKind::Run {
                max_loop_items: 4,
                ops: vec![RunOp::WaitEvent {
                    event_key: "cb:{{ $secrets.tok }}".to_string(),
                }],
            },
            when: None,
        }],
    };
    let waited = engine
        .run(&wait_wf, json!({}), ExecutionSurface::Desktop)
        .await
        .expect("wait run");
    assert_eq!(waited.status, WorkflowRunStatus::PausedForEvent);
    let key = waited.pending_event_key.expect("event key");
    assert!(!key.contains("sec_SUPER_PRIVATE_XYZ"));
    assert!(key.contains("[REDACTED_SECRET]"));

    // Build 18-deep nested ForEach (exceeds MAX_FOREACH_DEPTH = 16) with self_heal.max_attempts == 0.
    let mut nested_op = RunOp::Transform {
        value: json!(1),
        output_key: None,
    };
    for _ in 0..18 {
        nested_op = RunOp::ForEach {
            items_expr: "$trigger.one".to_string(),
            body: vec![nested_op],
            output_key: None,
        };
    }
    let nested_wf = DurableWorkflow {
        workflow_id: "wf_nested_foreach".to_string(),
        name: "Nested ForEach".to_string(),
        version: 1,
        description: String::new(),
        self_heal: SelfHealPolicy {
            enabled: true,
            require_approval: true,
            max_attempts: 0,
        },
        nodes: vec![FlowNode {
            id: "loop".to_string(),
            title: "Loop".to_string(),
            kind: FlowNodeKind::Run {
                max_loop_items: 4,
                ops: vec![nested_op],
            },
            when: None,
        }],
    };
    let failed_loop = engine
        .run(&nested_wf, json!({ "one": [1] }), ExecutionSurface::Desktop)
        .await
        .expect("nested loop report");
    assert_eq!(failed_loop.status, WorkflowRunStatus::Failed);
    assert!(
        failed_loop
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("nesting depth exceeded")
    );
    assert_eq!(
        ai.0.load(Ordering::SeqCst),
        0,
        "self_heal.max_attempts == 0 must not call AI driver"
    );
}
