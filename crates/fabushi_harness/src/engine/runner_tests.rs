use super::*;
use crate::engine::dag::DagTaskSpec;
use crate::runtime_core::{Delivery, StepTiming};
use crate::tools::catalog::{ToolDefinition, ToolExposureTier, ToolSource};
use crate::workspace::WorkspaceLeaseKind;
use std::process::Command;

struct EchoToolExecutor;

#[async_trait]
impl ToolExecutor for EchoToolExecutor {
    async fn execute(
        &self,
        _session_id: &str,
        tool_name: &str,
        args: Value,
    ) -> Result<Value, String> {
        Ok(json!({ "executed": tool_name, "args": args }))
    }
}

struct DiamondDagWorker;

#[async_trait]
impl DagWorkerExecutor for DiamondDagWorker {
    async fn execute_node(&self, ctx: &DagWorkerContext) -> Result<Value, String> {
        if ctx.task.requires_write {
            assert!(
                matches!(
                    ctx.workspace_lease.kind(),
                    WorkspaceLeaseKind::GitWorktree { .. }
                ),
                "write task must receive an isolated GitWorktree lease"
            );
            let marker = ctx
                .workspace_lease
                .working_dir()
                .join(format!("{}.txt", ctx.task.task_id));
            std::fs::write(&marker, format!("gen={}", ctx.consumer_generation))
                .map_err(|e| e.to_string())?;
        } else {
            assert!(
                matches!(
                    ctx.workspace_lease.kind(),
                    WorkspaceLeaseKind::ReadOnlyInherit { .. }
                ),
                "read-only task must receive ReadOnlyInherit lease"
            );
        }
        Ok(json!({
            "task_id": ctx.task.task_id,
            "working_dir": ctx.workspace_lease.working_dir().to_string_lossy(),
            "dep_count": ctx.dependency_outputs.len(),
        }))
    }
}

fn init_git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp repo");
    for args in [
        vec!["init"],
        vec!["config", "user.email", "engine@fabushi.local"],
        vec!["config", "user.name", "Fabushi Engine"],
    ] {
        let status = Command::new("git")
            .current_dir(dir.path())
            .args(&args)
            .status()
            .expect("git cmd");
        assert!(status.success());
    }
    std::fs::write(dir.path().join("README.md"), "# Engine Test\n").expect("write");
    assert!(
        Command::new("git")
            .current_dir(dir.path())
            .args(["add", "."])
            .status()
            .expect("add")
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(dir.path())
            .args(["commit", "-m", "init"])
            .status()
            .expect("commit")
            .success()
    );
    dir
}

#[tokio::test]
async fn engine_integrates_opencode_core_and_progressive_tool_discovery() {
    let wt_dir = tempfile::tempdir().expect("wt");
    let mut catalog = FabushiToolCatalog::new();
    catalog
        .register(ToolDefinition {
            name: "sql_migrate".into(),
            short_summary: "Run database schema migration".into(),
            description: "Executes pending SQLite schema migrations safely".into(),
            parameters_schema: json!({"type": "object", "properties": {"version": {"type": "integer"}}}),
            tags: vec!["sql".into(), "database".into()],
            tier: ToolExposureTier::Deferred,
            source: ToolSource::Builtin,
            concurrency_safe: false,
        })
        .expect("register");

    let approvals = Arc::new(ApprovalLedger::new());
    let engine = FabushiAgentEngine::new(catalog, Arc::clone(&approvals), wt_dir.path());

    // 1. opencode_core Attempt + QueueMachine + LineReveal + TurnTpsCalculator integration.
    let _ticket = engine.start_session_turn(
        "sess-1",
        RunSignals {
            thinking: true,
            ..Default::default()
        },
    );
    let tps = engine.with_session("sess-1", |ctx| {
        let effects = ctx.enqueue_prompt("p1", "Follow up", Delivery::Queue, 1_000);
        assert!(!effects.is_empty());
        let attempt = ctx.queue.current_attempt();
        ctx.confirm_queue_mutation(attempt);
        assert_eq!(ctx.queue.items().len(), 1);

        ctx.reveal.start_message("msg-1", "", false);
        let _ = ctx.push_stream_delta("Hello **Fabushi**", 50.0);
        ctx.reveal.finish();
        assert_eq!(ctx.reveal.tick(100.0), "Hello **Fabushi**");

        ctx.step_timings.push(StepTiming {
            output_tokens: 100,
            first_token_ms: Some(1_000),
            streamed_ms: Some(3_000),
            finished: true,
        });
        ctx.compute_turn_tps()
    });
    assert!((tps.expect("tps") - 50.0).abs() < 1e-6);

    // 2. Progressive two-tier tool discovery: initially deferred, hydrated after tool_describe.
    let before = engine.build_session_tool_payload("sess-1");
    assert!(
        !before
            .direct_schemas
            .iter()
            .any(|s| s.name == "sql_migrate")
    );

    let exec = EchoToolExecutor;
    let search_out = engine
        .dispatch_tool_call(
            "sess-1",
            META_TOOL_SEARCH,
            &json!({"query": "database migration"}),
            false,
            &exec,
        )
        .await
        .expect("search");
    assert_eq!(search_out.result["hits"][0]["name"], "sql_migrate");

    let desc_out = engine
        .dispatch_tool_call(
            "sess-1",
            META_TOOL_DESCRIBE,
            &json!({"name": "sql_migrate"}),
            false,
            &exec,
        )
        .await
        .expect("describe");
    assert_eq!(desc_out.hydrated_tool.as_deref(), Some("sql_migrate"));

    let after = engine.build_session_tool_payload("sess-1");
    assert!(after.direct_schemas.iter().any(|s| s.name == "sql_migrate"));

    // 3. tool_call requires approval when gated, then succeeds once approved.
    let call_args =
        json!({"name": "sql_migrate", "arguments": {"version": 2}, "approveNode": true});
    assert!(matches!(
        engine
            .dispatch_tool_call("sess-1", META_TOOL_CALL, &call_args, true, &exec)
            .await,
        Err(EngineError::ApprovalRequired { .. })
    ));
    approvals.grant_once("sess-1", "sql_migrate", &json!({"version": 2}));
    let call_out = engine
        .dispatch_tool_call("sess-1", META_TOOL_CALL, &call_args, true, &exec)
        .await
        .expect("approved call");
    assert_eq!(call_out.result["executed"], "sql_migrate");
    assert_eq!(
        call_out.stripped_trust_fields,
        vec!["approveNode".to_string()]
    );
}

#[tokio::test]
async fn diamond_dag_executes_with_isolated_git_worktrees_and_mailbox() {
    let repo = init_git_repo();
    let wt_root = tempfile::tempdir().expect("wt root");
    let engine = FabushiAgentEngine::new(
        FabushiToolCatalog::new(),
        Arc::new(ApprovalLedger::new()),
        wt_root.path(),
    );
    let root_cap = CapabilityToken::new_root(["read", "write"], 3, false, None, repo.path());

    let specs = vec![
        DagTaskSpec {
            task_id: "inspect".into(),
            title: "Read repo".into(),
            dependencies: vec![],
            requires_write: false,
            preferred_branch: None,
            payload: Value::Null,
        },
        DagTaskSpec {
            task_id: "writer-a".into(),
            title: "Edit branch A".into(),
            dependencies: vec!["inspect".into()],
            requires_write: true,
            preferred_branch: None,
            payload: Value::Null,
        },
        DagTaskSpec {
            task_id: "writer-b".into(),
            title: "Edit branch B".into(),
            dependencies: vec!["inspect".into()],
            requires_write: true,
            preferred_branch: None,
            payload: Value::Null,
        },
        DagTaskSpec {
            task_id: "verify".into(),
            title: "Verify combined".into(),
            dependencies: vec!["writer-a".into(), "writer-b".into()],
            requires_write: false,
            preferred_branch: None,
            payload: Value::Null,
        },
    ];

    let report = engine
        .run_dag(
            "dag-diamond",
            specs,
            &root_cap,
            repo.path(),
            Arc::new(DiamondDagWorker),
        )
        .await
        .expect("run dag");

    assert_eq!(report.node_statuses.len(), 4);
    assert!(
        report
            .node_statuses
            .values()
            .all(|&s| s == DagTaskStatus::Completed)
    );
    assert_eq!(report.node_outputs["verify"]["dep_count"], 2);
    // Parallel write tasks received distinct isolated worktree paths.
    assert_ne!(
        report.node_outputs["writer-a"]["working_dir"],
        report.node_outputs["writer-b"]["working_dir"]
    );
    assert_eq!(report.mailbox_messages.len(), 4);
}

struct SecretLeakingToolExecutor;

#[async_trait]
impl ToolExecutor for SecretLeakingToolExecutor {
    async fn execute(
        &self,
        _session_id: &str,
        _tool_name: &str,
        _args: Value,
    ) -> Result<Value, String> {
        Err("upstream rejected Authorization: Bearer sk-live-supersecret999999".into())
    }
}

struct PanickingDagWorker;

#[async_trait]
impl DagWorkerExecutor for PanickingDagWorker {
    async fn execute_node(&self, _ctx: &DagWorkerContext) -> Result<Value, String> {
        panic!("simulated worker panic");
    }
}

#[tokio::test]
async fn dispatch_tool_call_fails_fast_with_actionable_errors_and_redacts_secrets() {
    let wt_dir = tempfile::tempdir().expect("wt");
    let mut catalog = FabushiToolCatalog::new();
    catalog
        .register(ToolDefinition {
            name: "ping".into(),
            short_summary: "Ping".into(),
            description: "Ping tool".into(),
            parameters_schema: json!({"type": "object"}),
            tags: vec![],
            tier: ToolExposureTier::DirectCore,
            source: ToolSource::Builtin,
            concurrency_safe: true,
        })
        .expect("register");
    let engine = FabushiAgentEngine::new(catalog, Arc::new(ApprovalLedger::new()), wt_dir.path());
    let exec = EchoToolExecutor;

    // Empty session_id fails at step 1 with Fix hint.
    let err = engine
        .dispatch_tool_call("   ", META_TOOL_SEARCH, &json!({"query": "ping"}), false, &exec)
        .await
        .expect_err("empty session_id must fail");
    assert_eq!(err.error_code(), "engine_invalid_arguments");
    assert!(err.to_string().contains("session_id") && err.to_string().contains("Fix:"));

    // Non-object tool_search payload reports exact JSON type received.
    let err = engine
        .dispatch_tool_call("sess-1", META_TOOL_SEARCH, &json!("raw string"), false, &exec)
        .await
        .expect_err("non-object search args must fail");
    assert!(err.to_string().contains("string") && err.to_string().contains("Fix:"));

    // Zero limit fails fast instead of silently clamping.
    let err = engine
        .dispatch_tool_call(
            "sess-1",
            META_TOOL_SEARCH,
            &json!({"query": "ping", "limit": 0}),
            false,
            &exec,
        )
        .await
        .expect_err("limit=0 must fail");
    assert!(err.to_string().contains("limit") && err.to_string().contains("1..=20"));

    // Non-object `arguments` in tool_call fails fast.
    let err = engine
        .dispatch_tool_call(
            "sess-1",
            META_TOOL_CALL,
            &json!({"name": "ping", "arguments": "not-an-object"}),
            false,
            &exec,
        )
        .await
        .expect_err("string arguments must fail");
    assert!(err.to_string().contains("string") && err.to_string().contains("tool_describe"));

    // Concrete tool errors redact embedded secrets before returning/logging.
    let leak_exec = SecretLeakingToolExecutor;
    let err = engine
        .dispatch_tool_call("sess-1", "ping", &json!({}), false, &leak_exec)
        .await
        .expect_err("must fail");
    let msg = err.to_string();
    assert!(!msg.contains("sk-live-supersecret999999"), "secret leaked: {msg}");
    assert!(msg.contains("[REDACTED]"), "expected redaction marker: {msg}");
}

#[tokio::test]
async fn run_dag_rejects_missing_workspace_and_records_worker_panic_cleanly() {
    let wt_root = tempfile::tempdir().expect("wt");
    let ws = tempfile::tempdir().expect("ws");
    let engine = FabushiAgentEngine::new(
        FabushiToolCatalog::new(),
        Arc::new(ApprovalLedger::new()),
        wt_root.path(),
    );
    let cap = CapabilityToken::new_root(["read"], 2, false, None, ws.path());

    // Step-1 fail-fast on non-existent workspace_root.
    let missing_dir = ws.path().join("does-not-exist");
    let err = engine
        .run_dag("run-bad-ws", vec![], &cap, &missing_dir, Arc::new(DiamondDagWorker))
        .await
        .expect_err("missing workspace_root must fail fast");
    assert!(err.to_string().contains("workspace_root") && err.to_string().contains("Fix:"));

    // Empty run_id rejected at step 1.
    let err = engine
        .run_dag("   ", vec![], &cap, ws.path(), Arc::new(DiamondDagWorker))
        .await
        .expect_err("empty run_id must fail fast");
    assert_eq!(err.error_code(), "engine_dag_error");

    // Panicking worker cancels remaining nodes and surfaces `_runtime` error.
    let specs = vec![
        DagTaskSpec {
            task_id: "boom".into(),
            title: "Will panic".into(),
            dependencies: vec![],
            requires_write: false,
            preferred_branch: None,
            payload: Value::Null,
        },
        DagTaskSpec {
            task_id: "downstream".into(),
            title: "Blocked".into(),
            dependencies: vec!["boom".into()],
            requires_write: false,
            preferred_branch: None,
            payload: Value::Null,
        },
    ];
    let report = engine
        .run_dag("run-panic", specs, &cap, ws.path(), Arc::new(PanickingDagWorker))
        .await
        .expect("panic yields structured failed report");
    assert!(report.node_errors.contains_key("_runtime"));
    assert_eq!(report.node_statuses["downstream"], DagTaskStatus::Cancelled);
}
