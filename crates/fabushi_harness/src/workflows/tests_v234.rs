#![cfg(test)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bot_browser::script_app::{AutomationScriptApp, SCRIPT_APP_SCHEMA_VERSION, ScriptStep};
use chrono::Utc;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::tempdir;

use crate::engine::runner::ToolExecutor;
use crate::scheduler::{MisfirePolicy, ScheduleSpec};
use crate::storage::FabushiStateDb;
use crate::workflows::browser_bridge::{
    BrowserRunOutcome, BrowserRunRequest, WorkflowBrowserBackend,
};
use crate::workflows::computer_bridge::{
    COMPUTER_SCRIPT_SCHEMA_VERSION, ComputerParameter, ComputerRunOutcome, ComputerRunRequest,
    ComputerScriptApp, ComputerStep, WorkflowComputerBackend,
};
use crate::workflows::distill::{
    DistillAutomationRequest, DistillSegment, distill_computer_steps_to_app,
    distill_zero_token_workflow,
};
use crate::workflows::model::{
    BrowserExecutionTarget, DurableWorkflow, FlowNode, ResumeDecision, SelfHealPatchProposal,
    SelfHealPolicy, TakeoverRequest, WorkflowExecutionMode, WorkflowRunStatus,
};
use crate::workflows::runtime::{AiStepOutcome, AiStepRequest, WorkflowAiDriver};
use crate::workflows::service::{
    CreateWorkflowInput, FabushiWorkflowService, QuickComputerWorkflowRequest, UpdateWorkflowInput,
    WorkflowEventSink, WorkflowRuntimeEvent, WorkflowServiceError, summarize_workflow_report,
};
use crate::workflows::validator::validate_workflow;

struct CapturingEventSink {
    events: Mutex<Vec<WorkflowRuntimeEvent>>,
}

impl CapturingEventSink {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }

    fn snapshot(&self) -> Vec<WorkflowRuntimeEvent> {
        self.events.lock().clone()
    }
}

impl WorkflowEventSink for CapturingEventSink {
    fn on_event(&self, event: WorkflowRuntimeEvent) {
        self.events.lock().push(event);
    }
}

struct CapturingAiDriver {
    requests: Mutex<Vec<AiStepRequest>>,
    live_answer: String,
    tokens: u64,
}

impl CapturingAiDriver {
    fn new(live_answer: &str, tokens: u64) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            live_answer: live_answer.to_string(),
            tokens,
        }
    }
}

#[async_trait]
impl WorkflowAiDriver for CapturingAiDriver {
    async fn run_ai_step(
        &self,
        prompt: &str,
        _model: Option<&str>,
        _max_tokens: Option<u32>,
    ) -> Result<AiStepOutcome, String> {
        Ok(AiStepOutcome {
            output: json!({ "response_text": format!("legacy:{prompt}") }),
            tokens_used: self.tokens,
        })
    }

    async fn run_ai_step_with_request(
        &self,
        req: &AiStepRequest,
    ) -> Result<AiStepOutcome, String> {
        self.requests.lock().push(req.clone());
        if req.dry_run {
            return Ok(AiStepOutcome {
                output: json!({
                    "dry_run": true,
                    "provider_ready": true,
                    "response_text": format!("Dry-run OK for {}", req.workflow_name),
                }),
                tokens_used: 0,
            });
        }
        Ok(AiStepOutcome {
            output: json!({
                "response_text": self.live_answer,
                "prompt": req.prompt,
                "owner_bot_id": req.owner_bot_id,
                "target_chat_id": req.target_chat_id,
            }),
            tokens_used: self.tokens,
        })
    }

    async fn propose_self_heal_patch(
        &self,
        _workflow: &DurableWorkflow,
        _failed_node: &FlowNode,
        _error_summary: &str,
    ) -> Result<SelfHealPatchProposal, String> {
        Err("not used in test".to_string())
    }
}

struct MockComputerBackend {
    seen: Mutex<Vec<ComputerRunRequest>>,
    pause_on_first: bool,
}

impl MockComputerBackend {
    fn new(pause_on_first: bool) -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
            pause_on_first,
        }
    }
}

#[async_trait]
impl WorkflowComputerBackend for MockComputerBackend {
    async fn run_computer_script(
        &self,
        req: &ComputerRunRequest,
    ) -> Result<ComputerRunOutcome, String> {
        self.seen.lock().push(req.clone());
        if req.dry_run {
            return Ok(ComputerRunOutcome::completed(
                json!({
                    "verified": true,
                    "steps": req.app.steps.len(),
                    "target_app": req.app.target_app,
                }),
                vec![json!({ "dry_run": true })],
                None,
            ));
        }
        if self.pause_on_first && req.start_step_index == 0 {
            return Ok(ComputerRunOutcome::paused_checkpoint(
                TakeoverRequest {
                    run_id: req.run_id.clone(),
                    node_id: req.node_id.clone(),
                    reason: "Computer control kill-switch or screen lock active".to_string(),
                    page_url: None,
                    remote_stream_hint: None,
                    checkpoint_kind: Some("computer_kill_switch".to_string()),
                    screenshot_path: Some("/tmp/computer_blocked.png".to_string()),
                    step_index: Some(1),
                },
                vec![json!({ "step": 0, "status": "blocked" })],
            ));
        }
        Ok(ComputerRunOutcome::completed(
            json!({
                "summary": format!("Automated {} ({} steps)", req.app.name, req.app.steps.len()),
                "resumed_from": req.start_step_index,
                "rendered_steps": req.app.steps,
                "computer_node_id": req.computer_node_id,
            }),
            vec![json!({ "step": req.start_step_index, "status": "ok" })],
            Some("/tmp/computer_done.png".to_string()),
        ))
    }
}

struct SimpleBrowserBackend;

#[async_trait]
impl WorkflowBrowserBackend for SimpleBrowserBackend {
    async fn run_script(&self, req: &BrowserRunRequest) -> Result<BrowserRunOutcome, String> {
        Ok(BrowserRunOutcome::Completed {
            route: req.route,
            extracted: json!({ "summary": format!("Web done for {:?}", req.params.get("account")) }),
            final_url: Some("https://portal.example.com/done".to_string()),
            step_traces: vec![],
            screenshot_path: None,
            host_facts: None,
        })
    }
}

struct CountingToolExecutor(AtomicUsize);

#[async_trait]
impl ToolExecutor for CountingToolExecutor {
    async fn execute(
        &self,
        _session_id: &str,
        tool_name: &str,
        args: Value,
    ) -> Result<Value, String> {
        let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(json!({ "tool": tool_name, "count": n, "args": args }))
    }
}

fn sample_computer_app() -> ComputerScriptApp {
    ComputerScriptApp {
        schema_version: COMPUTER_SCRIPT_SCHEMA_VERSION,
        app_id: "capp_invoice_export".to_string(),
        slug: "invoice-export".to_string(),
        name: "Desktop Invoice Export".to_string(),
        version: "1.0.0".to_string(),
        description: "Exports monthly invoice CSV from desktop ERP software".to_string(),
        target_app: Some("{{ app_title }}".to_string()),
        target_bundle_id: Some("com.example.erp".to_string()),
        computer_node_id: Some("node-mac-studio".to_string()),
        background_preferred: true,
        parameters: vec![ComputerParameter {
            name: "app_title".to_string(),
            description: "Target app name".to_string(),
            required: false,
            default_value: Some("FabushiERP".to_string()),
            is_secret: false,
        }],
        steps: vec![
            ComputerStep::FocusApp {
                app_name: "{{ app_title }}".to_string(),
                window_title: Some("Ledger {{ $params.month }}".to_string()),
            },
            ComputerStep::TypeText {
                window_id: None,
                text_template: "export-{{ month }}.csv".to_string(),
                press_enter: true,
            },
            ComputerStep::VerifyState {
                window_id: None,
                expect_title_contains: Some("Export Complete".to_string()),
                expect_text_contains: None,
                expect_element_label: None,
                save_as: Some("verify".to_string()),
            },
        ],
        source_trace_summary: Some("Recorded from CUA session".to_string()),
    }
}

#[tokio::test]
async fn late_binding_ai_driver_dry_run_context_and_chat_delivery_events() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("ai_late.db")).expect("db"));
    let svc = Arc::new(FabushiWorkflowService::new(db, dir.path().join("workflows")));
    assert!(!svc.has_ai_driver());
    assert!(!svc.has_tool_executor());
    assert!(!svc.has_computer_backend());
    assert!(!svc.has_event_sink());

    let wf = DurableWorkflow::ai_prompt(
        "wf_morning_brief",
        "Morning Brief",
        "schedule",
        "Summarize portfolio for {{ $trigger.topic }}",
        Some("claude-sonnet".to_string()),
        Some(512),
    );
    let rec = svc
        .create_workflow(CreateWorkflowInput {
            owner_bot_id: Some("bot_alpha".to_string()),
            owner_user_id: Some("user_42".to_string()),
            target_chat_id: Some(-100998877),
            deliver_to_chat: true,
            mode: WorkflowExecutionMode::AiPrompt,
            workflow: wf,
            schedule: None,
            misfire_policy: MisfirePolicy::default(),
            enabled: true,
            source_plugin_app_id: None,
            source_plugin_automation_id: None,
            has_plugin_ui: false,
        })
        .expect("create ai workflow");
    assert_eq!(rec.target_chat_id, Some(-100998877));
    assert!(rec.deliver_to_chat);

    // Without AI driver, BOTH live and dry_run MUST fail closed!
    let dry_no_driver = svc
        .run_workflow_now("wf_morning_brief", true, json!({ "topic": "AI" }))
        .await
        .expect("run report");
    assert_eq!(dry_no_driver.status, WorkflowRunStatus::Failed);
    assert!(
        dry_no_driver
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("no WorkflowAiDriver configured")
    );

    // Late-bind AI driver + event sink post-init via `&self` on `Arc<FabushiWorkflowService>`.
    let driver = Arc::new(CapturingAiDriver::new("Daily summary: all systems green.", 128));
    let sink = Arc::new(CapturingEventSink::new());
    svc.set_ai_driver(driver.clone());
    svc.set_event_sink(sink.clone());
    assert!(svc.has_ai_driver());
    assert!(svc.has_event_sink());

    // Dry run passes `dry_run: true` and full context to driver with 0 tokens.
    let dry_rep = svc
        .run_workflow_now("wf_morning_brief", true, json!({ "topic": "Rust" }))
        .await
        .expect("dry run");
    assert_eq!(dry_rep.status, WorkflowRunStatus::Completed);
    assert_eq!(dry_rep.llm_tokens_used, 0);

    // Live run executes driver and emits enriched WorkflowRuntimeEvent with delivery fields + summary.
    let live_rep = svc
        .run_workflow_now("wf_morning_brief", false, json!({ "topic": "Rust" }))
        .await
        .expect("live run");
    assert_eq!(live_rep.status, WorkflowRunStatus::Completed);
    assert_eq!(live_rep.llm_tokens_used, 128);
    assert_eq!(
        summarize_workflow_report(&live_rep),
        "Daily summary: all systems green."
    );

    let captured_reqs = driver.requests.lock().clone();
    assert_eq!(captured_reqs.len(), 2);
    assert!(captured_reqs[0].dry_run);
    assert!(!captured_reqs[1].dry_run);
    assert_eq!(captured_reqs[1].workflow_id, "wf_morning_brief");
    assert_eq!(captured_reqs[1].workflow_name, "Morning Brief");
    assert_eq!(captured_reqs[1].node_id, "ai_step");
    assert_eq!(captured_reqs[1].owner_bot_id.as_deref(), Some("bot_alpha"));
    assert_eq!(captured_reqs[1].owner_user_id.as_deref(), Some("user_42"));
    assert_eq!(captured_reqs[1].target_chat_id, Some(-100998877));
    assert_eq!(captured_reqs[1].prompt, "Summarize portfolio for Rust");

    let events = sink.snapshot();
    assert_eq!(events.len(), 2);
    match &events[1] {
        WorkflowRuntimeEvent::RunCompleted {
            workflow_id,
            owner_bot_id,
            owner_user_id,
            target_chat_id,
            deliver_to_chat,
            trigger_source,
            output_summary,
            ..
        } => {
            assert_eq!(workflow_id, "wf_morning_brief");
            assert_eq!(owner_bot_id.as_deref(), Some("bot_alpha"));
            assert_eq!(owner_user_id.as_deref(), Some("user_42"));
            assert_eq!(*target_chat_id, Some(-100998877));
            assert!(*deliver_to_chat);
            assert_eq!(trigger_source, "manual");
            assert_eq!(output_summary, "Daily summary: all systems green.");
        }
        other => panic!("expected RunCompleted event, got {other:?}"),
    }

    // Update target_chat_id and deliver_to_chat and verify SQLite persistence round-trip.
    let updated = svc
        .update_workflow(
            "wf_morning_brief",
            UpdateWorkflowInput {
                target_chat_id: Some(Some(777888)),
                deliver_to_chat: Some(false),
                ..Default::default()
            },
        )
        .expect("update");
    assert_eq!(updated.target_chat_id, Some(777888));
    assert!(!updated.deliver_to_chat);
    let reloaded = svc
        .get_workflow("wf_morning_brief")
        .expect("get")
        .expect("present");
    assert_eq!(reloaded.target_chat_id, Some(777888));
    assert!(!reloaded.deliver_to_chat);
}

#[tokio::test]
async fn zero_token_computer_script_checkpoint_resume_validation_and_late_binding() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("computer_wf.db")).expect("db"));
    let svc = Arc::new(FabushiWorkflowService::new(db, dir.path().join("workflows")));
    let sink = Arc::new(CapturingEventSink::new());
    svc.set_event_sink(sink.clone());

    let rec = svc
        .create_computer_script_workflow(QuickComputerWorkflowRequest {
            workflow_id: Some("wf_erp_export".to_string()),
            name: "ERP Invoice Export".to_string(),
            description: "Zero-token desktop software workflow".to_string(),
            owner_bot_id: Some("bot_ops".to_string()),
            owner_user_id: Some("user_9".to_string()),
            target_chat_id: Some(555111),
            deliver_to_chat: true,
            app: sample_computer_app(),
            params: BTreeMap::from([("month".to_string(), "2026-12".to_string())]),
            auto_checkpoint_on_blocked: true,
            schedule: None,
            misfire_policy: MisfirePolicy::default(),
            enabled: true,
        })
        .expect("create computer workflow");
    assert!(rec.workflow.has_computer_script());
    assert!(!rec.workflow.has_ai_step());

    // Without computer backend: MUST fail closed!
    let failed_no_backend = svc
        .run_workflow_now("wf_erp_export", false, json!({}))
        .await
        .expect("run report");
    assert_eq!(failed_no_backend.status, WorkflowRunStatus::Failed);
    assert!(
        failed_no_backend
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("no WorkflowComputerBackend configured")
    );

    // Attach late-bound computer backend that pauses on step 0 (kill-switch/blocked).
    let backend = Arc::new(MockComputerBackend::new(true));
    svc.set_computer_backend(backend.clone());
    assert!(svc.has_computer_backend());

    // Dry run verifies at 0 tokens and resolves templates (`{{ app_title }}`, `{{ month }}`).
    let dry = svc
        .run_workflow_now("wf_erp_export", true, json!({}))
        .await
        .expect("dry run");
    assert_eq!(dry.status, WorkflowRunStatus::Completed);
    assert_eq!(dry.llm_tokens_used, 0);

    // Live run pauses cleanly at HumanCheckpoint when blocked (NEVER fake success!).
    let paused = svc
        .run_workflow_now("wf_erp_export", false, json!({}))
        .await
        .expect("paused run");
    assert_eq!(paused.status, WorkflowRunStatus::PausedForTakeover);
    assert_eq!(paused.llm_tokens_used, 0);
    let takeover = paused.pending_takeover.as_ref().expect("takeover");
    assert_eq!(
        takeover.checkpoint_kind.as_deref(),
        Some("computer_kill_switch")
    );
    assert_eq!(takeover.step_index, Some(1));

    // Resume from step_index = 1 -> completes at 0 tokens with rendered parameters!
    let resumed = svc
        .resume_checkpoint(
            &paused.run_id,
            ResumeDecision::TakeoverCompleted {
                payload: json!({ "unlocked": true }),
                resume_step_index: Some(1),
            },
        )
        .await
        .expect("resume");
    assert_eq!(resumed.status, WorkflowRunStatus::Completed);
    assert_eq!(resumed.llm_tokens_used, 0);

    let seen = backend.seen.lock().clone();
    let last_req = seen.last().expect("last computer req");
    assert_eq!(last_req.owner_bot_id.as_deref(), Some("bot_ops"));
    assert_eq!(last_req.owner_user_id.as_deref(), Some("user_9"));
    assert_eq!(last_req.computer_node_id.as_deref(), Some("node-mac-studio"));
    assert_eq!(last_req.start_step_index, 1);
    match &last_req.app.steps[0] {
        ComputerStep::FocusApp {
            app_name,
            window_title,
        } => {
            assert_eq!(app_name, "FabushiERP");
            assert_eq!(window_title.as_deref(), Some("Ledger 2026-12"));
        }
        other => panic!("unexpected step 0: {other:?}"),
    }
    match &last_req.app.steps[1] {
        ComputerStep::TypeText { text_template, .. } => {
            assert_eq!(text_template, "export-2026-12.csv");
        }
        other => panic!("unexpected step 1: {other:?}"),
    }

    // Validator rejects empty ComputerScript steps and external OS scheduler commands inside ComputerStep!
    let mut bad_app = sample_computer_app();
    bad_app.steps = vec![ComputerStep::TypeText {
        window_id: None,
        text_template: "crontab -e".to_string(),
        press_enter: true,
    }];
    let bad_wf = DurableWorkflow::computer_script(
        "wf_bad_comp",
        "Bad Computer",
        "manual",
        bad_app,
        BTreeMap::new(),
    );
    let report = validate_workflow(&bad_wf, WorkflowExecutionMode::ZeroTokenWorkflow, None);
    assert!(!report.valid);
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.code == "external_os_scheduler_forbidden")
    );

    let mut empty_app = sample_computer_app();
    empty_app.steps.clear();
    let empty_err = svc
        .create_computer_script_workflow(QuickComputerWorkflowRequest {
            workflow_id: Some("wf_empty_comp".to_string()),
            name: "Empty Computer".to_string(),
            description: String::new(),
            owner_bot_id: None,
            owner_user_id: None,
            target_chat_id: None,
            deliver_to_chat: false,
            app: empty_app,
            params: BTreeMap::new(),
            auto_checkpoint_on_blocked: true,
            schedule: None,
            misfire_policy: MisfirePolicy::default(),
            enabled: true,
        })
        .expect_err("must reject empty computer steps");
    assert!(matches!(empty_err, WorkflowServiceError::Validation(_)));
}

#[tokio::test]
async fn distill_zero_token_workflow_combines_web_computer_script_and_tool_at_zero_tokens() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("distill.db")).expect("db"));
    let svc = Arc::new(FabushiWorkflowService::new(db, dir.path().join("workflows")));
    svc.set_browser_backend(Arc::new(SimpleBrowserBackend));
    svc.set_computer_backend(Arc::new(MockComputerBackend::new(false)));
    svc.set_tool_executor(Arc::new(CountingToolExecutor(AtomicUsize::new(0))));

    let web_app = AutomationScriptApp {
        schema_version: SCRIPT_APP_SCHEMA_VERSION,
        app_id: "wapp_portal".to_string(),
        slug: "portal".to_string(),
        name: "Portal Fetch".to_string(),
        version: "1.0.0".to_string(),
        description: "Fetch data from web portal".to_string(),
        category: "ops".to_string(),
        target_domains: vec!["portal.example.com".to_string()],
        parameters: vec![],
        steps: vec![ScriptStep::Navigate {
            url_template: "https://portal.example.com/export".to_string(),
        }],
        required_capabilities: vec![],
        author_id: None,
        source_trace_summary: None,
    };

    let comp_app = distill_computer_steps_to_app(
        None,
        "Paste To Spreadsheet",
        "Pastes exported file into local spreadsheet",
        Some("Numbers".to_string()),
        None,
        vec![
            ComputerStep::FocusApp {
                app_name: "Numbers".to_string(),
                window_title: None,
            },
            ComputerStep::Hotkey {
                window_id: None,
                keys: vec!["cmd".to_string(), "s".to_string()],
            },
        ],
        vec![],
    )
    .expect("distill computer app");

    let artifact = distill_zero_token_workflow(
        DistillAutomationRequest {
            workflow_id: Some("wf_e2e_zero_token".to_string()),
            name: "Web + Desktop + Script Pipeline".to_string(),
            description: "End-to-end 0-token multi-modal workflow".to_string(),
            trigger_source: "schedule".to_string(),
            parameters: BTreeMap::from([("account".to_string(), "acme-corp".to_string())]),
            segments: vec![
                DistillSegment::Browser {
                    id: Some("web_pull".to_string()),
                    title: "Pull from Web".to_string(),
                    app: web_app,
                    params: BTreeMap::new(),
                    route: BrowserExecutionTarget::Auto,
                    has_http_fallback: false,
                    session_namespace: None,
                    auto_checkpoint_on_protected_page: true,
                    output_key: Some("web".to_string()),
                },
                DistillSegment::Computer {
                    id: Some("desktop_save".to_string()),
                    title: "Save in Desktop App".to_string(),
                    app: comp_app,
                    params: BTreeMap::new(),
                    auto_checkpoint_on_blocked: true,
                    output_key: Some("computer".to_string()),
                },
                DistillSegment::Script {
                    id: Some("post_verify".to_string()),
                    title: "Verify Archive".to_string(),
                    program: "sh".to_string(),
                    args: vec![],
                    interpreter: Some("sh".to_string()),
                    inline_script: Some("echo 'PIPELINE_OK'".to_string()),
                    cwd: None,
                    env: BTreeMap::new(),
                    timeout_secs: Some(10),
                    allow_workspace_write: true,
                    output_key: Some("script".to_string()),
                },
                DistillSegment::Tool {
                    id: Some("notify_tool".to_string()),
                    title: "Notify Tool".to_string(),
                    tool_name: "audit_log".to_string(),
                    args: json!({ "status": "ok" }),
                    output_key: Some("tool".to_string()),
                },
            ],
            self_heal: SelfHealPolicy::default(),
        },
        None,
    )
    .expect("distill multi-modal workflow");

    assert_eq!(artifact.mode, WorkflowExecutionMode::ZeroTokenWorkflow);
    assert!(artifact.has_browser);
    assert!(artifact.has_computer);
    assert!(artifact.has_script);
    assert!(artifact.workflow.has_browser_script());
    assert!(artifact.workflow.has_computer_script());
    assert!(artifact.workflow.has_shell_script());
    assert!(!artifact.workflow.has_ai_step());

    svc.create_workflow(CreateWorkflowInput {
        owner_bot_id: Some("bot_ops".to_string()),
        owner_user_id: Some("user_1".to_string()),
        target_chat_id: Some(12345),
        deliver_to_chat: true,
        mode: artifact.mode,
        workflow: artifact.workflow,
        schedule: None,
        misfire_policy: MisfirePolicy::default(),
        enabled: true,
        source_plugin_app_id: None,
        source_plugin_automation_id: None,
        has_plugin_ui: false,
    })
    .expect("create distilled workflow");

    let report = svc
        .run_workflow_now("wf_e2e_zero_token", false, json!({}))
        .await
        .expect("run distilled workflow");
    assert_eq!(report.status, WorkflowRunStatus::Completed);
    assert_eq!(report.llm_tokens_used, 0);
    assert_eq!(report.steps_executed, 5);
    assert_eq!(report.step_outputs["notify_tool"]["tool"]["count"], json!(1));
}

#[tokio::test]
async fn once_at_schedule_fires_once_disables_record_and_never_refires_on_restart() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("once_at.db");
    let wf_root = dir.path().join("workflows");

    let driver = Arc::new(CapturingAiDriver::new("Reminder fired!", 42));
    let sink = Arc::new(CapturingEventSink::new());

    {
        let db = Arc::new(FabushiStateDb::open(&db_path).expect("db"));
        let svc = Arc::new(FabushiWorkflowService::new(db, &wf_root));
        // Start scheduler FIRST, then late-bind AI driver + tool executor + event sink!
        svc.start_scheduler_background().expect("start scheduler");
        svc.set_ai_driver(driver.clone());
        svc.set_tool_executor(Arc::new(CountingToolExecutor(AtomicUsize::new(0))));
        svc.set_event_sink(sink.clone());

        let fire_at_ms = Utc::now().timestamp_millis() + 40;
        let wf = DurableWorkflow::ai_prompt(
            "wf_once_reminder",
            "One-Shot Reminder",
            "schedule",
            "Remind user to submit report",
            None,
            None,
        );
        svc.create_workflow(CreateWorkflowInput {
            owner_bot_id: Some("bot_rem".to_string()),
            owner_user_id: Some("user_7".to_string()),
            target_chat_id: Some(9090),
            deliver_to_chat: true,
            mode: WorkflowExecutionMode::AiPrompt,
            workflow: wf,
            schedule: Some(ScheduleSpec::OnceAt {
                run_at_ms: fire_at_ms,
            }),
            misfire_policy: MisfirePolicy::default(),
            enabled: true,
            source_plugin_app_id: None,
            source_plugin_automation_id: None,
            has_plugin_ui: false,
        })
        .expect("create once_at");

        for _ in 0..80 {
            if !sink.snapshot().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // Let finalize_job_run commit.
        tokio::time::sleep(Duration::from_millis(80)).await;
        svc.shutdown().await;

        assert_eq!(driver.requests.lock().len(), 1, "OnceAt must fire exactly once");
        let rec = svc
            .get_workflow("wf_once_reminder")
            .expect("get")
            .expect("exists");
        assert!(
            !rec.enabled,
            "OnceAt workflow record must be marked disabled after firing"
        );
        let job = svc
            .scheduler()
            .get_job("wfjob_wf_once_reminder")
            .expect("get job")
            .expect("job exists");
        assert!(!job.enabled);
        assert!(job.next_run_at_ms.is_none());
    }

    // Simulate restart (even if workflows.enabled were stale `true` before crash): MUST NOT re-fire!
    {
        let db = Arc::new(FabushiStateDb::open(&db_path).expect("reopen db"));
        let svc2 = Arc::new(FabushiWorkflowService::new(db, &wf_root));
        svc2.registry()
            .set_enabled("wf_once_reminder", true)
            .expect("simulate stale enabled=true");
        let driver2 = Arc::new(CapturingAiDriver::new("Should never fire again", 10));
        svc2.set_ai_driver(driver2.clone());
        svc2.start_scheduler_background().expect("restart scheduler");
        tokio::time::sleep(Duration::from_millis(160)).await;
        svc2.shutdown().await;

        assert_eq!(
            driver2.requests.lock().len(),
            0,
            "completed OnceAt workflow must NEVER re-fire after restart"
        );
        let rec_after = svc2
            .get_workflow("wf_once_reminder")
            .expect("get")
            .expect("exists");
        assert!(!rec_after.enabled);
    }

    // Verify ScheduleSpec::after_secs constructs a valid future OnceAt.
    let spec = ScheduleSpec::after_secs_from(1_700_000_000_000, 30);
    assert_eq!(
        spec,
        ScheduleSpec::OnceAt {
            run_at_ms: 1_700_000_030_000
        }
    );
}
