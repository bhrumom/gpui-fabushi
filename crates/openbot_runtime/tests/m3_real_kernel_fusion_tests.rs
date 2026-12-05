//! M3-OpenBot Real Kernel Fusion & Zero-Fake-Implementation Verification Tests.
//!
//! Validates all 5 M3-OpenBot deliverables against clean production defaults (no hidden fallbacks):
//! 1. `providers.rs`: fails closed (`ProviderUnavailable`) when unconfigured (no fake answers),
//!    streams real SSE chunks incrementally without `OPENBOT_LIVE_PROVIDERS=1`, and enforces
//!    `fabushi_harness::security::policy::SafeHttpPolicy` SSRF guards.
//! 2. `browser_service.rs`: fails closed on `screenshot` / `evaluate` when no real browser engine
//!    is attached (no fake gray PNG / fake 9-string JS), blocks private/loopback/IMDS/non-canonical
//!    URLs via `browser_policy::is_public_http_url`, and bridges real `bot_browser::BotBrowserOrchestrator`.
//! 3. `context_compactor.rs` & `drain_scheduler.rs`: uses real `after_tokens` (no `before/4` fabrication),
//!    activates `awaiting_usage` -> `ineffective_compactions` stop ratchet, retains most recent messages
//!    in compaction summaries beyond 24 messages, and tracks cumulative session tokens across turns.
//! 4. `workflows.rs` & `routines.rs`: eliminates fake `Done` / `Succeeded` outputs on unexecuted
//!    `Llm` / `Agent` / `Image` workflow nodes and routines, while supporting real executor callbacks
//!    and asynchronous settlement.
//! 5. Brand path & env unification via `fabushi_harness::brand` (`FABUSHI_*` / `~/.fabushi/` primary
//!    with read-only legacy `OPENBOT_*` / `~/.openbot` fallback).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use bot_browser::cdp::CdpTransport;
use bot_browser::orchestrator::{BotBrowserOrchestrator, OrchestratorConfig, SessionTransportFactory};
use bot_browser::types::{BotBrowserError, BotBrowserEvent, NormalizedOrigin};
use bot_browser::vault::{CredentialVault, MemoryMasterKeyStore};
use fabushi_harness::brand::PathSource;
use image::{ImageBuffer, ImageFormat, Rgba};
use openbot_contracts::agents::AgentAccess;
use openbot_contracts::conversation::{
    ConversationMessage, ConversationMessageAuthor, ConversationMessageStatus,
};
use openbot_contracts::providers::{
    AgentProviderId, CustomProviderEndpoint, CustomProviderHarness, CustomProviderModel,
};
use openbot_contracts::routines::{
    RoutineIntervalUnit, RoutineLimitPolicy, RoutineMissedPolicy, RoutineRunKind, RoutineRunPlace,
    RoutineSchedule,
};
use openbot_contracts::workflows::{
    WorkflowBranch, WorkflowEdge, WorkflowFieldValue, WorkflowGraph, WorkflowNode,
    WorkflowNodeKind, WorkflowPoint, WorkflowPortType,
};
use openbot_runtime::context_compactor::estimate_text_tokens;
use openbot_runtime::providers::build_http_completion_request;
use openbot_runtime::{
    CompactionReason, CreateAgentRequest, OpenBotHostRuntime, OpenBotRuntimeError,
    ProviderBackend, ProviderCompletionInput, RoutineExecutionInput, RoutineExecutionOutcome,
    RoutineExecutor, RoutineRunRequest, RoutineSaveRequest, RuntimeResult, SendChatMessageInput,
    StartTurnRequest, WorkflowAgentStepInput, WorkflowImageStepInput, WorkflowLlmStepInput,
    WorkflowNodeExecutor, WorkflowRunRequest, WorkflowSaveRequest, WorkflowStepExecutionOutcome,
    resolve_default_runtime_data_dir_with_env, resolve_existing_runtime_path_with_env,
};
use openbot_storage::AppendConversationMessageInput;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::broadcast;

fn create_agent(
    host: &OpenBotHostRuntime,
    name: &str,
    provider: AgentProviderId,
    model: &str,
) -> openbot_contracts::agents::AgentSummary {
    host.agents()
        .create_agent_full(CreateAgentRequest {
            name: name.to_string(),
            title: format!("{name} title"),
            description: format!("Agent {name}"),
            provider: Some(provider),
            model: Some(model.to_string()),
            access: Some(AgentAccess::Workspace),
            computer_use: Some(false),
            allow_automation: Some(false),
            ..CreateAgentRequest::default()
        })
        .expect("create_agent_full")
}

fn wf_node(id: &str, kind: WorkflowNodeKind, fields: &[(&str, &str)]) -> WorkflowNode {
    let mut map = BTreeMap::new();
    for (k, v) in fields {
        map.insert((*k).to_string(), WorkflowFieldValue::Text((*v).to_string()));
    }
    WorkflowNode {
        id: id.to_string(),
        kind,
        at: WorkflowPoint { x: 0.0, y: 0.0 },
        size: None,
        locked: None,
        fields: map,
        schedule: None,
    }
}

fn wf_edge(id: &str, from: &str, to: &str, branch: Option<WorkflowBranch>) -> WorkflowEdge {
    WorkflowEdge {
        id: id.to_string(),
        from: from.to_string(),
        to: to.to_string(),
        port_type: WorkflowPortType::Text,
        branch,
    }
}

fn encode_test_png_bytes(width: u32, height: u32) -> Vec<u8> {
    let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_pixel(width, height, Rgba([12, 128, 220, 255]));
    let mut cursor = std::io::Cursor::new(Vec::new());
    img.write_to(&mut cursor, ImageFormat::Png)
        .expect("encode test png");
    cursor.into_inner()
}

// ---------------------------------------------------------------------------
// 1. Providers: Fail-closed without config + Real streaming SSE + SafeHttpPolicy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn m3_providers_fail_closed_without_config_and_refuse_fake_answers() {
    let dir = TempDir::new().expect("tempdir");
    let host = OpenBotHostRuntime::open(dir.path()).expect("open runtime");
    // Use an unregistered custom model prefix so no ambient host env API key can mask the test.
    let agent = create_agent(&host, "NoKeyBot", AgentProviderId::Devin, "unconfigured-ep/m1");

    let sync_err = host.providers().execute_turn_with_failover(&StartTurnRequest {
        agent: agent.clone(),
        thread_id: "thread-no-key-sync".to_string(),
        prompt: "Hello?".to_string(),
        handoff_prompt: None,
        simulate_primary_rate_limit: false,
    });
    assert!(
        matches!(sync_err, Err(OpenBotRuntimeError::ProviderUnavailable { .. })),
        "unconfigured sync turn must return ProviderUnavailable instead of fake answer, got {sync_err:?}"
    );

    let async_err = host
        .providers()
        .execute_turn_async(StartTurnRequest {
            agent: agent.clone(),
            thread_id: "thread-no-key-async".to_string(),
            prompt: "Hello async?".to_string(),
            handoff_prompt: None,
            simulate_primary_rate_limit: false,
        })
        .await;
    assert!(
        matches!(async_err, Err(OpenBotRuntimeError::ProviderUnavailable { .. })),
        "unconfigured async turn must return ProviderUnavailable instead of fake answer, got {async_err:?}"
    );

    let ephemeral_err = host.providers().generate_ephemeral_text(
        AgentProviderId::Devin,
        "unconfigured-ep/m1",
        "Return a JSON object with exactly: name (1-80 characters)",
        false,
    );
    assert!(
        matches!(ephemeral_err, Err(OpenBotRuntimeError::ProviderUnavailable { .. })),
        "unconfigured ephemeral generation must fail closed, got {ephemeral_err:?}"
    );
}

#[tokio::test]
async fn m3_providers_real_streaming_sse_and_safe_http_ssrf_guard() {
    let dir = TempDir::new().expect("tempdir");
    let host = OpenBotHostRuntime::open(dir.path()).expect("open runtime");

    // Start a real local TCP server streaming chunked OpenAI SSE deltas incrementally.
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local SSE server");
    let addr = listener.local_addr().expect("local addr");
    let server_task = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut req_buf = vec![0u8; 4096];
            let _ = socket.read(&mut req_buf).await;
            let header = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Transfer-Encoding: chunked\r\n",
                "Connection: close\r\n\r\n"
            );
            socket.write_all(header.as_bytes()).await.expect("write headers");

            let chunks = [
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"Fabushi \"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"SSE!\"}}]}\n\ndata: [DONE]\n\n",
            ];
            for piece in chunks {
                let framed = format!("{:x}\r\n{}\r\n", piece.len(), piece);
                socket.write_all(framed.as_bytes()).await.expect("write chunk");
                socket.flush().await.expect("flush chunk");
                tokio::time::sleep(Duration::from_millis(12)).await;
            }
            socket.write_all(b"0\r\n\r\n").await.expect("write final chunk");
            let _ = socket.shutdown().await;
        }
    });

    let origin = format!("http://127.0.0.1:{}", addr.port());
    let base_url = format!("{origin}/v1");

    // 1. SafeHttpPolicy blocks untrusted loopback, RFC1918 private, IMDS, and non-canonical IPs.
    for blocked_url in [
        format!("{base_url}/chat/completions"),
        "http://169.254.169.254/latest/meta-data".to_string(),
        "http://10.0.0.1/v1/chat/completions".to_string(),
        "http://192.168.1.5/v1/chat/completions".to_string(),
        "http://0x7f000001/v1/chat/completions".to_string(),
        "http://metadata.goog/computeMetadata/v1/".to_string(),
    ] {
        let mut req = build_http_completion_request(
            AgentProviderId::Codex,
            "https://placeholder.invalid/v1",
            "gpt-5.4",
            Some("test-key".to_string()),
            Vec::new(),
            None,
            "ping",
            true,
        );
        req.endpoint_url = blocked_url.clone();
        let err = host.providers().execute_http_completion(&req).await;
        assert!(
            matches!(err, Err(OpenBotRuntimeError::Forbidden(_))),
            "SafeHttpPolicy must block SSRF URL '{blocked_url}', got {err:?}"
        );
    }

    // 2. Explicitly trust ONLY this test loopback origin; IMDS/RFC1918 must remain blocked.
    host.providers()
        .allow_trusted_loopback_origin(&origin)
        .expect("trust local test SSE server");

    let mut imds_req = build_http_completion_request(
        AgentProviderId::Codex,
        "http://169.254.169.254/v1",
        "gpt-5.4",
        None,
        Vec::new(),
        None,
        "ping",
        true,
    );
    imds_req.endpoint_url = "http://169.254.169.254/latest/meta-data".to_string();
    assert!(matches!(
        host.providers().execute_http_completion(&imds_req).await,
        Err(OpenBotRuntimeError::Forbidden(_))
    ));

    // 3. Real incremental SSE streaming callback receives 3 separate deltas as chunks arrive.
    let stream_req = build_http_completion_request(
        AgentProviderId::Codex,
        &base_url,
        "demo-stream-model",
        Some("sk-local-test".to_string()),
        Vec::new(),
        Some("You are concise."),
        "stream please",
        true,
    );
    let mut deltas = Vec::<String>::new();
    let streamed_text = host
        .providers()
        .execute_http_completion_streaming(&stream_req, |d| deltas.push(d.to_string()))
        .await
        .expect("real streaming SSE completion");
    assert_eq!(deltas, vec!["Hello ", "Fabushi ", "SSE!"]);
    assert_eq!(streamed_text, "Hello Fabushi SSE!");

    // 4. execute_turn_async goes straight to live HTTP without needing OPENBOT_LIVE_PROVIDERS=1.
    host.providers()
        .save_custom_provider(CustomProviderEndpoint {
            id: "local-sse".to_string(),
            name: "Local SSE".to_string(),
            base_url,
            api_key: Some("sk-local-test".to_string()),
            headers: Vec::new(),
            models: vec![CustomProviderModel {
                id: "demo-stream-model".to_string(),
                name: "Demo Stream Model".to_string(),
                context_window: Some(32_000),
                max_output: Some(4_096),
                reasoning_efforts: None,
                inputs: None,
            }],
            harness: Some(CustomProviderHarness::OpenCode),
        })
        .expect("save custom provider");
    let agent = create_agent(
        &host,
        "LiveCustomBot",
        AgentProviderId::Codex,
        "local-sse/demo-stream-model",
    );
    let turn = host
        .providers()
        .execute_turn_async(StartTurnRequest {
            agent,
            thread_id: "thread-live-sse".to_string(),
            prompt: "greet".to_string(),
            handoff_prompt: None,
            simulate_primary_rate_limit: false,
        })
        .await
        .expect("live turn without OPENBOT_LIVE_PROVIDERS");
    assert_eq!(turn.answer_text, "Hello Fabushi SSE!");

    server_task.await.expect("server task completed");
}

// ---------------------------------------------------------------------------
// 2. BrowserService: Real bot-browser bridge + No fake PNG/JS + browser_policy URL guard
// ---------------------------------------------------------------------------

struct MockRealCdpTransport {
    current_url: Mutex<String>,
    png_b64: String,
}

#[async_trait]
impl CdpTransport for MockRealCdpTransport {
    async fn send_command(&self, method: &str, params: Value) -> Result<Value, BotBrowserError> {
        match method {
            "Page.navigate" => {
                let url = params
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("https://docs.fabushi.test/")
                    .to_string();
                *self.current_url.lock().unwrap() = url;
                Ok(json!({ "frameId": "main-frame-1" }))
            }
            "Page.getFrameTree" => {
                let url = self.current_url.lock().unwrap().clone();
                Ok(json!({ "frameTree": { "frame": { "id": "main-frame-1", "url": url } } }))
            }
            "Page.captureScreenshot" => Ok(json!({ "data": self.png_b64 })),
            "Runtime.evaluate" => {
                let expr = params
                    .get("expression")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let url = self.current_url.lock().unwrap().clone();
                if expr.contains("interactive_elements") || expr.contains("text_excerpt") {
                    let snap = json!({
                        "url": url,
                        "origin": "https://docs.fabushi.test",
                        "title": "Fabushi Real Browser Page",
                        "text_excerpt": "Live DOM rendered through bot-browser bridge",
                        "interactive_elements": [
                            {
                                "ref_id": "el_1",
                                "tag": "button",
                                "role": "button",
                                "name": "Deploy",
                                "text": "Deploy",
                                "is_password": false,
                                "selector": "#deploy-btn"
                            }
                        ],
                        "redacted_field_count": 0
                    });
                    return Ok(json!({ "result": { "value": snap.to_string() } }));
                }
                Ok(json!({
                    "result": {
                        "value": { "evaluatedBy": "bot-browser-cdp", "expr": expr }
                    }
                }))
            }
            _ => Ok(json!({})),
        }
    }

    async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
        Ok("ws://127.0.0.1:0/devtools/page/mock".to_string())
    }
}

struct MockBotBrowserTransportFactory {
    png_b64: String,
}

#[async_trait]
impl SessionTransportFactory for MockBotBrowserTransportFactory {
    async fn create_transport(
        &self,
        _session_id: &str,
        _data_dir: &Path,
        _origin_hint: Option<&NormalizedOrigin>,
        _event_tx: &broadcast::Sender<BotBrowserEvent>,
    ) -> Result<Arc<dyn CdpTransport>, BotBrowserError> {
        Ok(Arc::new(MockRealCdpTransport {
            current_url: Mutex::new("about:blank".to_string()),
            png_b64: self.png_b64.clone(),
        }))
    }
}

#[test]
fn m3_browser_service_refuses_fake_png_and_js_bridges_bot_browser_and_blocks_ssrf() {
    let dir = TempDir::new().expect("tempdir");
    let host = OpenBotHostRuntime::open(dir.path()).expect("open runtime");

    // 1. browser_policy network guard blocks loopback, private LAN, IMDS, non-canonical IPs, credentials, and banned schemes.
    for blocked in [
        "http://127.0.0.1:8080/secret",
        "http://localhost:3000/admin",
        "http://169.254.169.254/latest/meta-data",
        "http://10.0.0.5/internal",
        "http://192.168.1.1/router",
        "http://0x7f000001/",
        "http://2130706433/",
        "https://user:pass@example.com/login",
        "http://service.internal/status",
        "file:///etc/passwd",
        "javascript:alert(1)",
    ] {
        let res = host.browser().open_tab(blocked, Some("agent-1"), None, None, false);
        assert!(
            matches!(
                res,
                Err(OpenBotRuntimeError::Forbidden(_) | OpenBotRuntimeError::Validation(_))
            ),
            "browser_policy must reject URL '{blocked}', got {res:?}"
        );
    }

    // 2. Without a real browser bridge attached, screenshot and evaluate fail closed (no fake gray PNG / no fake JS).
    let tab = host
        .browser()
        .open_tab("https://docs.fabushi.test/start", Some("agent-1"), None, None, false)
        .expect("open public URL tab");
    assert!(
        matches!(
            host.browser().screenshot(&tab.tab_id, false),
            Err(OpenBotRuntimeError::ProviderUnavailable { ref provider, .. }) if provider == "bot-browser"
        ),
        "unbridged screenshot must fail closed with ProviderUnavailable"
    );
    assert!(
        matches!(
            host.browser().evaluate(&tab.tab_id, "document.title"),
            Err(OpenBotRuntimeError::ProviderUnavailable { ref provider, .. }) if provider == "bot-browser"
        ),
        "unbridged evaluate must fail closed with ProviderUnavailable"
    );

    // 3. Attach real BotBrowserOrchestrator via BotBrowserOrchestratorBridge and verify end-to-end flow.
    let png_bytes = encode_test_png_bytes(16, 12);
    let png_b64 = BASE64_STANDARD.encode(&png_bytes);
    let vault = Arc::new(
        CredentialVault::open_in_memory(&MemoryMasterKeyStore::new())
            .expect("open in-memory bot-browser vault"),
    );
    let orch = Arc::new(BotBrowserOrchestrator::with_transport_factory(
        OrchestratorConfig::new(dir.path().join("bot-browser")),
        vault,
        Arc::new(MockBotBrowserTransportFactory { png_b64 }),
    ));
    host.browser().attach_bot_browser(orch);
    assert!(host.browser().has_browser_bridge());

    let real_tab = host
        .browser()
        .open_tab("https://docs.fabushi.test/guide", Some("agent-1"), None, None, false)
        .expect("open tab via bot-browser bridge");
    assert_eq!(real_tab.title, "Fabushi Real Browser Page");
    assert!(
        real_tab.text.contains("Live DOM rendered through bot-browser bridge"),
        "expected real bridged DOM text, got {}",
        real_tab.text
    );

    let shot = host
        .browser()
        .screenshot(&real_tab.tab_id, true)
        .expect("real bridged screenshot");
    assert_eq!(shot.width, 16);
    assert_eq!(shot.height, 12);
    assert_eq!(shot.byte_length, png_bytes.len());
    assert!(shot.path.as_deref().is_some_and(|p| Path::new(p).is_file()));

    let eval = host
        .browser()
        .evaluate(&real_tab.tab_id, "1 + 1")
        .expect("real bridged Runtime.evaluate");
    assert_eq!(eval["evaluatedBy"], json!("bot-browser-cdp"));
    assert_eq!(eval["expr"], json!("1 + 1"));

    assert!(host.browser().close_tab(&real_tab.tab_id).expect("close bridged tab"));
}

// ---------------------------------------------------------------------------
// 3. ContextCompactor & DrainScheduler: Real tokens, awaiting_usage, recent summary, cumulative tokens
// ---------------------------------------------------------------------------

#[test]
fn m3_context_compactor_real_tokens_awaiting_usage_recent_summary_and_cumulative_scheduler() {
    struct ConciseTestBackend;
    impl ProviderBackend for ConciseTestBackend {
        fn complete_turn(&self, input: &ProviderCompletionInput) -> RuntimeResult<String> {
            Ok(format!("Reply: {}", &input.prompt.chars().take(120).collect::<String>()))
        }
    }

    let dir = TempDir::new().expect("tempdir");
    let host = OpenBotHostRuntime::open(dir.path()).expect("open runtime");
    host.providers()
        .set_provider_backend(Some(Arc::new(ConciseTestBackend)));
    let agent = create_agent(&host, "CompactAgent", AgentProviderId::Codex, "gpt-5.4");
    let thread_store = host.database().thread_store();

    // (a) Verify `after_tokens` is NEVER fabricated as `before_tokens / 4` when summary + retained >= before.
    let seeded_short = host
        .scheduler()
        .send_message(SendChatMessageInput {
            agent_id: agent.id.clone(),
            text: "hi".to_string(),
            ..Default::default()
        })
        .expect("seed short thread");
    let short_thread = seeded_short.thread_id;

    let short_outcome = host
        .compactor()
        .compact_thread(&agent.id, &short_thread, CompactionReason::Manual)
        .expect("compact short thread");
    let expected_summary_tokens = estimate_text_tokens(&short_outcome.summary);
    assert!(
        short_outcome.after_tokens >= expected_summary_tokens,
        "after_tokens ({}) must reflect real summary+retained tokens (>= {}), never fabricated before/4",
        short_outcome.after_tokens,
        expected_summary_tokens
    );
    assert!(
        short_outcome.after_tokens >= short_outcome.before_tokens,
        "short thread compaction must honestly report raw_after >= before_tokens"
    );

    // (b) Verify `awaiting_usage` is set to `true` after compaction and drives `ineffective_compactions` stop ratchet.
    let budget_after_compact = host
        .compactor()
        .budget(&short_thread)
        .expect("budget exists after compaction");
    assert!(
        budget_after_compact.awaiting_usage,
        "compact_thread must arm awaiting_usage=true so observe_usage evaluates compaction effectiveness"
    );
    for expected_ineffective in 1..=openbot_runtime::context_compactor::INEFFECTIVE_COMPACTION_LIMIT {
        if expected_ineffective > 1 {
            host.compactor()
                .compact_thread(&agent.id, &short_thread, CompactionReason::Threshold)
                .expect("repeat compaction");
        }
        let b = host.compactor().observe_usage(&short_thread, 105_000, 1_000, 128_000);
        assert!(!b.awaiting_usage);
        assert_eq!(b.ineffective_compactions, expected_ineffective);
        if expected_ineffective < openbot_runtime::context_compactor::INEFFECTIVE_COMPACTION_LIMIT {
            assert!(!b.is_stopped());
        } else {
            assert!(
                b.is_stopped(),
                "reaching INEFFECTIVE_COMPACTION_LIMIT must stop automatic compaction"
            );
            assert!(
                !host.compactor().expect_input(&short_thread, 20_000, 128_000),
                "stopped compactor must not keep triggering auto compaction"
            );
        }
    }

    // (c) Verify `build_compaction_summary` retains MOST RECENT messages beyond 24 instead of silently dropping them.
    let many_agent = create_agent(&host, "ManyMsgsAgent", AgentProviderId::Codex, "gpt-5.4");
    let seeded_many = host
        .scheduler()
        .send_message(SendChatMessageInput {
            agent_id: many_agent.id.clone(),
            text: "seed-turn-00".to_string(),
            ..Default::default()
        })
        .expect("seed many thread");
    let many_thread = seeded_many.thread_id;
    // `send_message` wrote 2 messages (user + assistant); append 36 more -> 38 total (6 retained + 32 older compacted > 24).
    for idx in 2..38 {
        let m = ConversationMessage::new_simple(
            format!("m-many-{idx:02}"),
            if idx % 2 == 0 {
                ConversationMessageAuthor::User
            } else {
                ConversationMessageAuthor::Assistant
            },
            format!("unique-turn-marker-{idx:02} details"),
            format!("2026-12-05T00:00:{:02}.000Z", idx % 60),
            ConversationMessageStatus::Completed,
        );
        thread_store
            .append_conversation_message(&AppendConversationMessageInput {
                agent_id: many_agent.id.clone(),
                thread_id: many_thread.clone(),
                active_turn_id: None,
                message: m,
                event_type: "turn.completed".to_string(),
                detail: json!({}),
                command_id: None,
            })
            .expect("append msg");
    }
    // 38 messages -> 6 retained + 32 older compacted (> 24). Most recent older messages (e.g. marker-31) MUST appear!
    let many_outcome = host
        .compactor()
        .compact_thread(&many_agent.id, &many_thread, CompactionReason::Threshold)
        .expect("compact 38-message thread");
    assert_eq!(many_outcome.compacted_messages, 32);
    assert!(
        many_outcome.summary.contains("unique-turn-marker-31"),
        "compaction summary must keep newest compacted messages beyond index 24, got:\n{}",
        many_outcome.summary
    );
    assert!(
        many_outcome.summary.contains("omitted: 8"),
        "compaction summary must explicitly note omitted older messages, got:\n{}",
        many_outcome.summary
    );

    // (d) Verify `DrainScheduler::send_message` accumulates session tokens across turns and triggers 80% auto-compaction.
    let auto_agent = create_agent(&host, "AutoCompactBot", AgentProviderId::Codex, "gpt-5.4");
    host.compactor().set_default_context_window(420);

    let turn1 = host
        .scheduler()
        .send_message(SendChatMessageInput {
            agent_id: auto_agent.id.clone(),
            text: "A".repeat(320), // ~80 tokens
            ..Default::default()
        })
        .expect("turn 1");
    let used_after_1 = host
        .compactor()
        .budget(&turn1.thread_id)
        .expect("budget after turn 1")
        .used_tokens;

    let turn2 = host
        .scheduler()
        .send_message(SendChatMessageInput {
            agent_id: auto_agent.id.clone(),
            text: "B".repeat(320), // ~80 tokens
            ..Default::default()
        })
        .expect("turn 2");
    let used_after_2 = host
        .compactor()
        .budget(&turn2.thread_id)
        .expect("budget after turn 2")
        .used_tokens;
    assert!(
        used_after_2 > used_after_1,
        "session token usage must accumulate across turns (turn1={used_after_1}, turn2={used_after_2})"
    );

    // Turn 3 + 4 push cumulative usage past 80% of 420 (= 336 tokens), automatically persisting a compaction checkpoint.
    for ch in ['C', 'D'] {
        host.scheduler()
            .send_message(SendChatMessageInput {
                agent_id: auto_agent.id.clone(),
                text: ch.to_string().repeat(400),
                ..Default::default()
            })
            .expect("cumulative turn");
    }
    let summary_opt = thread_store
        .latest_thread_summary(&turn1.thread_id)
        .expect("read thread summary");
    assert!(
        summary_opt.is_some(),
        "cumulative multi-turn token growth past 80% must automatically trigger compaction and persist summary"
    );
}

// ---------------------------------------------------------------------------
// 4. Workflows & Routines: No fake Done/Succeeded outputs + real executor callbacks
// ---------------------------------------------------------------------------

#[test]
fn m3_workflows_and_routines_no_fake_success_and_real_executor_callbacks() {
    let dir = TempDir::new().expect("tempdir");
    let host = OpenBotHostRuntime::open(dir.path()).expect("open runtime");
    let agent = create_agent(&host, "RealExecAgent", AgentProviderId::Devin, "unconfigured-ep/m1");

    // 4a. Workflow Llm node without real provider/executor MUST NOT fabricate output or mark completed.
    let llm_wf = host
        .workflows()
        .save_workflow(WorkflowSaveRequest {
            workflow_id: None,
            title: "NoFakeLlm".to_string(),
            graph: WorkflowGraph {
                nodes: vec![
                    wf_node("t1", WorkflowNodeKind::Trigger, &[("trigger", "manual")]),
                    wf_node(
                        "l1",
                        WorkflowNodeKind::Llm,
                        &[("provider", "devin"), ("model", "unconfigured-ep/m1"), ("prompt", "Summarize")],
                    ),
                ],
                edges: vec![wf_edge("e1", "t1", "l1", None)],
                strokes: Vec::new(),
            },
            raw_json_bytes: None,
            allow_loops: false,
            base_revision: None,
        })
        .expect("save llm workflow");
    let llm_fail = host
        .workflows()
        .run_workflow(WorkflowRunRequest {
            workflow_id: llm_wf.workflow_id.clone(),
            run_id: None,
            payload: Some("input".to_string()),
            approve_node: None,
            reject_node: None,
            condition_mocks: BTreeMap::new(),
            idempotency_key: Some("no-fake-llm-1".to_string()),
        })
        .expect("run llm workflow");
    assert_eq!(llm_fail.status, "failed");
    assert!(
        llm_fail
            .steps
            .iter()
            .any(|s| s.node_id == "l1" && s.status == "failed" && s.output.is_none()),
        "unconfigured LLM node must fail honestly with no fabricated output: {llm_fail:?}"
    );

    // 4b. Workflow Image node without real media executor MUST NOT fabricate `media:image:...` or mark completed.
    let img_wf = host
        .workflows()
        .save_workflow(WorkflowSaveRequest {
            workflow_id: None,
            title: "NoFakeImage".to_string(),
            graph: WorkflowGraph {
                nodes: vec![
                    wf_node("t1", WorkflowNodeKind::Trigger, &[("trigger", "manual")]),
                    wf_node(
                        "img1",
                        WorkflowNodeKind::Image,
                        &[("media", "image"), ("model", "gpt-image"), ("prompt", "A mountain")],
                    ),
                ],
                edges: vec![wf_edge("e1", "t1", "img1", None)],
                strokes: Vec::new(),
            },
            raw_json_bytes: None,
            allow_loops: false,
            base_revision: None,
        })
        .expect("save image workflow");
    let img_fail = host
        .workflows()
        .run_workflow(WorkflowRunRequest {
            workflow_id: img_wf.workflow_id.clone(),
            run_id: None,
            payload: None,
            approve_node: None,
            reject_node: None,
            condition_mocks: BTreeMap::new(),
            idempotency_key: Some("no-fake-img-1".to_string()),
        })
        .expect("run image workflow");
    assert_eq!(img_fail.status, "failed");
    assert!(img_fail
        .steps
        .iter()
        .any(|s| s.node_id == "img1" && s.status == "failed" && s.output.is_none()));

    // 4c. Workflow Agent node without synchronous executor enqueues mailbox & stays `running` until real settlement.
    let agent_wf = host
        .workflows()
        .save_workflow(WorkflowSaveRequest {
            workflow_id: None,
            title: "AsyncAgentFlow".to_string(),
            graph: WorkflowGraph {
                nodes: vec![
                    wf_node("t1", WorkflowNodeKind::Trigger, &[("trigger", "manual")]),
                    wf_node("a1", WorkflowNodeKind::Agent, &[("agentId", &agent.id), ("task", "Audit PR")]),
                    wf_node("o1", WorkflowNodeKind::Output, &[("target", "notify")]),
                ],
                edges: vec![
                    wf_edge("e1", "t1", "a1", None),
                    wf_edge("e2", "a1", "o1", None),
                ],
                strokes: Vec::new(),
            },
            raw_json_bytes: None,
            allow_loops: false,
            base_revision: None,
        })
        .expect("save agent workflow");
    let agent_pending = host
        .workflows()
        .run_workflow(WorkflowRunRequest {
            workflow_id: agent_wf.workflow_id.clone(),
            run_id: None,
            payload: Some("PR #42".to_string()),
            approve_node: None,
            reject_node: None,
            condition_mocks: BTreeMap::new(),
            idempotency_key: Some("async-agent-1".to_string()),
        })
        .expect("run agent workflow");
    assert_eq!(
        agent_pending.status, "running",
        "agent workflow must remain running until agent finishes execution"
    );
    assert!(agent_pending.outputs.is_empty());

    let settled = host
        .workflows()
        .settle_external_step(
            &agent_pending.run_id,
            "a1",
            Ok("Real audit findings: LGTM".to_string()),
            &BTreeMap::new(),
        )
        .expect("settle agent step");
    assert_eq!(settled.status, "completed");
    assert_eq!(
        settled.outputs.get("o1").map(String::as_str),
        Some("Real audit findings: LGTM")
    );

    // 4d. With a real WorkflowNodeExecutor attached, Llm + Image nodes execute and complete with real outputs.
    struct RealWorkflowExec;
    impl WorkflowNodeExecutor for RealWorkflowExec {
        fn execute_llm(&self, input: &WorkflowLlmStepInput) -> RuntimeResult<WorkflowStepExecutionOutcome> {
            Ok(WorkflowStepExecutionOutcome::Completed {
                output: format!("llm-real:{}", input.prompt),
            })
        }
        fn execute_agent(&self, input: &WorkflowAgentStepInput) -> RuntimeResult<WorkflowStepExecutionOutcome> {
            Ok(WorkflowStepExecutionOutcome::Completed {
                output: format!("agent-real:{}", input.agent_id),
            })
        }
        fn execute_image(&self, input: &WorkflowImageStepInput) -> RuntimeResult<WorkflowStepExecutionOutcome> {
            Ok(WorkflowStepExecutionOutcome::Completed {
                output: format!("file:///rendered/{}.png", input.step_id),
            })
        }
    }
    host.workflows()
        .set_node_executor(Some(Arc::new(RealWorkflowExec)));
    let llm_ok = host
        .workflows()
        .run_workflow(WorkflowRunRequest {
            workflow_id: llm_wf.workflow_id,
            run_id: None,
            payload: Some("release notes".to_string()),
            approve_node: None,
            reject_node: None,
            condition_mocks: BTreeMap::new(),
            idempotency_key: Some("real-llm-2".to_string()),
        })
        .expect("run llm with real executor");
    assert_eq!(llm_ok.status, "completed");
    assert!(llm_ok
        .steps
        .iter()
        .any(|s| s.node_id == "l1" && s.output.as_deref().is_some_and(|o| o.starts_with("llm-real:"))));

    let img_ok = host
        .workflows()
        .run_workflow(WorkflowRunRequest {
            workflow_id: img_wf.workflow_id,
            run_id: None,
            payload: None,
            approve_node: None,
            reject_node: None,
            condition_mocks: BTreeMap::new(),
            idempotency_key: Some("real-img-2".to_string()),
        })
        .expect("run img with real executor");
    assert_eq!(img_ok.status, "completed");
    assert!(img_ok
        .steps
        .iter()
        .any(|s| s.node_id == "img1" && s.output.as_deref().is_some_and(|o| o.starts_with("file:///rendered/"))));

    // 4e. Routines without report_text or RoutineExecutor stay `pending` (NOT fake `completed`/`Succeeded`).
    let saved_rt = host
        .routines()
        .save_routine(RoutineSaveRequest {
            owner_id: agent.id.clone(),
            routine_id: None,
            is_channel: false,
            name: "HealthWatch".to_string(),
            instruction: "Check production metrics".to_string(),
            timezone: "UTC".to_string(),
            active: true,
            schedule: Some(RoutineSchedule::Interval {
                amount: 5,
                unit: RoutineIntervalUnit::Minutes,
                anchor_at: "2026-12-05T00:00:00Z".to_string(),
            }),
            webhook_event_type: None,
            webhook_filters: Vec::new(),
            webhook_secret: None,
            limit_policy: RoutineLimitPolicy::Wait,
            missed_policy: RoutineMissedPolicy::Skip,
            run_in: RoutineRunPlace::Chat,
        })
        .expect("save routine");
    let pending_rt = host
        .routines()
        .run_routine(RoutineRunRequest {
            owner_id: agent.id.clone(),
            routine_id: saved_rt.routine_id.clone(),
            is_channel: false,
            kind: RoutineRunKind::Manual,
            source: None,
            payload: Some("check now".to_string()),
            wait_id: None,
            quiet_no_update: false,
            report_text: None,
            await_events: Vec::new(),
        })
        .expect("enqueue pending routine");
    assert_eq!(pending_rt.status, "pending");
    assert!(!pending_rt.notified);

    let db_status: String = host
        .database()
        .with_conn(|conn| {
            conn.query_row(
                "SELECT status FROM projection_routine_runs WHERE run_id = ?1",
                rusqlite::params![pending_rt.run_id],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .expect("query routine run status");
    assert_eq!(db_status, "running", "unexecuted routine must not be marked succeeded");

    let settled_rt = host
        .routines()
        .settle_routine_run(
            &agent.id,
            &saved_rt.routine_id,
            &pending_rt.run_id,
            false,
            Ok("All 4 nodes healthy".to_string()),
            false,
        )
        .expect("settle routine run");
    assert_eq!(settled_rt.status, "completed");
    assert!(settled_rt.notified);

    struct RealRoutineExec;
    impl RoutineExecutor for RealRoutineExec {
        fn execute_routine(
            &self,
            input: &RoutineExecutionInput,
        ) -> RuntimeResult<RoutineExecutionOutcome> {
            Ok(RoutineExecutionOutcome::Completed {
                output: format!("executed:{}", input.routine_name),
                quiet_no_update: false,
            })
        }
    }
    host.routines().set_executor(Some(Arc::new(RealRoutineExec)));
    let exec_rt = host
        .routines()
        .run_routine(RoutineRunRequest {
            owner_id: agent.id,
            routine_id: saved_rt.routine_id,
            is_channel: false,
            kind: RoutineRunKind::Manual,
            source: None,
            payload: None,
            wait_id: None,
            quiet_no_update: false,
            report_text: None,
            await_events: Vec::new(),
        })
        .expect("run routine with real executor");
    assert_eq!(exec_rt.status, "completed");
    assert!(exec_rt.notified);
}

// ---------------------------------------------------------------------------
// 5. Brand path & env unification via fabushi_harness::brand
// ---------------------------------------------------------------------------

#[test]
fn m3_brand_paths_and_env_resolution_via_fabushi_harness() {
    let dir = TempDir::new().expect("tempdir");
    let home = dir.path();
    let fabushi_dir = home.join(".fabushi");
    let legacy_openbot_dir = home.join(".openbot");
    fs::create_dir_all(&legacy_openbot_dir).expect("create legacy .openbot");
    fs::write(legacy_openbot_dir.join("legacy-config.json"), "{}").expect("write legacy config");

    // 1. Primary default writable directory is `<HOME>/.fabushi`.
    let env_home_only: HashMap<&str, String> =
        HashMap::from([("HOME", home.to_string_lossy().to_string())]);
    assert_eq!(
        resolve_default_runtime_data_dir_with_env(|k| env_home_only.get(k).cloned()),
        fabushi_dir
    );

    // 2. `FABUSHI_DATA_DIR` takes precedence over `OPENBOT_DATA_DIR`; `OPENBOT_DATA_DIR` works as read-only fallback.
    let env_both = HashMap::from([
        ("HOME", home.to_string_lossy().to_string()),
        ("FABUSHI_DATA_DIR", "/tmp/fabushi-primary".to_string()),
        ("OPENBOT_DATA_DIR", "/tmp/openbot-legacy".to_string()),
    ]);
    assert_eq!(
        resolve_default_runtime_data_dir_with_env(|k| env_both.get(k).cloned()),
        std::path::PathBuf::from("/tmp/fabushi-primary")
    );

    let env_legacy_only = HashMap::from([
        ("HOME", home.to_string_lossy().to_string()),
        ("OPENBOT_DATA_DIR", "/tmp/openbot-legacy".to_string()),
    ]);
    assert_eq!(
        resolve_default_runtime_data_dir_with_env(|k| env_legacy_only.get(k).cloned()),
        std::path::PathBuf::from("/tmp/openbot-legacy")
    );

    // 3. Existing config resolution falls back read-only to `~/.openbot` without mutating it, then prefers `~/.fabushi`.
    let fallback = resolve_existing_runtime_path_with_env("legacy-config.json", |k| {
        env_home_only.get(k).cloned()
    })
    .expect("resolve legacy fallback");
    assert_eq!(fallback.path, legacy_openbot_dir.join("legacy-config.json"));
    assert_eq!(fallback.source, PathSource::Legacy(".openbot".to_string()));

    fs::create_dir_all(&fabushi_dir).expect("create primary .fabushi");
    fs::write(fabushi_dir.join("legacy-config.json"), "{\"primary\":true}")
        .expect("write primary config");
    let primary = resolve_existing_runtime_path_with_env("legacy-config.json", |k| {
        env_home_only.get(k).cloned()
    })
    .expect("resolve primary");
    assert_eq!(primary.path, fabushi_dir.join("legacy-config.json"));
    assert_eq!(primary.source, PathSource::Primary);
    assert!(
        legacy_openbot_dir.join("legacy-config.json").is_file(),
        "legacy ~/.openbot directory must remain intact (read-only fallback)"
    );
}
