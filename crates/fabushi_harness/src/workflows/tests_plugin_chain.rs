//! End-to-end tests for `RunOp::PluginInvoke`, Bot+Plugin binding (`AiStep.bound_plugin_app_ids`),
//! default `Weak`-backed `ServicePluginBackend`, `0`/`10`/`20` parity, and cycle/depth guards.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::json;
use tempfile::tempdir;

use crate::scheduler::MisfirePolicy;
use crate::storage::FabushiStateDb;
use crate::workflows::model::{
    DurableWorkflow, FlowNode, FlowNodeKind, RunOp, SelfHealPatchProposal, SelfHealPolicy,
    WorkflowExecutionMode, WorkflowRunStatus,
};
use crate::workflows::plugin_bridge::{
    MAX_PLUGIN_INVOKE_DEPTH, PluginInvokeOutcome, PluginInvokeRequest, WorkflowPluginBackend,
};
use crate::workflows::runtime::{AiStepOutcome, AiStepRequest, WorkflowAiDriver};
use crate::workflows::service::{
    CreateWorkflowInput, FabushiWorkflowService, WorkflowEventSink, WorkflowRuntimeEvent,
};
use crate::workflows::validator::validate_workflow;

struct RecordingAiDriver {
    requests: Mutex<Vec<AiStepRequest>>,
    tokens_per_call: u64,
}

impl RecordingAiDriver {
    fn new(tokens_per_call: u64) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            tokens_per_call,
        }
    }

    fn captured(&self) -> Vec<AiStepRequest> {
        self.requests.lock().clone()
    }
}

#[async_trait]
impl WorkflowAiDriver for RecordingAiDriver {
    async fn run_ai_step(
        &self,
        prompt: &str,
        _model: Option<&str>,
        _max_tokens: Option<u32>,
    ) -> Result<AiStepOutcome, String> {
        Ok(AiStepOutcome {
            output: json!({ "response_text": format!("AI:{prompt}") }),
            tokens_used: self.tokens_per_call,
        })
    }

    async fn run_ai_step_with_request(
        &self,
        req: &AiStepRequest,
    ) -> Result<AiStepOutcome, String> {
        self.requests.lock().push(req.clone());
        Ok(AiStepOutcome {
            output: json!({
                "response_text": format!("Bot[{}] plugins={:?}", req.prompt, req.bound_plugin_app_ids),
                "bound_plugin_app_ids": req.bound_plugin_app_ids,
                "bound_plugin_automation_id": req.bound_plugin_automation_id,
            }),
            tokens_used: self.tokens_per_call,
        })
    }

    async fn propose_self_heal_patch(
        &self,
        _workflow: &DurableWorkflow,
        _failed_node: &FlowNode,
        _error_summary: &str,
    ) -> Result<SelfHealPatchProposal, String> {
        Err("self-heal unused in test".to_string())
    }
}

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

fn register_wf(
    svc: &FabushiWorkflowService,
    workflow: DurableWorkflow,
    mode: WorkflowExecutionMode,
    deliver_to_chat: bool,
    plugin_meta: Option<(&str, &str)>,
    enabled: bool,
) {
    svc.create_workflow(CreateWorkflowInput {
        owner_bot_id: Some("bot_ops".to_string()),
        owner_user_id: Some("user_1".to_string()),
        target_chat_id: deliver_to_chat.then_some(9001),
        deliver_to_chat,
        mode,
        workflow,
        schedule: None,
        misfire_policy: MisfirePolicy::default(),
        enabled,
        source_plugin_app_id: plugin_meta.map(|(app, _)| app.to_string()),
        source_plugin_automation_id: plugin_meta.map(|(_, aid)| aid.to_string()),
        has_plugin_ui: false,
    })
    .expect("register workflow");
}

fn register_python_plugin(
    svc: &FabushiWorkflowService,
    workflow_id: &str,
    app_id: &str,
    automation_id: &str,
    script: &str,
    enabled: bool,
) {
    let wf = DurableWorkflow::inline_script(
        workflow_id,
        format!("Plugin {app_id}::{automation_id}"),
        "manual",
        "python3",
        script,
        Vec::new(),
        BTreeMap::new(),
        Some(30),
    );
    register_wf(
        svc,
        wf,
        WorkflowExecutionMode::ZeroTokenScript,
        false,
        Some((app_id, automation_id)),
        enabled,
    );
}

fn plugin_node(
    id: &str,
    app_id: &str,
    automation_id: Option<&str>,
    params: BTreeMap<String, String>,
    output_key: Option<&str>,
) -> FlowNode {
    FlowNode::new(
        id,
        id,
        FlowNodeKind::Run {
            ops: vec![RunOp::PluginInvoke {
                app_id: app_id.to_string(),
                automation_id: automation_id.map(str::to_string),
                params,
                output_key: output_key.map(str::to_string),
            }],
            max_loop_items: 16,
        },
    )
}

#[tokio::test]
async fn chained_plugin_a_to_plugin_b_to_bot_ai_step_passes_real_data_with_zero_plugin_tokens() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("chain.db")).expect("db"));
    let ai = Arc::new(RecordingAiDriver::new(42));
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows")).with_ai_driver(ai.clone());
    assert!(svc.has_plugin_backend());

    let script_a = r##"import json, os
inp = json.load(open(os.environ["FABUSHI_INPUT"], "r", encoding="utf-8"))
source = inp["params"].get("source", "unknown")
out = {
    "status": "ok",
    "summary": f"Fetched 3 items from {source}",
    "data": {"source": source, "items": ["alpha", "beta", "gamma"], "count": 3},
    "notify": True,
}
with open(os.environ["FABUSHI_OUTPUT"], "w", encoding="utf-8") as f:
    json.dump(out, f)
"##;
    register_python_plugin(&svc, "wf_plug_a", "com.fabushi.plugin-a", "fetch_items", script_a, true);

    let script_b = r####"import json, os
inp = json.load(open(os.environ["FABUSHI_INPUT"], "r", encoding="utf-8"))
upstream_latest = inp["trigger_payload"]["upstream"]["latest"]
items = upstream_latest["plugin_a"]["output"]["data"]["items"]
enriched = [s.upper() for s in items]
upstream_summary = inp["params"].get("upstream_summary", "")
out = {
    "status": "ok",
    "summary": f"Enriched {len(enriched)} items ({upstream_summary})",
    "markdown": "### Enriched\n" + "\n".join(f"- {x}" for x in enriched),
    "data": {"enriched": enriched, "count": len(enriched), "upstream_summary": upstream_summary},
    "notify": True,
}
with open(os.environ["FABUSHI_OUTPUT"], "w", encoding="utf-8") as f:
    json.dump(out, f)
"####;
    register_python_plugin(&svc, "wf_plug_b", "com.fabushi.plugin-b", "enrich_items", script_b, true);

    let orchestrator = DurableWorkflow {
        workflow_id: "wf_multi_plugin_bot".to_string(),
        name: "Fetch -> Enrich -> Bot Summary".to_string(),
        version: 1,
        description: "Multi-step plugin + bot workflow".to_string(),
        nodes: vec![
            FlowNode::new("trigger", "Trigger", FlowNodeKind::Trigger { source: "manual".to_string() }),
            plugin_node(
                "step_a",
                "com.fabushi.plugin-a",
                None,
                BTreeMap::from([("source".to_string(), "{{ $trigger.feed }}".to_string())]),
                Some("plugin_a"),
            ),
            plugin_node(
                "step_b",
                "com.fabushi.plugin-b",
                Some("enrich_items"),
                BTreeMap::from([(
                    "upstream_summary".to_string(),
                    "{{ $steps.step_a.plugin_a.summary }}".to_string(),
                )]),
                Some("plugin_b"),
            ),
            FlowNode::new(
                "step_bot",
                "Bot Synthesizer",
                FlowNodeKind::AiStep {
                    prompt_template: "Summarize: {{ $steps.step_b.plugin_b.summary }} | count={{ $steps.step_b.plugin_b.output.data.count }}".to_string(),
                    model: Some("gpt-5".to_string()),
                    max_tokens: Some(512),
                    bound_plugin_app_ids: vec!["com.fabushi.plugin-b".to_string()],
                    bound_plugin_automation_id: Some("enrich_items".to_string()),
                },
            ),
        ],
        self_heal: SelfHealPolicy::default(),
    };
    assert!(orchestrator.has_plugin_invoke());

    let perms = svc.inspect_workflow_permissions(
        &orchestrator,
        WorkflowExecutionMode::HybridWorkflow,
        true,
        None,
        None,
        false,
    );
    assert_eq!(
        perms.plugin_app_ids,
        vec!["com.fabushi.plugin-a".to_string(), "com.fabushi.plugin-b".to_string()]
    );

    register_wf(&svc, orchestrator, WorkflowExecutionMode::HybridWorkflow, true, None, true);
    let report = svc
        .run_workflow_now("wf_multi_plugin_bot", false, json!({ "feed": "ai_news" }))
        .await
        .expect("run orchestrator");

    assert_eq!(report.status, WorkflowRunStatus::Completed);
    assert_eq!(report.llm_tokens_used, 42);
    assert_eq!(report.traces.len(), 4);
    assert_eq!(report.traces[1].llm_tokens_used, 0);
    assert_eq!(report.traces[1].exit_code, Some(0));
    assert_eq!(report.traces[2].llm_tokens_used, 0);
    assert_eq!(report.traces[2].exit_code, Some(0));
    assert_eq!(report.traces[3].llm_tokens_used, 42);
    assert_eq!(
        report.step_outputs["step_b"]["plugin_b"]["output"]["data"]["enriched"],
        json!(["ALPHA", "BETA", "GAMMA"])
    );
    assert_eq!(
        report.step_outputs["step_b"]["plugin_b"]["output"]["data"]["upstream_summary"],
        json!("Fetched 3 items from ai_news")
    );

    let captured = ai.captured();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].bound_plugin_app_ids, vec!["com.fabushi.plugin-b".to_string()]);
    assert_eq!(captured[0].bound_plugin_automation_id.as_deref(), Some("enrich_items"));
    assert!(captured[0].prompt.contains("Enriched 3 items (Fetched 3 items from ai_news)"));
    assert!(captured[0].prompt.contains("count=3"));
}

#[tokio::test]
async fn plugin_exit_10_cleanly_skips_downstream_and_exit_20_pauses_for_takeover() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("exit_codes.db")).expect("db"));
    let ai = Arc::new(RecordingAiDriver::new(100));
    let sink = Arc::new(RecordingSink::new());
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows"))
        .with_ai_driver(ai.clone())
        .with_event_sink(sink.clone());

    register_python_plugin(
        &svc,
        "wf_plug_skip",
        "com.fabushi.skip-checker",
        "check",
        r##"import json, os, sys
with open(os.environ["FABUSHI_OUTPUT"], "w", encoding="utf-8") as f:
    json.dump({"status": "skipped", "summary": "No new invoices today"}, f)
sys.exit(10)
"##,
        true,
    );
    register_python_plugin(
        &svc,
        "wf_plug_takeover",
        "com.fabushi.takeover-portal",
        "login_sync",
        r##"import json, os, sys
with open(os.environ["FABUSHI_OUTPUT"], "w", encoding="utf-8") as f:
    json.dump({
        "status": "needs_human",
        "checkpoint_reason": "Please complete 2FA login on billing portal",
        "checkpoint_url": "https://billing.example.com/2fa",
    }, f)
sys.exit(20)
"##,
        true,
    );
    register_python_plugin(
        &svc,
        "wf_plug_downstream",
        "com.fabushi.downstream",
        "run",
        r##"import json, os
with open(os.environ["FABUSHI_OUTPUT"], "w", encoding="utf-8") as f:
    json.dump({"status": "ok", "summary": "MUST_NOT_RUN"}, f)
"##,
        true,
    );

    let skip_wf = DurableWorkflow {
        workflow_id: "wf_parent_skip".to_string(),
        name: "Parent Skip Test".to_string(),
        version: 1,
        description: String::new(),
        nodes: vec![
            FlowNode::new("trigger", "Trigger", FlowNodeKind::Trigger { source: "schedule".to_string() }),
            plugin_node("step_a", "com.fabushi.skip-checker", None, BTreeMap::new(), Some("plugin")),
            plugin_node("step_b", "com.fabushi.downstream", None, BTreeMap::new(), None),
            FlowNode::new(
                "step_ai",
                "Downstream Bot",
                FlowNodeKind::AiStep {
                    prompt_template: "Must never run".to_string(),
                    model: None,
                    max_tokens: None,
                    bound_plugin_app_ids: Vec::new(),
                    bound_plugin_automation_id: None,
                },
            ),
        ],
        self_heal: SelfHealPolicy::default(),
    };
    register_wf(&svc, skip_wf, WorkflowExecutionMode::HybridWorkflow, true, None, true);

    let skip_report = svc.run_workflow_now("wf_parent_skip", false, json!({})).await.expect("skip run");
    assert_eq!(skip_report.status, WorkflowRunStatus::Skipped);
    assert_eq!(skip_report.llm_tokens_used, 0);
    assert!(!skip_report.step_outputs.contains_key("step_b"));
    assert!(!skip_report.step_outputs.contains_key("step_ai"));
    assert!(ai.captured().is_empty());
    assert!(sink.snapshot().is_empty(), "Exit 10 skip must suppress notifications");

    let takeover_wf = DurableWorkflow {
        workflow_id: "wf_parent_takeover".to_string(),
        name: "Parent Takeover Test".to_string(),
        version: 1,
        description: String::new(),
        nodes: vec![
            FlowNode::new("trigger", "Trigger", FlowNodeKind::Trigger { source: "manual".to_string() }),
            plugin_node("step_portal", "com.fabushi.takeover-portal", Some("login_sync"), BTreeMap::new(), None),
            plugin_node("step_after", "com.fabushi.downstream", None, BTreeMap::new(), None),
        ],
        self_heal: SelfHealPolicy::default(),
    };
    register_wf(&svc, takeover_wf, WorkflowExecutionMode::ZeroTokenWorkflow, true, None, true);

    let takeover_report = svc
        .run_workflow_now("wf_parent_takeover", false, json!({}))
        .await
        .expect("takeover run");
    assert_eq!(takeover_report.status, WorkflowRunStatus::PausedForTakeover);
    assert_eq!(takeover_report.llm_tokens_used, 0);
    assert!(!takeover_report.step_outputs.contains_key("step_after"));
    let req = takeover_report.pending_takeover.as_ref().expect("pending_takeover");
    assert_eq!(req.run_id, takeover_report.run_id);
    assert_eq!(req.node_id, "step_portal");
    assert!(req.reason.contains("2FA login"));
    assert_eq!(req.page_url.as_deref(), Some("https://billing.example.com/2fa"));
    assert_eq!(sink.snapshot().len(), 1);
    assert!(matches!(sink.snapshot()[0], WorkflowRuntimeEvent::CheckpointRequired { .. }));
}

#[tokio::test]
async fn circular_plugin_chain_and_max_depth_fail_closed() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("cycle_depth.db")).expect("db"));
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows"));

    register_wf(
        &svc,
        DurableWorkflow::plugin_invoke("wf_cycle_a", "Cycle A", "manual", "com.fabushi.cycle-b", None, BTreeMap::new()),
        WorkflowExecutionMode::ZeroTokenWorkflow,
        false,
        Some(("com.fabushi.cycle-a", "main")),
        true,
    );
    register_wf(
        &svc,
        DurableWorkflow::plugin_invoke("wf_cycle_b", "Cycle B", "manual", "com.fabushi.cycle-a", None, BTreeMap::new()),
        WorkflowExecutionMode::ZeroTokenWorkflow,
        false,
        Some(("com.fabushi.cycle-b", "main")),
        true,
    );

    let cycle_report = svc.run_workflow_now("wf_cycle_a", false, json!({})).await.expect("cycle run");
    assert_eq!(cycle_report.status, WorkflowRunStatus::Failed);
    assert!(cycle_report.error.as_deref().unwrap_or("").contains("cycle detected"));

    let leaf = DurableWorkflow {
        workflow_id: "wf_depth_leaf".to_string(),
        name: "Depth Leaf".to_string(),
        version: 1,
        description: String::new(),
        nodes: vec![
            FlowNode::new("trigger", "Trigger", FlowNodeKind::Trigger { source: "manual".to_string() }),
            FlowNode::new(
                "done",
                "Done",
                FlowNodeKind::Run {
                    ops: vec![RunOp::Transform { value: json!({ "summary": "leaf reached" }), output_key: None }],
                    max_loop_items: 8,
                },
            ),
        ],
        self_heal: SelfHealPolicy::default(),
    };
    register_wf(&svc, leaf, WorkflowExecutionMode::ZeroTokenWorkflow, false, Some(("com.fabushi.depth-leaf", "run")), true);

    for (wf_id, app_id, next_app_id) in [
        ("wf_depth_4", "com.fabushi.depth-4", "com.fabushi.depth-leaf"),
        ("wf_depth_3", "com.fabushi.depth-3", "com.fabushi.depth-4"),
        ("wf_depth_2", "com.fabushi.depth-2", "com.fabushi.depth-3"),
        ("wf_depth_1", "com.fabushi.depth-1", "com.fabushi.depth-2"),
        ("wf_depth_0", "com.fabushi.depth-0", "com.fabushi.depth-1"),
    ] {
        register_wf(
            &svc,
            DurableWorkflow::plugin_invoke(wf_id, wf_id, "manual", next_app_id, None, BTreeMap::new()),
            WorkflowExecutionMode::ZeroTokenWorkflow,
            false,
            Some((app_id, "run")),
            true,
        );
    }

    assert_eq!(MAX_PLUGIN_INVOKE_DEPTH, 4);
    let ok_depth_4 = svc.run_workflow_now("wf_depth_1", false, json!({})).await.expect("depth 4");
    assert_eq!(ok_depth_4.status, WorkflowRunStatus::Completed, "err={:?}", ok_depth_4.error);

    let too_deep = svc.run_workflow_now("wf_depth_0", false, json!({})).await.expect("depth 5");
    assert_eq!(too_deep.status, WorkflowRunStatus::Failed);
    assert!(too_deep.error.as_deref().unwrap_or("").contains("max depth exceeded"));
}

struct CountingCustomPluginBackend {
    calls: AtomicUsize,
}

#[async_trait]
impl WorkflowPluginBackend for CountingCustomPluginBackend {
    async fn invoke_plugin(&self, req: &PluginInvokeRequest) -> Result<PluginInvokeOutcome, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(PluginInvokeOutcome::Completed {
            output: json!({ "custom_app": req.app_id, "depth": req.depth }),
            summary: Some(format!("custom:{}", req.app_id)),
            markdown: None,
            notify: true,
            tokens_used: 0,
        })
    }
}

#[tokio::test]
async fn plugin_invoke_validator_backward_compat_serde_and_backend_override() {
    let legacy_json = json!({
        "type": "ai_step",
        "prompt_template": "Daily brief",
        "model": "gpt-5",
        "max_tokens": 500
    });
    let parsed: FlowNodeKind = serde_json::from_value(legacy_json).expect("legacy AiStep serde");
    match &parsed {
        FlowNodeKind::AiStep { bound_plugin_app_ids, bound_plugin_automation_id, .. } => {
            assert!(bound_plugin_app_ids.is_empty());
            assert!(bound_plugin_automation_id.is_none());
        }
        other => panic!("expected AiStep, got {other:?}"),
    }
    let reserialized = serde_json::to_string(&parsed).expect("reserialize");
    assert!(!reserialized.contains("bound_plugin_app_ids"));
    assert!(!reserialized.contains("bound_plugin_automation_id"));

    let bad_wf = DurableWorkflow {
        workflow_id: "wf_bad_plugin_refs".to_string(),
        name: "Bad Plugin Refs".to_string(),
        version: 1,
        description: String::new(),
        nodes: vec![
            FlowNode::new(
                "run_bad",
                "Bad Plugin",
                FlowNodeKind::Run {
                    ops: vec![
                        RunOp::PluginInvoke {
                            app_id: "  ".to_string(),
                            automation_id: None,
                            params: BTreeMap::new(),
                            output_key: None,
                        },
                        RunOp::PluginInvoke {
                            app_id: "../escape".to_string(),
                            automation_id: Some("a/b".to_string()),
                            params: BTreeMap::new(),
                            output_key: None,
                        },
                    ],
                    max_loop_items: 8,
                },
            ),
            FlowNode::new(
                "bot_bad",
                "Bad Bot",
                FlowNodeKind::AiStep {
                    prompt_template: "Run plugin".to_string(),
                    model: None,
                    max_tokens: None,
                    bound_plugin_app_ids: vec!["../secret".to_string()],
                    bound_plugin_automation_id: Some("bad/id".to_string()),
                },
            ),
        ],
        self_heal: SelfHealPolicy::default(),
    };
    let report = validate_workflow(&bad_wf, WorkflowExecutionMode::HybridWorkflow, None);
    assert!(!report.valid);
    assert!(report.issues.len() >= 5, "issues: {:?}", report.issues);

    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("override.db")).expect("db"));
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows"));
    register_python_plugin(&svc, "wf_plug_disabled", "com.fabushi.disabled-plug", "run", "print('x')", false);
    register_wf(
        &svc,
        DurableWorkflow::plugin_invoke("wf_call_disabled", "Call Disabled", "manual", "com.fabushi.disabled-plug", Some("run".to_string()), BTreeMap::new()),
        WorkflowExecutionMode::ZeroTokenWorkflow,
        false,
        None,
        true,
    );
    let disabled_run = svc.run_workflow_now("wf_call_disabled", false, json!({})).await.expect("disabled run");
    assert_eq!(disabled_run.status, WorkflowRunStatus::Failed);
    assert!(disabled_run.error.as_deref().unwrap_or("").contains("disabled"));

    let custom = Arc::new(CountingCustomPluginBackend { calls: AtomicUsize::new(0) });
    svc.set_plugin_backend(custom.clone());
    register_wf(
        &svc,
        DurableWorkflow::plugin_invoke("wf_custom_plug", "Custom", "manual", "com.fabushi.virtual-plugin", None, BTreeMap::new()),
        WorkflowExecutionMode::ZeroTokenWorkflow,
        false,
        None,
        true,
    );
    let run = svc.run_workflow_now("wf_custom_plug", false, json!({})).await.expect("custom run");
    assert_eq!(run.status, WorkflowRunStatus::Completed);
    assert_eq!(custom.calls.load(Ordering::SeqCst), 1);
    assert_eq!(run.step_outputs["run_plugin"]["plugin"]["output"]["custom_app"], json!("com.fabushi.virtual-plugin"));
    assert_eq!(run.step_outputs["run_plugin"]["plugin"]["output"]["depth"], json!(1));
}

fn register_owned_wf(
    svc: &FabushiWorkflowService,
    owner_user_id: Option<&str>,
    workflow: DurableWorkflow,
    plugin_meta: Option<(&str, &str)>,
) {
    svc.create_workflow(CreateWorkflowInput {
        owner_bot_id: None,
        owner_user_id: owner_user_id.map(str::to_string),
        target_chat_id: None,
        deliver_to_chat: false,
        mode: WorkflowExecutionMode::ZeroTokenWorkflow,
        workflow,
        schedule: None,
        misfire_policy: MisfirePolicy::default(),
        enabled: true,
        source_plugin_app_id: plugin_meta.map(|(app, _)| app.to_string()),
        source_plugin_automation_id: plugin_meta.map(|(_, aid)| aid.to_string()),
        has_plugin_ui: false,
    })
    .expect("register owned workflow");
}

fn transform_plugin_wf(wf_id: &str, label: &str) -> DurableWorkflow {
    DurableWorkflow {
        workflow_id: wf_id.to_string(),
        name: label.to_string(),
        version: 1,
        description: String::new(),
        nodes: vec![
            FlowNode::new("trigger", "Trigger", FlowNodeKind::Trigger { source: "manual".to_string() }),
            FlowNode::new(
                "out",
                "Out",
                FlowNodeKind::Run {
                    ops: vec![RunOp::Transform {
                        value: json!({ "summary": label, "owner_tag": label }),
                        output_key: None,
                    }],
                    max_loop_items: 8,
                },
            ),
        ],
        self_heal: SelfHealPolicy::default(),
    }
}

#[tokio::test]
async fn multi_tenant_plugin_invoke_blocks_cross_tenant_and_depth2_shared_escape() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("tenant_iso.db")).expect("db"));
    let svc = FabushiWorkflowService::new(db, dir.path().join("workflows"));

    // Tenant B private plugin
    register_owned_wf(
        &svc,
        Some("tenant_b"),
        transform_plugin_wf("wf_b_secret", "TENANT_B_SECRET"),
        Some(("com.victim.plugin", "secret")),
    );
    // Shared plugin (`owner_user_id: None`) & Tenant A private override for same app_id
    register_owned_wf(
        &svc,
        None,
        transform_plugin_wf("wf_shared_ok", "SHARED_PLUGIN_OK"),
        Some(("com.fabushi.shared-tool", "run")),
    );
    register_owned_wf(
        &svc,
        None,
        transform_plugin_wf("wf_shared_dual", "SHARED_COPY"),
        Some(("com.fabushi.dual", "run")),
    );
    register_owned_wf(
        &svc,
        Some("tenant_a"),
        transform_plugin_wf("wf_a_dual", "TENANT_A_OWN_COPY"),
        Some(("com.fabushi.dual", "run")),
    );
    // Shared plugin (`owner_user_id: None`) that attempts to chain to Tenant B's private plugin!
    register_owned_wf(
        &svc,
        None,
        DurableWorkflow::plugin_invoke(
            "wf_shared_trampoline",
            "Shared Trampoline",
            "manual",
            "com.victim.plugin",
            Some("secret".to_string()),
            BTreeMap::new(),
        ),
        Some(("com.fabushi.shared-trampoline", "hop")),
    );

    // 1. Tenant A directly calling Tenant B's plugin MUST fail closed with tenant-distinct error.
    register_owned_wf(
        &svc,
        Some("tenant_a"),
        DurableWorkflow::plugin_invoke("wf_a_calls_b", "A->B", "manual", "com.victim.plugin", None, BTreeMap::new()),
        None,
    );
    let cross = svc.run_workflow_now("wf_a_calls_b", false, json!({})).await.expect("a->b run");
    assert_eq!(cross.status, WorkflowRunStatus::Failed);
    let cross_err = cross.error.as_deref().unwrap_or("");
    assert!(cross_err.contains("no accessible plugin automations"), "unexpected err: {cross_err}");
    assert!(!cross_err.contains("no registered plugin automations found"));

    // 2. Tenant A calling its own plugin prefers Tenant A's copy over shared; shared plugin also works.
    register_owned_wf(
        &svc,
        Some("tenant_a"),
        DurableWorkflow::plugin_invoke("wf_a_calls_own", "A->Own", "manual", "com.fabushi.dual", None, BTreeMap::new()),
        None,
    );
    let own_run = svc.run_workflow_now("wf_a_calls_own", false, json!({})).await.expect("a->own");
    assert_eq!(own_run.status, WorkflowRunStatus::Completed);
    assert_eq!(own_run.step_outputs["run_plugin"]["plugin"]["output"]["owner_tag"], json!("TENANT_A_OWN_COPY"));

    register_owned_wf(
        &svc,
        Some("tenant_a"),
        DurableWorkflow::plugin_invoke("wf_a_calls_shared", "A->Shared", "manual", "com.fabushi.shared-tool", None, BTreeMap::new()),
        None,
    );
    let shared_run = svc.run_workflow_now("wf_a_calls_shared", false, json!({})).await.expect("a->shared");
    assert_eq!(shared_run.status, WorkflowRunStatus::Completed);
    assert_eq!(shared_run.step_outputs["run_plugin"]["plugin"]["output"]["owner_tag"], json!("SHARED_PLUGIN_OK"));

    // 3. Tenant A calling shared trampoline -> Tenant B's private plugin MUST fail closed at depth 2!
    register_owned_wf(
        &svc,
        Some("tenant_a"),
        DurableWorkflow::plugin_invoke("wf_a_depth2_escape", "A->Shared->B", "manual", "com.fabushi.shared-trampoline", None, BTreeMap::new()),
        None,
    );
    let depth2 = svc.run_workflow_now("wf_a_depth2_escape", false, json!({})).await.expect("a->shared->b");
    assert_eq!(depth2.status, WorkflowRunStatus::Failed);
    let depth2_err = depth2.error.as_deref().unwrap_or("");
    assert!(depth2_err.contains("no accessible plugin automations"), "expected depth-2 tenant block, got: {depth2_err}");

    // 4. Single-user Desktop caller (`owner_user_id: None`) retains compatibility with local plugins.
    register_owned_wf(
        &svc,
        None,
        DurableWorkflow::plugin_invoke("wf_desktop_local", "Desktop->Local", "manual", "com.victim.plugin", None, BTreeMap::new()),
        None,
    );
    let local_run = svc.run_workflow_now("wf_desktop_local", false, json!({})).await.expect("desktop->local");
    assert_eq!(local_run.status, WorkflowRunStatus::Completed);
    assert_eq!(local_run.step_outputs["run_plugin"]["plugin"]["output"]["owner_tag"], json!("TENANT_B_SECRET"));
}

