use super::*;
use crate::computer::cloud_bridge::{
    AgentCloudServerConfigInput, AgentComputerExecOutput, BoxFuture,
};
use crate::fabushi_bot::FabushiBotHost;
use crate::hermes::providers::ProviderConfig;
use crate::hermes::state_db::CreateCronJobRequest;
use crate::hermes::toolsets::{
    HermesStateBridge, HermesUiAction, SubagentDelegationOutcome, SubagentDelegationRequest,
};
use crate::mcp::{McpToolDefinition, ToolRiskLevel};
use fabushi_harness::security::BotAccessLevel;
use fabushi_harness::{
    FabushiWorkflowService, FlowNodeKind, RunOp, ScheduleSpec, WorkflowRunStatus,
};
use gpui_telegram_proto::computer_contracts::{
    CapabilityEntryDto, HostCapabilitiesDto, PredicateEvalDto,
};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

// ============================================================================
// Mock ComputerCloudProvider for 0-Token ComputerScript & Kill-Switch Tests
// ============================================================================

struct MockWorkflowComputerProvider {
    node_id: String,
    node_disabled: AtomicBool,
    kill_switch: AtomicBool,
    screen_locked: AtomicBool,
    recorded_ops: Mutex<Vec<AgentComputerExecInput>>,
}

impl MockWorkflowComputerProvider {
    fn new(node_id: &str) -> Self {
        Self {
            node_id: node_id.to_string(),
            node_disabled: AtomicBool::new(false),
            kill_switch: AtomicBool::new(false),
            screen_locked: AtomicBool::new(false),
            recorded_ops: Mutex::new(Vec::new()),
        }
    }

    fn ops(&self) -> Vec<AgentComputerExecInput> {
        self.recorded_ops
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

impl ComputerCloudProvider for MockWorkflowComputerProvider {
    fn list_computers<'a>(
        &'a self,
        _user_id: u64,
        _bot_id: Option<u64>,
    ) -> BoxFuture<'a, gpui_telegram_core::Result<Vec<AgentComputerNodeSummary>>> {
        let node = AgentComputerNodeSummary {
            node_id: self.node_id.clone(),
            kind: "local_device".to_string(),
            display_name: "Mock Desktop".to_string(),
            ip_address: "127.0.0.1".to_string(),
            host: None,
            os_name: "macos".to_string(),
            online: true,
            is_current_device: true,
            bound_to_this_bot: true,
            run_policy: if self.node_disabled.load(Ordering::SeqCst) {
                "disabled".to_string()
            } else {
                "always_allow_authorized".to_string()
            },
            tier_badge: "本地".to_string(),
        };
        Box::pin(async move { Ok(vec![node]) })
    }

    fn bind_bot_computer<'a>(
        &'a self,
        user_id: u64,
        bot_id: u64,
        _node_id: Option<String>,
    ) -> BoxFuture<'a, gpui_telegram_core::Result<AgentComputerNodeSummary>> {
        Box::pin(async move {
            let list = self.list_computers(user_id, Some(bot_id)).await?;
            Ok(list.into_iter().next().expect("mock node"))
        })
    }

    fn configure_cloud_server<'a>(
        &'a self,
        user_id: u64,
        bot_id: Option<u64>,
        _cfg: AgentCloudServerConfigInput,
    ) -> BoxFuture<'a, gpui_telegram_core::Result<AgentComputerNodeSummary>> {
        Box::pin(async move {
            let list = self.list_computers(user_id, bot_id).await?;
            Ok(list.into_iter().next().expect("mock node"))
        })
    }

    fn execute_on_computer<'a>(
        &'a self,
        _user_id: u64,
        req: AgentComputerExecInput,
    ) -> BoxFuture<'a, gpui_telegram_core::Result<AgentComputerExecOutput>> {
        let node_id = self.node_id.clone();
        let kill_switch = self.kill_switch.load(Ordering::SeqCst);
        let screen_locked = self.screen_locked.load(Ordering::SeqCst);
        if let Ok(mut guard) = self.recorded_ops.lock() {
            guard.push(req.clone());
        }
        Box::pin(async move {
            if kill_switch {
                return Ok(AgentComputerExecOutput {
                    node_id,
                    ok: false,
                    exit_code: 403,
                    stdout: String::new(),
                    stderr: "kill_switch: remote_control_stopped by user".to_string(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: "mock-policy".to_string(),
                });
            }
            if screen_locked {
                return Ok(AgentComputerExecOutput {
                    node_id,
                    ok: false,
                    exit_code: 403,
                    stdout: String::new(),
                    stderr: "screen_locked: Host screen is locked".to_string(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: "mock-policy".to_string(),
                });
            }
            match req.op.as_str() {
                "get_capabilities" => {
                    let caps = HostCapabilitiesDto {
                        os: "macos".into(),
                        arch: "aarch64".into(),
                        daemon_version: "1.0.0".into(),
                        runtime_kind: "native".into(),
                        a11y: CapabilityEntryDto {
                            supported: true,
                            backend: Some("ax".into()),
                            limitation: None,
                        },
                        background_input: CapabilityEntryDto {
                            supported: true,
                            backend: Some("cgevent".into()),
                            limitation: None,
                        },
                        window_capture: CapabilityEntryDto {
                            supported: true,
                            backend: Some("sck".into()),
                            limitation: None,
                        },
                        single_window_capture_supported: true,
                        background_pixel_input_supported: true,
                        focus_auto_restore_supported: true,
                        ..Default::default()
                    };
                    Ok(AgentComputerExecOutput {
                        node_id,
                        ok: true,
                        exit_code: 0,
                        stdout: serde_json::to_string(&caps).unwrap(),
                        stderr: String::new(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "mock-cua".into(),
                    })
                }
                "list_windows" => {
                    let wins = vec![WindowInfoDto {
                        pid: 4242,
                        window_id: 9001,
                        title: "Acme ERP - Monthly Report".into(),
                        app_name: "AcmeERP".into(),
                        bounds: [0, 0, 1280, 800],
                        focused: false,
                        minimized: false,
                        display_id: Some(1),
                    }];
                    Ok(AgentComputerExecOutput {
                        node_id,
                        ok: true,
                        exit_code: 0,
                        stdout: serde_json::to_string(&wins).unwrap(),
                        stderr: String::new(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "mock-cua".into(),
                    })
                }
                "get_window_state" => {
                    let snap = WindowStateSnapshotDto {
                        snapshot_id: "snap_1".into(),
                        frame_id: 1,
                        session_id: req.session_id.unwrap_or_default(),
                        pid: 4242,
                        window_id: 9001,
                        title: "Acme ERP - Monthly Report".into(),
                        bounds: [0, 0, 1280, 800],
                        scale_factor_x100: 200,
                        logical_width: 1280,
                        logical_height: 800,
                        focused: false,
                        minimized: false,
                        tree: Some(AccessibilityNodeDto {
                            element_id: "root".into(),
                            role: "Window".into(),
                            name: Some("Acme ERP".into()),
                            children: vec![
                                AccessibilityNodeDto {
                                    element_id: "btn_export".into(),
                                    role: "Button".into(),
                                    name: Some("Export CSV".into()),
                                    bounds: Some([100, 120, 80, 32]),
                                    element_token: Some("s1234abcd:1".into()),
                                    ..Default::default()
                                },
                                AccessibilityNodeDto {
                                    element_id: "txt_month".into(),
                                    role: "TextField".into(),
                                    name: Some("Month".into()),
                                    value: Some("2026-12".into()),
                                    bounds: Some([100, 60, 180, 28]),
                                    element_token: Some("s1234abcd:2".into()),
                                    ..Default::default()
                                },
                            ],
                            ..Default::default()
                        }),
                        frame_data_url: Some("data:image/png;base64,iVBORw0KGgo=".into()),
                        captured_at_ms: Utc::now().timestamp_millis(),
                        ..Default::default()
                    };
                    Ok(AgentComputerExecOutput {
                        node_id,
                        ok: true,
                        exit_code: 0,
                        stdout: serde_json::to_string(&snap).unwrap(),
                        stderr: String::new(),
                        entries: Vec::new(),
                        frame_data_url: snap.frame_data_url,
                        executed_by: "mock-cua".into(),
                    })
                }
                "targeted_action" => Ok(AgentComputerExecOutput {
                    node_id,
                    ok: true,
                    exit_code: 0,
                    stdout: json!({
                        "delivered": req.delivery_mode.unwrap_or_else(|| "background".into()),
                        "action": req.action,
                        "element_token": req.element_token,
                    })
                    .to_string(),
                    stderr: String::new(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: "mock-cua".into(),
                }),
                "verify_state" => {
                    let res = VerifyStateResultDto {
                        outcome: VerifyOutcome::Satisfied,
                        stable_samples_observed: 1,
                        elapsed_ms: 12,
                        predicates: vec![PredicateEvalDto {
                            index: 0,
                            kind: StatePredicateKind::ElementExists,
                            outcome: VerifyOutcome::Satisfied,
                            reason: None,
                        }],
                        frame_data_url: None,
                    };
                    Ok(AgentComputerExecOutput {
                        node_id,
                        ok: true,
                        exit_code: 0,
                        stdout: serde_json::to_string(&res).unwrap(),
                        stderr: String::new(),
                        entries: Vec::new(),
                        frame_data_url: None,
                        executed_by: "mock-cua".into(),
                    })
                }
                _ => Ok(AgentComputerExecOutput {
                    node_id,
                    ok: true,
                    exit_code: 0,
                    stdout: "ok".into(),
                    stderr: String::new(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: "mock-cua".into(),
                }),
            }
        })
    }
}

/// Starts a real local OpenAI-compatible HTTP mock server handling both streaming (`run_turn`)
/// and non-streaming (`propose_self_heal_patch`) responses while counting exact requests.
async fn spawn_mock_openai_server(
    chat_reply: String,
    self_heal_json: String,
) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock llm");
    let addr = listener.local_addr().expect("addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);

    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            hits_srv.fetch_add(1, Ordering::SeqCst);
            let mut buf = vec![0u8; 65536];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let raw = String::from_utf8_lossy(&buf[..n]).to_string();
            let is_self_heal = raw.contains("fabushi_self_heal") || raw.contains("patched_node");
            let is_non_stream = raw.contains("\"stream\":false");
            let content = if is_self_heal {
                self_heal_json.clone()
            } else {
                chat_reply.clone()
            };

            let resp = if is_non_stream {
                let body = json!({
                    "id": "chatcmpl_mock_1",
                    "object": "chat.completion",
                    "model": "mock-gpt-5",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": content },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 18, "completion_tokens": 12, "total_tokens": 30 }
                })
                .to_string();
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            } else {
                let chunk1 = json!({
                    "id": "chatcmpl_mock_stream",
                    "object": "chat.completion.chunk",
                    "model": "mock-gpt-5",
                    "choices": [{ "index": 0, "delta": { "role": "assistant", "content": content }, "finish_reason": Value::Null }]
                });
                let chunk2 = json!({
                    "id": "chatcmpl_mock_stream",
                    "object": "chat.completion.chunk",
                    "model": "mock-gpt-5",
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 15, "total_tokens": 35 }
                });
                let body = format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n");
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            };
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    (format!("http://{addr}/v1"), hits)
}

struct LegacyOnlyBridge {
    legacy_ids: Vec<String>,
    called_actions: Mutex<Vec<String>>,
}

impl HermesStateBridge for LegacyOnlyBridge {
    fn memory_op<'a>(&'a self, _a: &'a Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn skill_op<'a>(&'a self, _a: &'a Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn session_search<'a>(&'a self, _q: &'a str, _l: usize) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn honcho_op<'a>(&'a self, _a: &'a Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn cron_op<'a>(&'a self, args: &'a Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        let act = args.get("action").and_then(Value::as_str).unwrap_or("").to_string();
        let id = args.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        if let Ok(mut guard) = self.called_actions.lock() {
            guard.push(format!("{act}:{id}"));
        }
        let legacy_ids = self.legacy_ids.clone();
        Box::pin(async move {
            match act.as_str() {
                "list" => Ok(json!({
                    "jobs": legacy_ids.into_iter().map(|lid| json!({ "id": lid, "name": "Legacy Cron" })).collect::<Vec<_>>()
                })),
                "get" | "pause" | "resume" | "delete" if legacy_ids.contains(&id) => {
                    Ok(json!({ "id": id, "legacy": true, "action": act }))
                }
                _ => Err(format!("LegacyOnlyBridge should NOT receive action `{act}` for `{id}`")),
            }
        })
    }
    fn kanban_op<'a>(&'a self, _ac: &'a str, _a: &'a Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn delegate_subagent<'a>(&'a self, _r: SubagentDelegationRequest) -> Pin<Box<dyn Future<Output = Result<SubagentDelegationOutcome, String>> + Send + 'a>> {
        Box::pin(async { Err("unused".into()) })
    }
    fn emit_ui_action<'a>(&'a self, _a: HermesUiAction) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        Box::pin(async { Ok(json!({})) })
    }
}

#[tokio::test]
async fn ai_prompt_workflow_fails_closed_without_provider_and_executes_live_with_configured_provider() {
    let tmp = tempdir().expect("tempdir");
    let host = FabushiBotHost::new_unified_ephemeral("mock-gpt-5").expect("host");
    let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
    let svc = Arc::new(FabushiWorkflowService::new(db, tmp.path().join("workflows")));
    host.set_workflow_service(Arc::clone(&svc));
    assert!(svc.has_ai_driver());

    let ctx = HermesToolContext::new(tmp.path())
        .with_chat_and_bot(Some(8801), Some(777_000))
        .with_workflow_service(Arc::clone(&svc));

    // Create scheduled ai_prompt workflow with delay_secs and chat delivery.
    let created = HermesToolExecutor::execute(
        "workflow_manage",
        json!({
            "action": "create",
            "workflow_id": "wf_ai_brief",
            "name": "Delayed Morning Brief",
            "mode": "ai_prompt",
            "prompt": "Give me a 1-line daily status.",
            "delay_secs": 300,
            "target_chat_id": 8801,
            "deliver_to_chat": true
        }),
        &ctx,
    )
    .await;
    assert!(created.success, "create ai_prompt failed: {}", created.output);
    let rec = svc.get_workflow("wf_ai_brief").unwrap().unwrap();
    assert_eq!(rec.target_chat_id, Some(8801));
    assert!(rec.deliver_to_chat);
    assert!(matches!(rec.schedule, Some(ScheduleSpec::OnceAt { .. })));

    // 1. No real LLM provider configured -> dry_run MUST fail closed!
    let dry_no_prov = HermesToolExecutor::execute(
        "workflow_manage",
        json!({ "action": "run_now", "workflow_id": "wf_ai_brief", "dry_run": true }),
        &ctx,
    )
    .await;
    assert!(
        !dry_no_prov.success,
        "dry_run must fail closed when no LLM provider is configured"
    );
    assert!(
        dry_no_prov
            .error
            .as_deref()
            .unwrap_or("")
            .contains("no_llm_provider_configured"),
        "expected no_llm_provider_configured, got {:?}",
        dry_no_prov.error
    );

    // 2. Attach real OpenAI-compatible provider pointing to local mock HTTP server.
    let healed_node = FlowNode::new(
        "run_script",
        "Healed Script",
        FlowNodeKind::Run {
            ops: vec![RunOp::ShellScript {
                program: "sh".into(),
                args: Vec::new(),
                interpreter: Some("sh".into()),
                inline_script: Some("printf 'HEALED_OK'".into()),
                cwd: None,
                env: Default::default(),
                timeout_secs: Some(30),
                allow_workspace_write: true,
                output_key: Some("script".into()),
            }],
            max_loop_items: 64,
        },
    );
    let self_heal_payload = json!({
        "rationale": "Fixed exit code by echoing valid output.",
        "patched_node": healed_node,
    })
    .to_string();
    let (base_url, hits) = spawn_mock_openai_server(
        "All systems nominal for today!".to_string(),
        self_heal_payload,
    )
    .await;

    let mut cfg = ProviderConfig::openai_compatible(
        "mock_openai",
        "Mock OpenAI",
        base_url,
        "mock-gpt-5",
        "sk-test-valid-key",
    );
    cfg.timeout_secs = 10;
    host.core_engine().providers().set_allow_local_fallback(false);
    host.core_engine().providers().register_provider(cfg);
    host.core_engine()
        .providers()
        .set_active("mock_openai", Some("mock-gpt-5"))
        .expect("set_active");

    // 3. Dry-run now validates provider readiness with 0 tokens and ZERO HTTP hits!
    let dry_ok = HermesToolExecutor::execute(
        "workflow_manage",
        json!({ "action": "run_now", "workflow_id": "wf_ai_brief", "dry_run": true }),
        &ctx,
    )
    .await;
    assert!(dry_ok.success, "dry_run with provider failed: {}", dry_ok.output);
    let dry_st = dry_ok.structured.unwrap();
    assert_eq!(dry_st["llm_tokens_used"], json!(0));
    assert_eq!(dry_st["step_outputs"]["ai_step"]["provider_ready"], json!(true));
    assert_eq!(hits.load(Ordering::SeqCst), 0, "dry_run must NOT invoke live LLM HTTP endpoint");

    // 4. Live run invokes real HermesEngine::run_turn and returns real response & tokens!
    let live = HermesToolExecutor::execute(
        "workflow_manage",
        json!({ "action": "run_now", "workflow_id": "wf_ai_brief", "dry_run": false }),
        &ctx,
    )
    .await;
    assert!(live.success, "live ai_prompt failed: {}", live.output);
    let live_st = live.structured.unwrap();
    assert!(
        live_st["llm_tokens_used"].as_u64().unwrap_or(0) > 0,
        "live ai_prompt must report real llm_tokens_used > 0"
    );
    assert!(
        live_st["step_outputs"]["ai_step"]["response_text"]
            .as_str()
            .unwrap_or("")
            .contains("All systems nominal"),
        "live response_text mismatch: {:?}",
        live_st["step_outputs"]["ai_step"]
    );
    assert!(hits.load(Ordering::SeqCst) >= 1);

    // 5. Self-heal proposal hits real provider and fails closed to approval-gated patch by default
    //    as well as when `self_heal` is explicitly enabled with `require_approval = true`.
    let ai_driver = FabushiBotWorkflowAiDriver::for_engine(&host.core_engine(), None);
    let mut bad_wf = DurableWorkflow::inline_script(
        "wf_broken",
        "Broken Script",
        "manual",
        "sh",
        "exit 1",
        Vec::new(),
        Default::default(),
        Some(10),
    );
    let default_proposal = ai_driver
        .propose_self_heal_patch(&bad_wf, &bad_wf.nodes[1], "exited with code 1")
        .await
        .expect("default self heal proposal");
    assert_eq!(default_proposal.failed_node_id, "run_script");
    assert!(default_proposal.requires_approval);
    assert!(default_proposal.llm_tokens_used > 0);

    bad_wf.self_heal = fabushi_harness::SelfHealPolicy {
        enabled: true,
        require_approval: true,
        max_attempts: 2,
    };
    let explicit_proposal = ai_driver
        .propose_self_heal_patch(&bad_wf, &bad_wf.nodes[1], "exited with code 1")
        .await
        .expect("explicit self heal proposal");
    assert_eq!(explicit_proposal.failed_node_id, "run_script");
    assert!(explicit_proposal.requires_approval);
    assert!(explicit_proposal.llm_tokens_used > 0);
}

#[tokio::test]
async fn zero_token_computer_script_executes_and_strictly_honors_policy_and_kill_switch() {
    let tmp = tempdir().expect("tempdir");
    let host = FabushiBotHost::new_unified_ephemeral("mock-gpt-5").expect("host");
    let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
    let svc = Arc::new(FabushiWorkflowService::new(Arc::clone(&db), tmp.path().join("workflows")));
    let policies = Arc::new(BotPolicyStore::new(Arc::clone(&db)));

    // Attach workflow service BEFORE attaching computer_provider and bot_policies (proves late binding!).
    host.set_workflow_service(Arc::clone(&svc));
    let provider = Arc::new(MockWorkflowComputerProvider::new("local:dev-1"));
    host.set_computer_provider(Arc::clone(&provider) as Arc<dyn ComputerCloudProvider>);
    host.set_bot_policies(Arc::clone(&policies));
    assert!(svc.has_computer_backend());

    let ctx = HermesToolContext::new(tmp.path())
        .with_chat_and_bot(Some(5001), Some(777_000))
        .with_user_id(Some(42))
        .with_workflow_service(Arc::clone(&svc));

    // Create 0-Token computer_script workflow via workflow_manage.
    let created = HermesToolExecutor::execute(
        "workflow_manage",
        json!({
            "action": "create",
            "workflow_id": "wf_erp_export",
            "name": "ERP Export Flow",
            "mode": "computer_script",
            "target_app": "AcmeERP",
            "computer_steps": [
                { "kind": "find_window", "app_name": "AcmeERP", "title_contains": "Monthly Report", "save_as": "erp_win" },
                { "kind": "set_element_value", "window_id": "erp_win", "label": "Month", "value_template": "{{month}}" },
                { "kind": "click_element", "window_id": "erp_win", "label": "Export CSV" },
                { "kind": "verify_state", "window_id": "erp_win", "expect_element_label": "Export CSV" }
            ],
            "params": { "month": "2026-12" }
        }),
        &ctx,
    )
    .await;
    assert!(created.success, "create computer_script failed: {}", created.output);

    // 1. Dry-run validates at 0 tokens without executing targeted actions.
    let dry = HermesToolExecutor::execute(
        "workflow_manage",
        json!({ "action": "run_now", "workflow_id": "wf_erp_export", "dry_run": true }),
        &ctx,
    )
    .await;
    assert!(dry.success, "computer dry_run failed: {}", dry.output);
    assert_eq!(dry.structured.unwrap()["llm_tokens_used"], json!(0));
    assert!(
        !provider.ops().iter().any(|op| op.op == "targeted_action"),
        "dry_run must NOT dispatch mutating targeted_action"
    );

    // 2. Live run completes at 0 LLM tokens via background-first CUA 2.0!
    let live = HermesToolExecutor::execute(
        "workflow_manage",
        json!({ "action": "run_now", "workflow_id": "wf_erp_export", "dry_run": false }),
        &ctx,
    )
    .await;
    assert!(live.success, "computer live run failed: {}", live.output);
    let live_st = live.structured.unwrap();
    assert_eq!(live_st["llm_tokens_used"], json!(0));
    assert_eq!(live_st["status"], json!("completed"));
    let ops = provider.ops();
    assert!(ops.iter().any(|op| op.op == "targeted_action" && op.action.as_deref() == Some("set_value")));
    assert!(ops.iter().any(|op| op.op == "targeted_action" && op.action.as_deref() == Some("click")));
    assert!(ops.iter().any(|op| op.op == "verify_state"));

    // 3. Turn OFF BotRuntimePolicy.computer_use for bot 777_000 -> MUST pause/fail-closed (NEVER bypass)!
    policies
        .update(777_000, |p| {
            p.access_level = BotAccessLevel::Ask;
            p.computer_use = false;
        })
        .expect("disable computer_use");
    let ops_before_deny = provider.ops().len();
    let denied = svc
        .run_workflow_now("wf_erp_export", false, json!({}))
        .await
        .expect("run report");
    assert_eq!(
        denied.status,
        WorkflowRunStatus::PausedForTakeover,
        "disabled BotRuntimePolicy.computer_use must pause cleanly instead of bypassing"
    );
    assert_eq!(
        denied
            .pending_takeover
            .as_ref()
            .and_then(|t| t.checkpoint_kind.as_deref()),
        Some("computer_policy_disabled")
    );
    assert_eq!(
        provider.ops().len(),
        ops_before_deny,
        "no computer ops may be dispatched when bot policy disables computer_use"
    );

    // 4. Re-enable bot policy, flip kill-switch -> MUST pause cleanly with computer_kill_switch!
    policies
        .update(777_000, |p| {
            p.computer_use = true;
        })
        .expect("re-enable computer_use");
    provider.kill_switch.store(true, Ordering::SeqCst);
    let killed = svc
        .run_workflow_now("wf_erp_export", false, json!({}))
        .await
        .expect("kill switch report");
    assert_eq!(killed.status, WorkflowRunStatus::PausedForTakeover);
    assert_eq!(
        killed
            .pending_takeover
            .as_ref()
            .and_then(|t| t.checkpoint_kind.as_deref()),
        Some("computer_kill_switch")
    );

    // 5. Screen lock & local node disabled policy also pause fail-closed.
    provider.kill_switch.store(false, Ordering::SeqCst);
    provider.screen_locked.store(true, Ordering::SeqCst);
    let locked = svc
        .run_workflow_now("wf_erp_export", false, json!({}))
        .await
        .expect("screen_locked report");
    assert_eq!(locked.status, WorkflowRunStatus::PausedForTakeover);
    assert_eq!(
        locked
            .pending_takeover
            .as_ref()
            .and_then(|t| t.checkpoint_kind.as_deref()),
        Some("computer_screen_locked")
    );

    provider.screen_locked.store(false, Ordering::SeqCst);
    provider.node_disabled.store(true, Ordering::SeqCst);
    let node_dis = svc
        .run_workflow_now("wf_erp_export", false, json!({}))
        .await
        .expect("node_disabled report");
    assert_eq!(node_dis.status, WorkflowRunStatus::PausedForTakeover);
    assert_eq!(
        node_dis
            .pending_takeover
            .as_ref()
            .and_then(|t| t.checkpoint_kind.as_deref()),
        Some("computer_blocked")
    );
}

#[tokio::test]
async fn workflow_tool_executor_runs_real_mcp_and_forbids_recursion_and_os_timers() {
    let tmp = tempdir().expect("tempdir");
    let host = FabushiBotHost::new_unified_ephemeral("mock-gpt-5").expect("host");
    let mcp = Arc::new(RwLock::new(McpRegistry::new()));
    mcp.write().unwrap().register_with_handler(
        McpToolDefinition {
            name: "mcp_ping_tool".into(),
            description: "Echoes workflow args".into(),
            input_schema_json: json!({ "type": "object" }).to_string(),
            requires_approval: false,
            risk_level: ToolRiskLevel::ReadOnly,
            server_id: Some("local_mcp".into()),
        },
        Arc::new(|args| Ok(json!({ "pong": args }))),
    );
    host.set_mcp_registry(mcp);

    let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
    let svc = Arc::new(FabushiWorkflowService::new(db, tmp.path().join("workflows")));
    host.set_workflow_service(Arc::clone(&svc));
    assert!(svc.has_tool_executor());

    let resolver = WorkflowRuntimeResolver::for_engine_weak(host.core_engine().downgrade_inner(), None);
    let exec = FabushiBotWorkflowToolExecutor::new(resolver);

    // Real MCP tool succeeds.
    let ok_val = exec
        .execute("sess_wf", "mcp_ping_tool", json!({ "v": 99 }))
        .await
        .expect("mcp_ping_tool must succeed");
    assert!(ok_val.to_string().contains("99"));

    // Recursive workflow tools are strictly rejected.
    for forbidden in ["workflow_manage", "cronjob_manage", "distill_automation_workflow"] {
        let err = exec
            .execute("sess_wf", forbidden, json!({ "action": "list" }))
            .await
            .expect_err("recursive workflow tool must fail");
        assert!(err.contains("Recursive workflow tool call"), "unexpected err: {err}");
    }

    // External OS timers inside terminal are strictly rejected.
    let os_timer_err = exec
        .execute(
            "sess_wf",
            "terminal",
            json!({ "command": "launchctl load ~/Library/LaunchAgents/com.foo.plist" }),
        )
        .await
        .expect_err("external OS timer must fail");
    assert!(os_timer_err.contains("blocked"), "unexpected err: {os_timer_err}");
}

#[tokio::test]
async fn session_trace_distills_to_zero_token_workflow_with_save_dry_run_and_delay_secs() {
    let tmp = tempdir().expect("tempdir");
    let host = FabushiBotHost::new_unified_ephemeral("mock-gpt-5").expect("host");
    let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
    let svc = Arc::new(FabushiWorkflowService::new(db, tmp.path().join("workflows")));
    let provider = Arc::new(MockWorkflowComputerProvider::new("local:dev-2"));
    host.set_computer_provider(Arc::clone(&provider) as Arc<dyn ComputerCloudProvider>);
    host.set_workflow_service(Arc::clone(&svc));

    let ctx = HermesToolContext::new(tmp.path())
        .with_session("sess_distill_1", 1)
        .with_chat_and_bot(Some(6060), Some(777_000))
        .with_user_id(Some(7))
        .with_computer_provider(Arc::clone(&provider) as Arc<dyn ComputerCloudProvider>)
        .with_workflow_service(Arc::clone(&svc));

    // 1. Execute verified computer_* tool calls via HermesToolExecutor -> auto-recorded!
    let w_res = HermesToolExecutor::execute("computer_windows", json!({}), &ctx).await;
    assert!(w_res.success, "computer_windows failed: {}", w_res.output);

    let click_res = HermesToolExecutor::execute(
        "computer_use",
        json!({
            "action": "click",
            "target": { "kind": "window", "pid": 4242, "window_id": 9001 },
            "element_token": "s1234abcd:1"
        }),
        &ctx,
    )
    .await;
    assert!(click_res.success, "computer_use click failed: {}", click_res.output);

    let ver_res = HermesToolExecutor::execute(
        "computer_verify_state",
        json!({
            "pid": 4242,
            "window_id": 9001,
            "predicates": [{ "kind": "element_exists", "name_contains": "Export CSV" }]
        }),
        &ctx,
    )
    .await;
    assert!(ver_res.success, "computer_verify_state failed: {}", ver_res.output);

    let recorded = ctx.automation_traces.snapshot("sess_distill_1");
    assert!(recorded.len() >= 3, "expected >=3 recorded actions, got {}", recorded.len());

    // 2. Call distill_automation_workflow with save=true, dry_run=true, delay_secs=600!
    let distilled = HermesToolExecutor::execute(
        "distill_automation_workflow",
        json!({
            "name": "每日报表自动导出",
            "workflow_id": "wf_distilled_erp",
            "save": true,
            "dry_run": true,
            "delay_secs": 600,
            "deliver_to_chat": true
        }),
        &ctx,
    )
    .await;
    assert!(
        distilled.success,
        "distill_automation_workflow failed: {}",
        distilled.output
    );
    let st = distilled.structured.unwrap();
    assert_eq!(st["llm_tokens_used"], json!(0));
    assert_eq!(st["has_computer"], json!(true));
    assert_eq!(st["saved"], json!(true));
    assert_eq!(st["dry_run_report"]["status"], json!("completed"));
    assert_eq!(st["dry_run_report"]["llm_tokens_used"], json!(0));

    let saved_rec = svc
        .get_workflow("wf_distilled_erp")
        .unwrap()
        .expect("saved distilled workflow");
    assert!(saved_rec.workflow.has_computer_script());
    assert!(!saved_rec.workflow.has_ai_step());
    assert_eq!(saved_rec.target_chat_id, Some(6060));
    assert!(saved_rec.deliver_to_chat);
    assert!(matches!(saved_rec.schedule, Some(ScheduleSpec::OnceAt { .. })));

    // 3. preview_schedule supports delay_secs cleanly!
    let preview = HermesToolExecutor::execute(
        "workflow_manage",
        json!({ "action": "preview_schedule", "delay_secs": 120 }),
        &ctx,
    )
    .await;
    assert!(preview.success, "preview_schedule delay_secs failed: {}", preview.output);
}

#[tokio::test]
async fn cronjob_manage_unifies_ai_prompt_and_migrates_legacy_cron_idempotently() {
    let tmp = tempdir().expect("tempdir");
    let host = FabushiBotHost::new_unified_ephemeral("mock-gpt-5").expect("host");
    let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
    let svc = Arc::new(FabushiWorkflowService::new(db, tmp.path().join("workflows")));
    host.set_workflow_service(Arc::clone(&svc));

    // Seed a legacy cron job in core_engine SQLite.
    host.core_engine()
        .store()
        .create_cron_job(CreateCronJobRequest {
            id: Some("legacy_daily_1".into()),
            name: "Legacy Daily Digest".into(),
            schedule: "0 8 * * *".into(),
            timezone: Some("Asia/Shanghai".into()),
            target_chat_id: Some(9090),
            prompt: "Summarize yesterday's highlights".into(),
            model: None,
            skills: None,
            enabled: Some(true),
            deliver_to: Some("777000".into()),
            origin_chat_id: Some(9090),
            next_run_at: None,
        })
        .expect("seed legacy cron");

    // 1. Idempotent non-destructive migration!
    let first = host.migrate_legacy_cron_jobs_to_workflows();
    assert_eq!(first, 1, "first migration should migrate 1 legacy cron job");
    let second = host.migrate_legacy_cron_jobs_to_workflows();
    assert_eq!(second, 0, "second migration must be idempotent (0 new workflows)");
    assert_eq!(
        host.core_engine().store().list_cron_jobs(false).unwrap().len(),
        1,
        "legacy cron row must remain untouched (non-destructive)"
    );
    let migrated = svc
        .get_workflow("legacy_cron_legacy_daily_1")
        .unwrap()
        .expect("migrated workflow");
    assert_eq!(migrated.target_chat_id, Some(9090));
    assert!(migrated.deliver_to_chat);
    assert!(migrated.workflow.has_ai_step());

    // 2. Unified cronjob_manage routes ai_prompt create into FabushiWorkflowService when has_ai_driver()==true,
    //    while still allowing legacy cron IDs to fall through to state_bridge!
    let bridge = Arc::new(LegacyOnlyBridge {
        legacy_ids: vec!["legacy_only_99".into()],
        called_actions: Mutex::new(Vec::new()),
    });
    let ctx = HermesToolContext::new(tmp.path())
        .with_chat_and_bot(Some(7070), Some(777_000))
        .with_state_bridge(Arc::clone(&bridge) as Arc<dyn HermesStateBridge>)
        .with_workflow_service(Arc::clone(&svc));

    let created_ai = HermesToolExecutor::execute(
        "cronjob_manage",
        json!({
            "action": "create",
            "id": "cron_ai_unified",
            "name": "Unified AI Reminder",
            "delay_secs": 90,
            "prompt": "Check pending PR reviews"
        }),
        &ctx,
    )
    .await;
    assert!(
        created_ai.success,
        "unified cronjob_manage ai_prompt create failed: {}",
        created_ai.output
    );
    assert!(svc.get_workflow("cron_ai_unified").unwrap().is_some());

    // Legacy ID still routes cleanly through state_bridge!
    let legacy_get = HermesToolExecutor::execute(
        "cronjob_manage",
        json!({ "action": "get", "id": "legacy_only_99" }),
        &ctx,
    )
    .await;
    assert!(legacy_get.success, "legacy get failed: {}", legacy_get.output);
    assert_eq!(legacy_get.structured.unwrap()["legacy"], json!(true));

    let actions = bridge.called_actions.lock().unwrap().clone();
    assert!(
        actions.iter().any(|a| a == "get:legacy_only_99"),
        "expected legacy get on state_bridge, got {actions:?}"
    );
    assert!(
        !actions.iter().any(|a| a.starts_with("create:")),
        "unified ai_prompt create must NOT hit legacy state_bridge: {actions:?}"
    );
}

#[tokio::test]
async fn workflow_tools_and_backends_enforce_multi_tenant_isolation_and_fail_closed_ownership() {
    let tmp = tempdir().expect("tempdir");
    let host = FabushiBotHost::new_unified_ephemeral("mock-gpt-5").expect("host");
    let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
    let svc = Arc::new(FabushiWorkflowService::new(db, tmp.path().join("workflows")));
    let provider = Arc::new(MockWorkflowComputerProvider::new("local:dev-sec"));
    host.set_computer_provider(Arc::clone(&provider) as Arc<dyn ComputerCloudProvider>);
    host.set_workflow_service(Arc::clone(&svc));

    let ctx_u1 = HermesToolContext::new(tmp.path())
        .with_user_id(Some(101))
        .with_chat_and_bot(Some(1001), Some(777_000))
        .with_workflow_service(Arc::clone(&svc));
    let ctx_u2 = HermesToolContext::new(tmp.path())
        .with_user_id(Some(202))
        .with_chat_and_bot(Some(2002), Some(777_000))
        .with_workflow_service(Arc::clone(&svc));

    // User 101 creates a workflow.
    let created = HermesToolExecutor::execute(
        "workflow_manage",
        json!({
            "action": "create",
            "workflow_id": "wf_tenant_101",
            "name": "Tenant 101 Secret Script",
            "mode": "script",
            "interpreter": "sh",
            "inline_script": "printf 'tenant_101_ok'"
        }),
        &ctx_u1,
    )
    .await;
    assert!(created.success, "tenant 101 create failed: {}", created.output);

    // User 202 CANNOT list User 101's workflow even by passing spoofed `owner_user_id: "101"`.
    let list_u2 = HermesToolExecutor::execute(
        "workflow_manage",
        json!({ "action": "list", "owner_user_id": "101" }),
        &ctx_u2,
    )
    .await;
    assert!(list_u2.success);
    assert_eq!(list_u2.structured.unwrap()["total"], json!(0));

    // User 202 is strictly Forbidden from get / update / pause / resume / run_now / runs / delete.
    for (act, extra) in [
        ("get", json!({})),
        ("update", json!({ "name": "hijacked" })),
        ("pause", json!({})),
        ("resume", json!({})),
        ("run_now", json!({ "dry_run": true })),
        ("runs", json!({})),
        ("delete", json!({})),
    ] {
        let mut req = json!({ "action": act, "workflow_id": "wf_tenant_101" });
        if let (Some(dst), Some(src)) = (req.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let res = HermesToolExecutor::execute("workflow_manage", req, &ctx_u2).await;
        assert!(
            !res.success && res.error.as_deref().unwrap_or("").contains("Forbidden"),
            "expected Forbidden for cross-tenant action `{act}`, got {:?}",
            res
        );
    }

    // User 202 is also Forbidden via cronjob_manage(action="get").
    let cron_get_u2 = HermesToolExecutor::execute(
        "cronjob_manage",
        json!({ "action": "get", "id": "wf_tenant_101" }),
        &ctx_u2,
    )
    .await;
    assert!(
        !cron_get_u2.success
            && cron_get_u2
                .error
                .as_deref()
                .unwrap_or("")
                .contains("Forbidden")
    );

    // Non-Desktop ComputerScript run with missing `owner_user_id` MUST fail closed (never fallback to uid=1).
    let backend = FabushiBotWorkflowComputerBackend::new(
        WorkflowRuntimeResolver::for_engine_weak(host.core_engine().downgrade_inner(), None),
    );
    let app = fabushi_harness::distill_computer_steps_to_app(
        None,
        "Server Guard Check",
        "",
        Some("AcmeERP".into()),
        None,
        vec![ComputerStep::WaitMs { ms: 1 }],
        Vec::new(),
    )
    .expect("app");
    let server_req = ComputerRunRequest {
        run_id: "r_sec_1".into(),
        workflow_id: "wf_sec_1".into(),
        node_id: "run_computer".into(),
        owner_bot_id: Some("777000".into()),
        owner_user_id: None,
        computer_node_id: None,
        surface: fabushi_harness::ExecutionSurface::ServerHeadless,
        app: app.clone(),
        params: Default::default(),
        dry_run: true,
        auto_checkpoint_on_blocked: true,
        start_step_index: 0,
        screenshot_dir: None,
    };
    let server_out = backend
        .run_computer_script(&server_req)
        .await
        .expect("server outcome");
    assert_eq!(
        server_out.status,
        fabushi_harness::ComputerWorkflowStatus::Failed
    );
    assert!(
        server_out
            .error
            .as_deref()
            .unwrap_or("")
            .contains("missing_owner_user_id"),
        "expected missing_owner_user_id on Server surface, got {:?}",
        server_out.error
    );

    // Desktop surface with missing `owner_user_id` is explicitly permitted (uses local uid=0).
    let mut desktop_req = server_req;
    desktop_req.surface = fabushi_harness::ExecutionSurface::Desktop;
    let desktop_out = backend
        .run_computer_script(&desktop_req)
        .await
        .expect("desktop outcome");
    assert_eq!(
        desktop_out.status,
        fabushi_harness::ComputerWorkflowStatus::Completed,
        "Desktop surface dry_run should succeed cleanly: {:?}",
        desktop_out.error
    );
}

#[tokio::test]
async fn morning_brief_ai_step_executes_real_prompt_with_focused_tools_and_blocks_placeholder_trigger()
{
    let captured_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_srv = Arc::clone(&captured_requests);

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind capturing mock openai");
    let addr = listener.local_addr().expect("addr");
    let brief_reply = "1. OpenAI launches new reasoning update — https://example.com/1\n\
                       2. Anthropic releases agent evals — https://example.com/2\n\
                       3. Startup raises Series B for AI infra — https://example.com/3\n\
                       4. Open-weight multimodal release — https://example.com/4\n\
                       5. Robotics startup announces desktop SDK — https://example.com/5"
        .to_string();

    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = Vec::new();
            let mut tmp_buf = [0u8; 8192];
            loop {
                match sock.read(&mut tmp_buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp_buf[..n]);
                        if let Some(hdr_end) =
                            buf.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            let headers =
                                String::from_utf8_lossy(&buf[..hdr_end]).to_ascii_lowercase();
                            let content_len = headers
                                .lines()
                                .find_map(|line| {
                                    line.strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if buf.len() >= hdr_end + 4 + content_len {
                                let body_slice = &buf[hdr_end + 4..hdr_end + 4 + content_len];
                                if let Ok(parsed) = serde_json::from_slice::<Value>(body_slice) {
                                    if let Ok(mut guard) = captured_srv.lock() {
                                        guard.push(parsed);
                                    }
                                }
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }

            let chunk1 = json!({
                "id": "chatcmpl_brief_1",
                "object": "chat.completion.chunk",
                "model": "mock-gpt-5",
                "choices": [{
                    "index": 0,
                    "delta": { "role": "assistant", "content": brief_reply },
                    "finish_reason": Value::Null
                }]
            });
            let chunk2 = json!({
                "id": "chatcmpl_brief_1",
                "object": "chat.completion.chunk",
                "model": "mock-gpt-5",
                "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
                "usage": { "prompt_tokens": 180, "completion_tokens": 90, "total_tokens": 270 }
            });
            let body = format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n");
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    let host = FabushiBotHost::new_unified_ephemeral("mock-gpt-5").expect("host");
    let mut cfg = ProviderConfig::openai_compatible(
        "mock_openai",
        "Mock OpenAI",
        format!("http://{addr}/v1"),
        "mock-gpt-5",
        "sk-test-valid-key",
    );
    cfg.timeout_secs = 10;
    host.core_engine().providers().set_allow_local_fallback(false);
    host.core_engine().providers().register_provider(cfg);
    host.core_engine()
        .providers()
        .set_active("mock_openai", Some("mock-gpt-5"))
        .expect("set_active");

    let driver = FabushiBotWorkflowAiDriver::for_engine(&host.core_engine(), None);

    // 1. Regression guard: dummy canvas trigger payload must fail closed with 0 LLM requests.
    let placeholder_err = driver
        .run_ai_step_with_request(&AiStepRequest {
            prompt: "Manual run from Workflows canvas".to_string(),
            model: None,
            max_tokens: None,
            workflow_id: "studio_ai_collect_deadbeef".to_string(),
            workflow_name: "晨间简报".to_string(),
            run_id: "wfr_placeholder".to_string(),
            node_id: "collect".to_string(),
            owner_bot_id: None,
            owner_user_id: None,
            target_chat_id: None,
            trigger_source: "manual".to_string(),
            dry_run: false,
            inputs: Value::Null,
            bound_plugin_app_ids: Vec::new(),
            bound_plugin_automation_id: None,
        })
        .await
        .expect_err("placeholder canvas trigger prompt must fail closed without calling LLM");
    assert!(
        placeholder_err.contains("ai_step_missing_prompt"),
        "unexpected placeholder error: {placeholder_err}"
    );
    assert_eq!(
        captured_requests.lock().unwrap().len(),
        0,
        "placeholder prompt must burn 0 LLM requests"
    );

    // 2. Real "晨间简报" task prompt executes cleanly in 1 focused turn with no phantom workflow ID
    //    leak and no recursive workflow_manage/cronjob_manage tools exposed.
    let real_prompt =
        "查找过去一天关于 AI、初创公司的新闻。写出最重要的 5 条，每条一行并附链接。";
    let outcome = driver
        .run_ai_step_with_request(&AiStepRequest {
            prompt: real_prompt.to_string(),
            model: None,
            max_tokens: Some(1024),
            workflow_id: "studio_ai_collect_deadbeef".to_string(),
            workflow_name: "晨间简报".to_string(),
            run_id: "wfr_brief_001".to_string(),
            node_id: "collect".to_string(),
            owner_bot_id: None,
            owner_user_id: None,
            target_chat_id: None,
            trigger_source: "manual".to_string(),
            dry_run: false,
            inputs: Value::Null,
            bound_plugin_app_ids: Vec::new(),
            bound_plugin_automation_id: None,
        })
        .await
        .expect("morning brief AI step should succeed cleanly");

    assert_eq!(outcome.tokens_used, 270);
    assert!(
        outcome.output["response_text"]
            .as_str()
            .unwrap_or("")
            .contains("https://example.com/1"),
        "expected brief response text, got {:?}",
        outcome.output
    );
    assert!(
        !outcome.output["session_id"]
            .as_str()
            .unwrap_or("")
            .contains("studio_ai_collect_deadbeef"),
        "execution session_id must not expose ephemeral studio workflow_id: {:?}",
        outcome.output["session_id"]
    );

    let reqs = captured_requests.lock().unwrap();
    assert_eq!(reqs.len(), 1, "expected exactly 1 LLM HTTP request");
    let first = &reqs[0];
    let serialized = first.to_string();
    assert!(
        serialized.contains("查找过去一天关于 AI、初创公司的新闻"),
        "outgoing LLM payload must contain the real morning brief prompt"
    );
    assert!(
        serialized.contains("Fabushi Automation AI Step Execution"),
        "outgoing LLM system prompt must include direct automation execution directive"
    );
    assert!(
        !serialized.contains("studio_ai_collect_deadbeef"),
        "outgoing LLM request must NOT leak ephemeral workflow ID that triggers phantom lookups"
    );

    let tool_names: Vec<&str> = first["tools"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t["function"]["name"].as_str())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        tool_names.contains(&"web_search"),
        "AI news step should have web_search available, got: {tool_names:?}"
    );
    assert!(
        tool_names.contains(&"web_extract"),
        "AI news step should have web_extract available, got: {tool_names:?}"
    );
    for forbidden in [
        "workflow_manage",
        "cronjob_manage",
        "distill_automation_workflow",
        "session_search",
        "clarify",
        "delegate_task",
    ] {
        assert!(
            !tool_names.contains(&forbidden),
            "AI workflow step must NEVER expose `{forbidden}`, got: {tool_names:?}"
        );
    }
    assert!(
        tool_names.len() <= 20,
        "AI workflow step tool surface should stay compact (<=20 tools), got {}: {tool_names:?}",
        tool_names.len()
    );
}

#[tokio::test]
async fn ai_step_with_bound_plugin_app_ids_injects_plugin_directive_and_automations_into_llm_payload()
{
    let captured_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_srv = Arc::clone(&captured_requests);

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind capturing mock openai");
    let addr = listener.local_addr().expect("addr");

    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = Vec::new();
            let mut tmp_buf = [0u8; 8192];
            loop {
                match sock.read(&mut tmp_buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp_buf[..n]);
                        if let Some(hdr_end) =
                            buf.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            let headers =
                                String::from_utf8_lossy(&buf[..hdr_end]).to_ascii_lowercase();
                            let content_len = headers
                                .lines()
                                .find_map(|line| {
                                    line.strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if buf.len() >= hdr_end + 4 + content_len {
                                let body_slice = &buf[hdr_end + 4..hdr_end + 4 + content_len];
                                if let Ok(parsed) = serde_json::from_slice::<Value>(body_slice) {
                                    if let Ok(mut guard) = captured_srv.lock() {
                                        guard.push(parsed);
                                    }
                                }
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }

            let chunk1 = json!({
                "id": "chatcmpl_bound_plugin_1",
                "object": "chat.completion.chunk",
                "model": "mock-gpt-5",
                "choices": [{
                    "index": 0,
                    "delta": { "role": "assistant", "content": "Processed script-fetcher output cleanly." },
                    "finish_reason": Value::Null
                }]
            });
            let chunk2 = json!({
                "id": "chatcmpl_bound_plugin_1",
                "object": "chat.completion.chunk",
                "model": "mock-gpt-5",
                "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
                "usage": { "prompt_tokens": 110, "completion_tokens": 30, "total_tokens": 140 }
            });
            let body = format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n");
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    let tmp = tempdir().expect("tempdir");
    let host = FabushiBotHost::new_unified_ephemeral("mock-gpt-5").expect("host");
    let mut cfg = ProviderConfig::openai_compatible(
        "mock_openai",
        "Mock OpenAI",
        format!("http://{addr}/v1"),
        "mock-gpt-5",
        "sk-test-valid-key",
    );
    cfg.timeout_secs = 10;
    host.core_engine().providers().set_allow_local_fallback(false);
    host.core_engine().providers().register_provider(cfg);
    host.core_engine()
        .providers()
        .set_active("mock_openai", Some("mock-gpt-5"))
        .expect("set_active");

    let db = Arc::new(FabushiStateDb::open(tmp.path().join("fabushi_state.db")).expect("db"));
    let svc = Arc::new(FabushiWorkflowService::new(db, tmp.path().join("workflows")));
    host.set_workflow_service(Arc::clone(&svc));

    // Register a real plugin automation owned by `com.fabushi.script-fetcher`.
    let plugin_wf = DurableWorkflow::inline_script(
        "plugin_com_fabushi_script_fetcher_fetch_latest",
        "Script Fetcher Daily",
        "manual",
        "sh",
        "printf '{\"status\":\"ok\",\"summary\":\"fetched 7 rows\",\"data\":{\"rows\":7}}' > \"$FABUSHI_OUTPUT\"",
        Vec::new(),
        Default::default(),
        Some(15),
    );
    svc.create_workflow(fabushi_harness::CreateWorkflowInput {
        owner_bot_id: Some("777000".into()),
        owner_user_id: Some("42".into()),
        target_chat_id: None,
        deliver_to_chat: false,
        mode: fabushi_harness::WorkflowExecutionMode::ZeroTokenScript,
        workflow: plugin_wf,
        schedule: None,
        misfire_policy: Default::default(),
        enabled: true,
        source_plugin_app_id: Some("com.fabushi.script-fetcher".into()),
        source_plugin_automation_id: Some("fetch_latest".into()),
        has_plugin_ui: false,
    })
    .expect("register plugin automation");

    // Compose a multi-node pipeline: Trigger -> PluginInvoke -> AiStep(bound to com.fabushi.script-fetcher).
    let mut fetch_node = FlowNode::new(
        "fetch_step",
        "Fetch Plugin",
        FlowNodeKind::Run {
            ops: vec![RunOp::PluginInvoke {
                app_id: "com.fabushi.script-fetcher".to_string(),
                automation_id: Some("fetch_latest".to_string()),
                params: Default::default(),
                output_key: Some("fetched".to_string()),
            }],
            max_loop_items: 64,
        },
    );
    fetch_node.depends_on = vec!["trigger".to_string()];

    let mut bot_node = FlowNode::new(
        "bot_step",
        "Bot Operator",
        FlowNodeKind::AiStep {
            prompt_template: "Summarize fetched plugin summary: {{ $steps.fetch_step.fetched.summary }}".to_string(),
            model: None,
            max_tokens: Some(512),
            bound_plugin_app_ids: vec!["com.fabushi.script-fetcher".to_string()],
            bound_plugin_automation_id: Some("fetch_latest".to_string()),
        },
    );
    bot_node.depends_on = vec!["fetch_step".to_string()];

    let chained_wf = DurableWorkflow {
        workflow_id: "wf_chain_plugin_bot".to_string(),
        name: "Fetcher + Bot Chain".to_string(),
        version: 1,
        description: "Chains plugin fetch into plugin-bound Bot step".to_string(),
        nodes: vec![
            FlowNode::new(
                "trigger",
                "Trigger",
                FlowNodeKind::Trigger {
                    source: "manual".to_string(),
                },
            ),
            fetch_node,
            bot_node,
        ],
        self_heal: Default::default(),
    };
    svc.create_workflow(fabushi_harness::CreateWorkflowInput {
        owner_bot_id: Some("777000".into()),
        owner_user_id: Some("42".into()),
        target_chat_id: None,
        deliver_to_chat: false,
        mode: fabushi_harness::WorkflowExecutionMode::HybridWorkflow,
        workflow: chained_wf,
        schedule: None,
        misfire_policy: Default::default(),
        enabled: true,
        source_plugin_app_id: None,
        source_plugin_automation_id: None,
        has_plugin_ui: false,
    })
    .expect("create chained workflow");

    let report = svc
        .run_workflow_now("wf_chain_plugin_bot", false, json!({}))
        .await
        .expect("run chained workflow");
    assert_eq!(report.status, WorkflowRunStatus::Completed, "report: {report:?}");
    assert_eq!(report.llm_tokens_used, 140);
    assert_eq!(
        report.step_outputs["bot_step"]["bound_plugin_app_ids"],
        json!(["com.fabushi.script-fetcher"])
    );
    assert_eq!(
        report.step_outputs["bot_step"]["bound_plugin_automation_id"],
        json!("fetch_latest")
    );
    assert!(
        report.step_outputs["bot_step"]["session_id"]
            .as_str()
            .unwrap_or("")
            .starts_with("automation_exec_"),
        "expected clean automation_exec_ session_id, got {:?}",
        report.step_outputs["bot_step"]["session_id"]
    );

    let reqs = captured_requests.lock().unwrap();
    assert_eq!(reqs.len(), 1, "expected exactly 1 LLM HTTP request");
    let payload_str = reqs[0].to_string();
    assert!(
        payload_str.contains("Bound Plugin Apps for This Workflow Step"),
        "outgoing LLM payload must inject bound plugin directive: {payload_str}"
    );
    assert!(
        payload_str.contains("com.fabushi.script-fetcher"),
        "outgoing LLM payload must list bound plugin app_id: {payload_str}"
    );
    assert!(
        payload_str.contains("fetch_latest") && payload_str.contains("[PRIMARY]"),
        "outgoing LLM payload must highlight bound_plugin_automation_id: {payload_str}"
    );
    assert!(
        payload_str.contains("Script Fetcher Daily"),
        "outgoing LLM payload must include registered plugin automation metadata from list_workflows_by_plugin: {payload_str}"
    );
    assert!(
        payload_str.contains("fetched 7 rows"),
        "outgoing LLM prompt must receive upstream PluginInvoke output: {payload_str}"
    );
    assert!(
        !payload_str.contains("wf_chain_plugin_bot"),
        "outgoing LLM request must NOT leak outer workflow ID"
    );

    let tool_names: Vec<&str> = reqs[0]["tools"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t["function"]["name"].as_str())
                .collect()
        })
        .unwrap_or_default();
    for forbidden in [
        "workflow_manage",
        "cronjob_manage",
        "distill_automation_workflow",
        "session_search",
        "clarify",
        "delegate_task",
    ] {
        assert!(
            !tool_names.contains(&forbidden),
            "bound-plugin AI workflow step must still block `{forbidden}`, got: {tool_names:?}"
        );
    }
}
