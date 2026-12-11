#![cfg(test)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use bot_browser::script_app::{AutomationScriptApp, SCRIPT_APP_SCHEMA_VERSION, ScriptStep};
use chrono::Utc;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::tempdir;

use crate::engine::runner::ToolExecutor;
use crate::scheduler::{JobExecutionContext, JobExecutor, MisfirePolicy, ScheduleSpec};
use crate::storage::FabushiStateDb;
use crate::workflows::backends::SafeWorkflowHttpClient;
use crate::workflows::browser_bridge::{
    BrowserRunOutcome, BrowserRunRequest, WorkflowBrowserBackend,
};
use crate::workflows::model::{
    DurableWorkflow, FABUSHI_INTERNAL_RUNTIME, FlowNode, FlowNodeKind, NodeErrorPolicy,
    ResumeDecision, RunOp, SelfHealPatchProposal, SelfHealPolicy, TakeoverRequest,
    WorkflowExecutionMode, WorkflowRunState, WorkflowRunStatus,
};
use crate::workflows::runtime::{AiStepOutcome, WorkflowAiDriver, WorkflowHttpClient};
use crate::workflows::scheduler_bridge::WorkflowSchedulerAdapter;
use crate::workflows::service::{
    CreateWorkflowInput, FabushiWorkflowService, QuickBrowserWorkflowRequest,
    QuickScriptWorkflowRequest, UpdateWorkflowInput, WorkflowEventSink, WorkflowRuntimeEvent,
    WorkflowServiceError,
};
use crate::workflows::validator::validate_workflow;

struct RecordingSink {
    events: Mutex<Vec<WorkflowRuntimeEvent>>,
}

impl RecordingSink {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }
}

impl WorkflowEventSink for RecordingSink {
    fn on_event(&self, event: WorkflowRuntimeEvent) {
        self.events.lock().push(event);
    }
}

struct TaxPortalBrowserMock {
    seen_requests: Mutex<Vec<BrowserRunRequest>>,
}

impl TaxPortalBrowserMock {
    fn new() -> Self {
        Self {
            seen_requests: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl WorkflowBrowserBackend for TaxPortalBrowserMock {
    async fn run_script(&self, req: &BrowserRunRequest) -> Result<BrowserRunOutcome, String> {
        self.seen_requests.lock().push(req.clone());
        if req.start_step_index == 0 {
            return Ok(BrowserRunOutcome::HumanCheckpointRequired(TakeoverRequest {
                run_id: req.run_id.clone(),
                node_id: req.node_id.clone(),
                reason: "Tax portal requires QR/SMS login verification".to_string(),
                page_url: Some("https://etax.example.gov/login".to_string()),
                remote_stream_hint: None,
                checkpoint_kind: Some("auth_required".to_string()),
                screenshot_path: Some("/tmp/tax_login.png".to_string()),
                step_index: Some(1),
            }));
        }
        Ok(BrowserRunOutcome::Completed {
            route: req.route,
            extracted: json!({
                "filing_receipt": "TAX-2027-01-OK",
                "resumed_from_step": req.start_step_index,
                "session_namespace": req.session_namespace,
            }),
            final_url: Some("https://etax.example.gov/receipt".to_string()),
            step_traces: vec![json!({ "step": req.start_step_index, "status": "ok" })],
            screenshot_path: Some("/tmp/tax_receipt.png".to_string()),
            host_facts: Some(json!({ "origin": "https://etax.example.gov" })),
        })
    }
}

fn sample_tax_browser_app() -> AutomationScriptApp {
    AutomationScriptApp {
        schema_version: SCRIPT_APP_SCHEMA_VERSION,
        app_id: "app_monthly_tax".to_string(),
        slug: "monthly-tax-filing".to_string(),
        name: "Monthly Tax Filing".to_string(),
        version: "1.0.0".to_string(),
        description: "Deterministic monthly tax filing web script".to_string(),
        category: "finance".to_string(),
        target_domains: vec!["etax.example.gov".to_string()],
        parameters: vec![],
        steps: vec![
            ScriptStep::Navigate {
                url_template: "https://etax.example.gov/login".to_string(),
            },
            ScriptStep::Navigate {
                url_template: "https://etax.example.gov/file".to_string(),
            },
        ],
        required_capabilities: vec![],
        author_id: None,
        source_trace_summary: None,
    }
}

#[tokio::test]
async fn managed_inline_script_workflow_runs_dry_and_live_at_zero_tokens_with_0600_perms() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("db"));
    let workflows_root = dir.path().join("workflows");
    let sink = Arc::new(RecordingSink::new());
    let svc = FabushiWorkflowService::new(db, &workflows_root).with_event_sink(sink.clone());

    let monthly_schedule = ScheduleSpec::Cron {
        expression: "0 9 1 * *".to_string(),
        timezone: Some("Asia/Shanghai".to_string()),
    };

    let created = svc
        .create_quick_script_workflow(QuickScriptWorkflowRequest {
            workflow_id: Some("wf_monthly_tax_script".to_string()),
            name: "Monthly Tax Pure Script".to_string(),
            description: "Runs purely inside Fabushi with 0 LLM tokens".to_string(),
            owner_bot_id: Some("bot_tax".to_string()),
            owner_user_id: Some("user_1".to_string()),
            target_chat_id: None,
            deliver_to_chat: false,
            interpreter: Some("sh".to_string()),
            inline_script: Some(
                "echo \"WF=$FABUSHI_WORKFLOW_ID DRY=$FABUSHI_WORKFLOW_DRY_RUN PWD=$(pwd)\"\n"
                    .to_string(),
            ),
            program: None,
            args: vec![],
            cwd: None,
            env: BTreeMap::new(),
            timeout_secs: Some(15),
            schedule: Some(monthly_schedule),
            misfire_policy: MisfirePolicy::RunOnceOnWake {
                misfire_grace_secs: None,
            },
            enabled: true,
        })
        .expect("create workflow");
    assert_eq!(created.version, 1);
    assert_eq!(created.mode, WorkflowExecutionMode::ZeroTokenScript);

    // Verify materialized script exists under managed directory with 0600 permissions.
    let script_path = workflows_root
        .join("wf_monthly_tax_script")
        .join("scripts")
        .join("run_script.sh");
    assert!(script_path.is_file(), "managed script must be materialized on create");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&script_path)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "managed script must enforce 0600 perms");
    }

    // Dry-run test-run ("试跑"): MUST execute real script, set DRY=1, runtime=fabushi_internal, 0 LLM tokens!
    let dry_report = svc
        .run_workflow_now("wf_monthly_tax_script", true, json!({}))
        .await
        .expect("dry run");
    assert_eq!(dry_report.runtime, FABUSHI_INTERNAL_RUNTIME);
    assert_eq!(dry_report.status, WorkflowRunStatus::Completed);
    assert_eq!(dry_report.llm_tokens_used, 0);
    assert!(dry_report.dry_run);
    assert!(dry_report.next_run_at_ms.is_some());
    let dry_stdout = dry_report.step_outputs["run_script"]["script"]["stdout"]
        .as_str()
        .expect("stdout");
    assert!(dry_stdout.contains("WF=wf_monthly_tax_script"));
    assert!(dry_stdout.contains("DRY=1"));
    assert!(!dry_stdout.contains("PWD=/\n"), "workdir must never default to /");

    // Live run: DRY=0 and trace captures exit_code=0 & stdout_preview.
    let live_report = svc
        .run_workflow_now("wf_monthly_tax_script", false, json!({}))
        .await
        .expect("live run");
    assert_eq!(live_report.status, WorkflowRunStatus::Completed);
    assert_eq!(live_report.llm_tokens_used, 0);
    assert!(!live_report.dry_run);
    let run_trace = live_report
        .traces
        .iter()
        .find(|t| t.node_id == "run_script")
        .expect("run_script trace");
    assert_eq!(run_trace.exit_code, Some(0));
    assert!(run_trace.stdout_preview.as_deref().unwrap().contains("DRY=0"));

    // Verify runs persisted in indexed workflow_runs and event sink received both completions.
    let runs = svc
        .list_runs(Some("wf_monthly_tax_script"), 10)
        .expect("list runs");
    assert_eq!(runs.len(), 2);
    assert_eq!(sink.events.lock().len(), 2);
}

#[test]
fn validator_rejects_external_os_schedulers_dag_cycles_and_ai_in_zero_token_mode() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("val.db")).expect("db"));
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows"));

    // 1. launchctl / LaunchAgents MUST be rejected fail-closed!
    for bad_script in [
        "launchctl load ~/Library/LaunchAgents/com.tax.plist",
        "crontab -l | { cat; echo '0 9 1 * * /tmp/tax.sh'; } | crontab -",
        "schtasks /create /tn MonthlyTax /tr C:\\tax.py /sc MONTHLY",
        "systemd-run --on-calendar=monthly /usr/bin/python3 /tmp/tax.py",
    ] {
        let err = svc
            .create_quick_script_workflow(QuickScriptWorkflowRequest {
                workflow_id: Some("wf_bad_external".to_string()),
                name: "Bad External Timer".to_string(),
                description: String::new(),
                owner_bot_id: None,
                owner_user_id: None,
                target_chat_id: None,
                deliver_to_chat: false,
                interpreter: Some("sh".to_string()),
                inline_script: Some(bad_script.to_string()),
                program: None,
                args: vec![],
                cwd: None,
                env: BTreeMap::new(),
                timeout_secs: None,
                schedule: None,
                misfire_policy: MisfirePolicy::default(),
                enabled: true,
            })
            .expect_err("must reject external OS scheduler script");
        match err {
            WorkflowServiceError::Validation(msg) => {
                assert!(
                    msg.contains("external_os_scheduler_forbidden")
                        && msg.contains("internal `schedule`"),
                    "unexpected message: {msg}"
                );
            }
            other => panic!("expected Validation error, got {other:?}"),
        }
    }

    // 2. DAG cycle MUST be rejected.
    let mut n1 = FlowNode::new(
        "a",
        "A",
        FlowNodeKind::Trigger {
            source: "manual".to_string(),
        },
    );
    n1.depends_on = vec!["b".to_string()];
    let mut n2 = FlowNode::new(
        "b",
        "B",
        FlowNodeKind::Run {
            ops: vec![RunOp::Transform {
                value: json!(1),
                output_key: None,
            }],
            max_loop_items: 8,
        },
    );
    n2.depends_on = vec!["a".to_string()];
    let cyclic = DurableWorkflow {
        workflow_id: "wf_cycle".to_string(),
        name: "Cyclic".to_string(),
        version: 1,
        description: String::new(),
        nodes: vec![n1, n2],
        self_heal: SelfHealPolicy::default(),
    };
    let report = validate_workflow(&cyclic, WorkflowExecutionMode::ZeroTokenWorkflow, None);
    assert!(!report.valid);
    assert!(report.issues.iter().any(|i| i.code == "dag_cycle_detected"));

    // 3. AiStep inside ZeroTokenWorkflow MUST be rejected.
    let ai_wf = DurableWorkflow {
        workflow_id: "wf_ai_leak".to_string(),
        name: "AI Leak".to_string(),
        version: 1,
        description: String::new(),
        nodes: vec![FlowNode::new(
            "ai",
            "AI",
            FlowNodeKind::AiStep {
                prompt_template: "summarize".to_string(),
                model: None,
                max_tokens: None,
                bound_plugin_app_ids: Vec::new(),
                bound_plugin_automation_id: None,
            },
        )],
        self_heal: SelfHealPolicy::default(),
    };
    let ai_report = validate_workflow(&ai_wf, WorkflowExecutionMode::ZeroTokenWorkflow, None);
    assert!(!ai_report.valid);
    assert!(
        ai_report
            .issues
            .iter()
            .any(|i| i.code == "ai_step_in_zero_token_mode")
    );
}

#[tokio::test]
async fn browser_workflow_pauses_on_auth_checkpoint_resumes_from_step_and_supports_pause_resume() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("browser_wf.db")).expect("db"));
    let browser = Arc::new(TaxPortalBrowserMock::new());
    let sink = Arc::new(RecordingSink::new());
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows"))
        .with_browser_backend(browser.clone())
        .with_event_sink(sink.clone());

    let rec = svc
        .create_browser_script_workflow(QuickBrowserWorkflowRequest {
            workflow_id: Some("wf_tax_portal".to_string()),
            name: "Monthly Tax Portal".to_string(),
            description: "Logs into tax portal inside Fabushi CEF browser".to_string(),
            owner_bot_id: Some("bot_tax".to_string()),
            owner_user_id: Some("user_1".to_string()),
            target_chat_id: None,
            deliver_to_chat: false,
            app: sample_tax_browser_app(),
            params: BTreeMap::from([("company".to_string(), "ACME".to_string())]),
            session_namespace: Some("tax_acme".to_string()),
            schedule: Some(ScheduleSpec::Cron {
                expression: "0 9 1 * *".to_string(),
                timezone: Some("Asia/Shanghai".to_string()),
            }),
            misfire_policy: MisfirePolicy::default(),
            enabled: true,
        })
        .expect("create browser workflow");
    assert_eq!(rec.workflow_id, "wf_tax_portal");

    // 1. Run now -> hits auth_required checkpoint at step 1, emits CheckpointRequired event.
    let paused = svc
        .run_workflow_now("wf_tax_portal", false, json!({}))
        .await
        .expect("run paused");
    assert_eq!(paused.status, WorkflowRunStatus::PausedForTakeover);
    assert_eq!(paused.llm_tokens_used, 0);
    let takeover = paused.pending_takeover.as_ref().expect("takeover");
    assert_eq!(takeover.checkpoint_kind.as_deref(), Some("auth_required"));
    assert_eq!(takeover.step_index, Some(1));
    assert!(matches!(
        sink.events.lock().last(),
        Some(WorkflowRuntimeEvent::CheckpointRequired { .. })
    ));

    // 2. User completes login -> resume_checkpoint from step_index=1 -> completes at 0 tokens!
    let completed = svc
        .resume_checkpoint(
            &paused.run_id,
            ResumeDecision::TakeoverCompleted {
                payload: json!({ "logged_in": true }),
                resume_step_index: Some(1),
            },
        )
        .await
        .expect("resume checkpoint");
    assert_eq!(completed.status, WorkflowRunStatus::Completed);
    assert_eq!(completed.llm_tokens_used, 0);
    assert_eq!(
        completed.step_outputs["run_browser"]["browser"]["extracted"]["filing_receipt"],
        json!("TAX-2027-01-OK")
    );
    assert_eq!(
        completed.step_outputs["run_browser"]["browser"]["extracted"]["resumed_from_step"],
        json!(1)
    );
    assert_eq!(
        completed.step_outputs["run_browser"]["browser"]["extracted"]["session_namespace"],
        json!("tax_acme")
    );

    // 3. Pause, update, resume, and delete workflow lifecycle.
    let paused_wf = svc.pause_workflow("wf_tax_portal").expect("pause");
    assert!(!paused_wf.enabled);
    let updated_wf = svc
        .update_workflow(
            "wf_tax_portal",
            UpdateWorkflowInput {
                name: Some("Monthly Tax Portal v2".to_string()),
                ..Default::default()
            },
        )
        .expect("update");
    assert_eq!(updated_wf.version, 2);
    let resumed_wf = svc.resume_workflow("wf_tax_portal").expect("resume");
    assert!(resumed_wf.enabled);
    assert!(svc.delete_workflow("wf_tax_portal").expect("delete"));
    assert!(svc.get_workflow("wf_tax_portal").expect("get").is_none());
}

#[tokio::test]
async fn retry_error_policy_boot_recovery_and_ssrf_http_backend_are_enforced() {
    struct FlakyTool(AtomicUsize);
    #[async_trait]
    impl ToolExecutor for FlakyTool {
        async fn execute(
            &self,
            _session_id: &str,
            tool_name: &str,
            _args: Value,
        ) -> Result<Value, String> {
            let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            if tool_name == "flaky" && n < 2 {
                return Err("transient network glitch".to_string());
            }
            if tool_name == "always_fail" {
                return Err("non-critical step failed".to_string());
            }
            Ok(json!({ "attempt": n }))
        }
    }

    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("reliability.db")).expect("db"));
    let svc = FabushiWorkflowService::new(Arc::clone(&db), dir.path().join("workflows"))
        .with_tool_executor(Arc::new(FlakyTool(AtomicUsize::new(0))));

    let mut retry_node = FlowNode::new(
        "step_retry",
        "Retryable Tool",
        FlowNodeKind::Run {
            ops: vec![RunOp::ToolCall {
                tool_name: "flaky".to_string(),
                args: json!({}),
                output_key: Some("res".to_string()),
            }],
            max_loop_items: 8,
        },
    );
    retry_node.retry_max = 2;
    retry_node.retry_backoff_ms = 5;

    let mut continue_node = FlowNode::new(
        "step_optional",
        "Optional Step",
        FlowNodeKind::Run {
            ops: vec![RunOp::ToolCall {
                tool_name: "always_fail".to_string(),
                args: json!({}),
                output_key: None,
            }],
            max_loop_items: 8,
        },
    );
    continue_node.on_error = NodeErrorPolicy::Continue;

    let wf = DurableWorkflow {
        workflow_id: "wf_reliable".to_string(),
        name: "Reliable Flow".to_string(),
        version: 1,
        description: String::new(),
        nodes: vec![retry_node, continue_node],
        self_heal: SelfHealPolicy::default(),
    };
    svc.create_workflow(CreateWorkflowInput {
        owner_bot_id: None,
        owner_user_id: None,
        target_chat_id: None,
        deliver_to_chat: false,
        mode: WorkflowExecutionMode::ZeroTokenWorkflow,
        workflow: wf,
        schedule: None,
        misfire_policy: MisfirePolicy::default(),
        enabled: true,
        source_plugin_app_id: None,
        source_plugin_automation_id: None,
        has_plugin_ui: false,
    })
    .expect("create");

    let rep = svc
        .run_workflow_now("wf_reliable", false, json!({}))
        .await
        .expect("run");
    assert_eq!(rep.status, WorkflowRunStatus::Completed);
    assert_eq!(rep.traces[0].attempts, 2);
    assert_eq!(rep.traces[1].status, "continued_after_error");

    // Seed a stale `Running` workflow run and verify boot recovery transitions it cleanly.
    let now_ms = Utc::now().timestamp_millis();
    let stale_state = WorkflowRunState {
        run_id: "wfr_crashed_1".to_string(),
        workflow_id: "wf_reliable".to_string(),
        status: WorkflowRunStatus::Running,
        trigger_payload: json!({}),
        dry_run: false,
        trigger_source: "schedule".to_string(),
        strict_zero_token: true,
        owner_bot_id: None,
        owner_user_id: None,
        target_chat_id: None,
        next_node_index: 0,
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
        started_at_ms: now_ms - 10_000,
        finished_at_ms: None,
        updated_at_ms: now_ms - 10_000,
    };
    svc.engine()
        .state_store()
        .save_run(&stale_state)
        .expect("seed stale");

    let recovery = svc
        .start_scheduler_background()
        .expect("start with boot recovery");
    assert_eq!(recovery.recovered_run_ids, vec!["wfr_crashed_1".to_string()]);
    let recovered = svc.get_run("wfr_crashed_1").expect("load").unwrap();
    assert_eq!(recovered.status, WorkflowRunStatus::InterruptedRecovered);
    svc.shutdown().await;

    // Verify SafeWorkflowHttpClient blocks private/loopback/IMDS SSRF targets fail-closed.
    let http = SafeWorkflowHttpClient::default_client().expect("safe http");
    let ssrf_err = http
        .fetch("GET", "http://169.254.169.254/latest/meta-data/", &BTreeMap::new(), None)
        .await
        .expect_err("must block IMDS SSRF");
    assert!(ssrf_err.contains("SafeWorkflowHttpClient"));
}

#[tokio::test]
async fn owner_bot_id_flows_into_ai_step_context_and_runtime_events() {
    struct ContextCapturingAiDriver {
        seen_calls: Mutex<Vec<(Option<String>, String, String)>>,
    }

    #[async_trait]
    impl WorkflowAiDriver for ContextCapturingAiDriver {
        async fn run_ai_step(
            &self,
            prompt: &str,
            _model: Option<&str>,
            _max_tokens: Option<u32>,
        ) -> Result<AiStepOutcome, String> {
            Ok(AiStepOutcome {
                output: json!({ "fallback_prompt": prompt }),
                tokens_used: 10,
            })
        }

        async fn run_ai_step_with_context(
            &self,
            prompt: &str,
            _model: Option<&str>,
            _max_tokens: Option<u32>,
            owner_bot_id: Option<&str>,
            workflow_id: &str,
        ) -> Result<AiStepOutcome, String> {
            self.seen_calls.lock().push((
                owner_bot_id.map(ToString::to_string),
                workflow_id.to_string(),
                prompt.to_string(),
            ));
            Ok(AiStepOutcome {
                output: json!({
                    "owner_bot_id": owner_bot_id,
                    "workflow_id": workflow_id,
                    "summary": format!("summary:{prompt}"),
                }),
                tokens_used: 32,
            })
        }

        async fn propose_self_heal_patch(
            &self,
            _workflow: &DurableWorkflow,
            _failed_node: &FlowNode,
            _error_summary: &str,
        ) -> Result<SelfHealPatchProposal, String> {
            Err("unused".to_string())
        }
    }

    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("owner_bot_flow.db")).expect("db"));
    let ai_driver = Arc::new(ContextCapturingAiDriver {
        seen_calls: Mutex::new(Vec::new()),
    });
    let sink = Arc::new(RecordingSink::new());
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows"))
        .with_ai_driver(ai_driver.clone())
        .with_event_sink(sink.clone());

    let wf = DurableWorkflow {
        workflow_id: "wf_bot_ai_brief".to_string(),
        name: "Bot Daily AI Brief".to_string(),
        version: 1,
        description: "Summarizes bot-scoped updates".to_string(),
        nodes: vec![
            FlowNode::new(
                "trig",
                "Trigger",
                FlowNodeKind::Trigger {
                    source: "manual".to_string(),
                },
            ),
            FlowNode::new(
                "ai_summarize",
                "AI Summarize",
                FlowNodeKind::AiStep {
                    prompt_template: "Topic={{ $trigger.topic }} Bot={{ $trigger.owner_bot_id }}"
                        .to_string(),
                    model: Some("gpt-test".to_string()),
                    max_tokens: Some(256),
                    bound_plugin_app_ids: Vec::new(),
                    bound_plugin_automation_id: None,
                },
            ),
        ],
        self_heal: SelfHealPolicy::default(),
    };
    svc.create_workflow(CreateWorkflowInput {
        owner_bot_id: Some("bot_research_42".to_string()),
        owner_user_id: Some("user_1".to_string()),
        target_chat_id: None,
        deliver_to_chat: false,
        mode: WorkflowExecutionMode::HybridWorkflow,
        workflow: wf,
        schedule: Some(ScheduleSpec::Cron {
            expression: "0 9 * * *".to_string(),
            timezone: Some("UTC".to_string()),
        }),
        misfire_policy: MisfirePolicy::default(),
        enabled: true,
        source_plugin_app_id: None,
        source_plugin_automation_id: None,
        has_plugin_ui: false,
    })
    .expect("create hybrid workflow");

    // 1. Direct manual run preserves existing input fields and injects owner_bot_id.
    let report = svc
        .run_workflow_now("wf_bot_ai_brief", false, json!({ "topic": "rust" }))
        .await
        .expect("run_workflow_now");
    assert_eq!(report.status, WorkflowRunStatus::Completed);
    assert_eq!(report.llm_tokens_used, 32);

    // 2. Scheduled dispatch also injects owner_bot_id and emits owner_bot_id on RunCompleted.
    let job = svc
        .scheduler()
        .get_job("wfjob_wf_bot_ai_brief")
        .expect("get_job")
        .expect("scheduled job exists");
    let adapter = WorkflowSchedulerAdapter::new(Arc::clone(svc.engine()))
        .with_registry(Arc::clone(svc.registry()))
        .with_event_sink(sink.clone());
    adapter
        .execute_with_context(
            &job,
            &JobExecutionContext {
                run_id: "sched_run_1".to_string(),
                dry_run: false,
                trigger_source: "schedule".to_string(),
                inputs: json!({ "topic": "scheduled" }),
            },
        )
        .await
        .expect("scheduled dispatch");

    let calls = ai_driver.seen_calls.lock().clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0],
        (
            Some("bot_research_42".to_string()),
            "wf_bot_ai_brief".to_string(),
            "Topic=rust Bot=bot_research_42".to_string(),
        )
    );
    assert_eq!(
        calls[1],
        (
            Some("bot_research_42".to_string()),
            "wf_bot_ai_brief".to_string(),
            "Topic=scheduled Bot=bot_research_42".to_string(),
        )
    );

    let events = sink.events.lock().clone();
    assert_eq!(events.len(), 2);
    for event in &events {
        match event {
            WorkflowRuntimeEvent::RunCompleted {
                workflow_id,
                owner_bot_id,
                ..
            } => {
                assert_eq!(workflow_id, "wf_bot_ai_brief");
                assert_eq!(owner_bot_id.as_deref(), Some("bot_research_42"));
            }
            other => panic!("expected RunCompleted event, got {other:?}"),
        }
    }
}

