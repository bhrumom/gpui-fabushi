use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use futures::stream;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::watch;

use crate::gateway::masking::{MaskingConfig, MaskingEngine, StreamingUnmasker};
use crate::gateway::presets::{find_preset, resolve_preset_endpoints, ProtocolKind};
use crate::gateway::protocol::*;
use crate::gateway::routing::{
    parse_retry_after_header, resolve_group_targets, RestState, RouteDecisionTrace,
    RouteRuntimeMetrics, RouteSeatMetrics, RoutingGroup,
};
use crate::gateway::subscriptions::SubscriptionRegistry;
use crate::gateway::usage::{normalize_session_header, UsageLedger, UsageRecord, UsageSummary};

pub type CustomExecutionHandler = Arc<
    dyn Fn(
            UnifiedRequest,
            Option<String>,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<UnifiedResponse, String>> + Send>>
        + Send
        + Sync,
>;

/// Shared state for the embedded proxy gateway HTTP/SSE service.
#[derive(Clone)]
pub struct GatewayState {
    pub groups: Arc<RwLock<HashMap<String, RoutingGroup>>>,
    pub metrics: Arc<RwLock<RouteRuntimeMetrics>>,
    pub ledger: Arc<UsageLedger>,
    pub masking: Option<MaskingConfig>,
    pub subscriptions: Arc<RwLock<SubscriptionRegistry>>,
    pub provider_endpoints: Arc<RwLock<HashMap<String, (String, ProtocolKind, Option<String>)>>>,
    pub http_client: reqwest::Client,
    pub default_provider_id: String,
    pub custom_handler: Option<CustomExecutionHandler>,
}

impl GatewayState {
    pub fn new(default_provider_id: impl Into<String>) -> Self {
        Self {
            groups: Arc::new(RwLock::new(HashMap::new())),
            metrics: Arc::new(RwLock::new(RouteRuntimeMetrics::default())),
            ledger: Arc::new(UsageLedger::default()),
            masking: None,
            subscriptions: Arc::new(RwLock::new(SubscriptionRegistry::default())),
            provider_endpoints: Arc::new(RwLock::new(HashMap::new())),
            http_client: crate::gateway::build_proxy_aware_http_client(
                Some(std::time::Duration::from_secs(15)),
                None,
            ),
            default_provider_id: default_provider_id.into(),
            custom_handler: None,
        }
    }

    pub fn with_groups(mut self, groups: HashMap<String, RoutingGroup>) -> Self {
        self.groups = Arc::new(RwLock::new(groups));
        self
    }

    pub fn with_masking_config(mut self, masking: MaskingConfig) -> Self {
        self.masking = Some(masking);
        self
    }

    /// Configure masking from a `MaskingEngine` (extracts config only; each request instantiates an isolated vault).
    pub fn with_masking(mut self, masking: Arc<MaskingEngine>) -> Self {
        self.masking = Some(masking.config().clone());
        self
    }

    pub fn with_provider_endpoint(
        self,
        provider_id: impl Into<String>,
        base_url: impl Into<String>,
        protocol: ProtocolKind,
        api_key: Option<String>,
    ) -> Self {
        self.provider_endpoints.write().insert(
            provider_id.into(),
            (base_url.into(), protocol, api_key),
        );
        self
    }

    pub fn with_subscriptions(mut self, reg: SubscriptionRegistry) -> Self {
        self.subscriptions = Arc::new(RwLock::new(reg));
        self
    }

    pub fn with_ledger(mut self, ledger: Arc<UsageLedger>) -> Self {
        self.ledger = ledger;
        self
    }

    pub fn with_custom_handler(mut self, handler: CustomExecutionHandler) -> Self {
        self.custom_handler = Some(handler);
        self
    }
}

/// Create an Axum router serving proxy gateway endpoints.
pub fn create_gateway_router(state: GatewayState) -> Router {
    Router::new()
        .route("/v1/chat/completions", post(handle_chat_completions))
        .route("/chat/completions", post(handle_chat_completions))
        .route("/v1/models", get(handle_models))
        .route("/models", get(handle_models))
        .route("/v1/responses", post(handle_responses))
        .route("/responses", post(handle_responses))
        .route("/v1/messages", post(handle_messages))
        .route("/messages", post(handle_messages))
        .route("/v1/magpie/quotas", get(handle_quotas))
        .route("/magpie/quotas", get(handle_quotas))
        .route("/v1/magpie/usage", get(handle_usage))
        .route("/magpie/usage", get(handle_usage))
        .with_state(state)
}

fn error_json(status: StatusCode, message: impl Into<String>, code: &str) -> Response {
    let body = json!({
        "error": {
            "message": message.into(),
            "type": "gateway_error",
            "code": code,
        }
    });
    (status, Json(body)).into_response()
}

#[derive(Debug, Clone)]
struct UpstreamExecError {
    status: Option<u16>,
    retry_after_secs: Option<u64>,
    message: String,
}

impl UpstreamExecError {
    fn is_failover_eligible(&self) -> bool {
        match self.status {
            None => true,
            Some(code) => code == 429 || code >= 500 || code == 408 || code == 401 || code == 402 || code == 403,
        }
    }
}

fn parse_error_status_and_retry_after(msg: &str) -> (Option<u16>, Option<u64>) {
    let mut found_status = None;
    let lower = msg.to_ascii_lowercase();
    for marker in ["http ", "status=", "status: ", "status "] {
        if let Some(idx) = lower.find(marker) {
            let rest = msg[idx + marker.len()..].trim_start();
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.len() == 3 {
                if let Ok(code) = digits.parse::<u16>() {
                    if (400..=599).contains(&code) {
                        found_status = Some(code);
                        break;
                    }
                }
            }
        }
    }
    if found_status.is_none() {
        for tok in msg.split(|c: char| !c.is_ascii_digit()) {
            if tok.len() == 3 {
                if let Ok(code) = tok.parse::<u16>() {
                    if matches!(code, 400 | 401 | 402 | 403 | 404 | 408 | 429 | 500 | 502 | 503 | 504 | 529) {
                        found_status = Some(code);
                        break;
                    }
                }
            }
        }
    }

    let mut retry_after = None;
    if let Some(idx) = lower.find("retry-after:") {
        let rest = msg[idx + "retry-after:".len()..].trim_start();
        let val_str: String = rest
            .chars()
            .take_while(|&c| c != ')' && c != ',' && c != ';' && c != '\n')
            .collect();
        retry_after = parse_retry_after_header(val_str.trim());
    }

    (found_status, retry_after)
}

enum UpstreamOutcome {
    Buffered(UnifiedResponse),
    Sse {
        response: reqwest::Response,
        provider_id: String,
        model: String,
        proto: ProtocolKind,
    },
}

fn unmask_unified_response(resp: &mut UnifiedResponse, masking: Option<&MaskingEngine>) {
    let Some(engine) = masking else {
        return;
    };
    resp.content = engine.unmask_text(&resp.content);
    if let Some(ref mut reason) = resp.reasoning {
        *reason = engine.unmask_text(reason);
    }
    for tc in &mut resp.tool_calls {
        tc.arguments = engine.unmask_text(&tc.arguments);
    }
}

fn mask_unified_request(
    state: &GatewayState,
    unified_req: &mut UnifiedRequest,
) -> Result<(Option<Arc<MaskingEngine>>, usize), Response> {
    // Instantiate isolated per-request MaskingEngine so vaults never leak across requests/tenants
    let req_masking = state
        .masking
        .as_ref()
        .filter(|cfg| cfg.enabled)
        .map(|cfg| Arc::new(MaskingEngine::new(cfg.clone())));

    let mut masking_hits = 0usize;
    if let Some(ref masking) = req_masking {
        if !unified_req.system_prompt.is_empty() {
            let res = masking.mask_text(&unified_req.system_prompt);
            if res.blocked {
                return Err(error_json(
                    StatusCode::FORBIDDEN,
                    res.block_reason
                        .unwrap_or_else(|| "Prompt blocked by masking policy".to_string()),
                    "content_blocked",
                ));
            }
            masking_hits += res.hits.len();
            unified_req.system_prompt = res.masked_text;
        }
        for msg in &mut unified_req.messages {
            let res = masking.mask_text(&msg.content);
            if res.blocked {
                return Err(error_json(
                    StatusCode::FORBIDDEN,
                    res.block_reason
                        .unwrap_or_else(|| "Message blocked by masking policy".to_string()),
                    "content_blocked",
                ));
            }
            masking_hits += res.hits.len();
            msg.content = res.masked_text;

            if let Some(ref mut reason) = msg.reasoning {
                let res = masking.mask_text(reason);
                if res.blocked {
                    return Err(error_json(
                        StatusCode::FORBIDDEN,
                        res.block_reason
                            .unwrap_or_else(|| "Message blocked by masking policy".to_string()),
                        "content_blocked",
                    ));
                }
                masking_hits += res.hits.len();
                *reason = res.masked_text;
            }

            for tc in &mut msg.tool_calls {
                if !tc.arguments.is_empty() {
                    let res = masking.mask_text(&tc.arguments);
                    if res.blocked {
                        return Err(error_json(
                            StatusCode::FORBIDDEN,
                            res.block_reason
                                .unwrap_or_else(|| "Message blocked by masking policy".to_string()),
                            "content_blocked",
                        ));
                    }
                    masking_hits += res.hits.len();
                    tc.arguments = res.masked_text;
                }
            }
        }
    }

    Ok((req_masking, masking_hits))
}

fn record_successful_completion(
    state: &GatewayState,
    session_id: String,
    target: &crate::gateway::routing::ResolvedRouteTarget,
    requested_model: &str,
    usage: &UnifiedUsage,
    ttft_ms: Option<u64>,
    elapsed_ms: u64,
    candidates_considered: usize,
    masking_hits: usize,
    now_ms: i64,
) {
    let seat_key = format!("{}/{}", target.provider_id, target.model);
    let record = UsageRecord::new(
        format!("use_{}", uuid::Uuid::new_v4()),
        session_id,
        target.provider_id.clone(),
        target.model.clone(),
        usage.input_tokens,
        usage.output_tokens,
        usage.cache_read_tokens,
        0,
        ttft_ms.or(Some(elapsed_ms)),
        Some(elapsed_ms),
        now_ms,
    );
    let _ = state.ledger.record(record.clone());

    let mut metrics = state.metrics.write();
    metrics.record_metrics(
        &seat_key,
        usage.total_tokens,
        Some(elapsed_ms),
        ttft_ms.or(Some(elapsed_ms)),
        record.tps,
        now_ms,
    );
    metrics.push_trace(RouteDecisionTrace {
        timestamp_ms: now_ms,
        requested_model: requested_model.to_string(),
        resolved_provider_id: target.provider_id.clone(),
        resolved_model: target.model.clone(),
        strategy: target.strategy,
        reason: target.reason.clone(),
        candidates_considered,
        masking_hits,
    });
}

fn format_sse_event_from_chunk(chunk_id: &str, model: &str, chunk: &UnifiedStreamChunk) -> Event {
    let sse_line = encode_openai_chat_chunk(chunk_id, model, chunk);
    let json_data = sse_line
        .trim()
        .strip_prefix("data:")
        .map(str::trim)
        .unwrap_or("{}");
    Event::default().data(json_data)
}


mod part_2;
pub use part_2::*;
use part_2::resolve_gateway_upstream_target;
mod part_3;
pub use part_3::*;
use part_3::start_upstream_request;
