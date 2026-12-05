use super::*;

pub(super) async fn start_upstream_request(
    state: &GatewayState,
    provider_id: &str,
    req: &UnifiedRequest,
) -> Result<UpstreamOutcome, UpstreamExecError> {
    let (base_url, proto, api_key, extra_headers) =
        resolve_gateway_upstream_target(state, provider_id);

    let (url, payload) = match proto {
        ProtocolKind::GeminiGenerateContent => (
            resolve_gemini_endpoint_url(&base_url, &req.model, req.stream),
            build_gemini_generate_content_payload(req),
        ),
        ProtocolKind::AnthropicMessages => (
            resolve_anthropic_messages_url(&base_url),
            unified_to_anthropic_request_json(req),
        ),
        ProtocolKind::CodexResponses => (
            format!("{}/responses", base_url.trim_end_matches('/')),
            unified_to_responses_request_json(req),
        ),
        ProtocolKind::ChatCompletions => {
            let url = if base_url.ends_with("/chat/completions") {
                base_url
            } else {
                format!("{}/chat/completions", base_url.trim_end_matches('/'))
            };
            (url, unified_to_chat_completions_request_json(req))
        }
    };

    let mut builder = state
        .http_client
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json");
    if let Some(ref key) = api_key {
        if !key.trim().is_empty() {
            if proto == ProtocolKind::AnthropicMessages {
                builder = builder.header("x-api-key", key.trim());
            } else if proto == ProtocolKind::GeminiGenerateContent {
                builder = builder.header("x-goog-api-key", key.trim());
            } else {
                builder = builder.bearer_auth(key.trim());
            }
        }
    }
    if req.stream {
        builder = builder.header(reqwest::header::ACCEPT, "text/event-stream");
    }
    for (k, v) in &extra_headers {
        builder = builder.header(k.as_str(), v.as_str());
    }

    let res = builder.json(&payload).send().await.map_err(|e| UpstreamExecError {
        status: None,
        retry_after_secs: None,
        message: format!("HTTP request failed: {}", crate::gateway::format_reqwest_error_chain(&e)),
    })?;

    let status = res.status();
    if !status.is_success() {
        let retry_after_secs = res
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after_header);
        let text = res.text().await.unwrap_or_default();
        return Err(UpstreamExecError {
            status: Some(status.as_u16()),
            retry_after_secs,
            message: format!("Upstream HTTP {status}: {text}"),
        });
    }

    let is_sse = req.stream
        && res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|ct| !ct.to_ascii_lowercase().contains("application/json"))
            .unwrap_or(true);

    if is_sse {
        return Ok(UpstreamOutcome::Sse {
            response: res,
            provider_id: provider_id.to_string(),
            model: req.model.clone(),
            proto,
        });
    }

    let text = res.text().await.map_err(|e| UpstreamExecError {
        status: Some(status.as_u16()),
        retry_after_secs: None,
        message: format!("Read body failed: {e}"),
    })?;

    let parsed = match proto {
        ProtocolKind::GeminiGenerateContent => parse_gemini_response_json(provider_id, &req.model, &text),
        ProtocolKind::AnthropicMessages => parse_anthropic_response_json(provider_id, &req.model, &text),
        ProtocolKind::CodexResponses => parse_responses_response_json(provider_id, &req.model, &text),
        ProtocolKind::ChatCompletions => parse_chat_completions_response_json(provider_id, &req.model, &text),
    }
    .map_err(|e| UpstreamExecError {
        status: Some(502),
        retry_after_secs: None,
        message: format!("Protocol error: {e}"),
    })?;

    Ok(UpstreamOutcome::Buffered(parsed))
}

/// Fallback executor sending HTTP requests to resolved upstream provider.
pub(super) async fn execute_upstream_request(
    state: &GatewayState,
    provider_id: &str,
    req: &UnifiedRequest,
) -> Result<UnifiedResponse, String> {
    let mut non_stream_req = req.clone();
    non_stream_req.stream = false;
    match start_upstream_request(state, provider_id, &non_stream_req).await {
        Ok(UpstreamOutcome::Buffered(resp)) => Ok(resp),
        Ok(UpstreamOutcome::Sse { .. }) => Err("Unexpected SSE stream in buffered mode".to_string()),
        Err(e) => Err(e.message),
    }
}

/// Handle `GET /v1/models` in OpenAI-compatible schema format.
pub async fn handle_models(State(state): State<GatewayState>) -> Json<Value> {
    let now = chrono::Utc::now().timestamp();
    let mut model_list = Vec::new();

    // 1. Configured virtual routing groups
    {
        let groups = state.groups.read();
        for g in groups.values() {
            model_list.push(json!({
                "id": g.qualified_model_name(),
                "object": "model",
                "created": now,
                "owned_by": "magpie",
                "permission": [],
                "root": g.canonical_id(),
                "parent": null,
            }));
            model_list.push(json!({
                "id": g.canonical_id(),
                "object": "model",
                "created": now,
                "owned_by": "magpie",
                "permission": [],
                "root": g.canonical_id(),
                "parent": null,
            }));
        }
    }

    // 2. Discovered subscription accounts
    {
        let reg = state.subscriptions.read();
        for acc in &reg.accounts {
            if let Some(ref def_m) = acc.default_model {
                model_list.push(json!({
                    "id": def_m,
                    "object": "model",
                    "created": now,
                    "owned_by": acc.kind.as_str(),
                }));
            }
        }
    }

    // 3. Common catalog models
    for std_model in [
        "gpt-4o",
        "gpt-4o-mini",
        "claude-3-5-sonnet-20241022",
        "claude-3-5-haiku-20241022",
        "gemini-2.5-flash",
        "gemini-2.5-pro",
        "deepseek-chat",
        "deepseek-reasoner",
        "qwen-plus",
        "glm-4-plus",
    ] {
        if !model_list.iter().any(|v| v["id"] == std_model) {
            model_list.push(json!({
                "id": std_model,
                "object": "model",
                "created": now,
                "owned_by": "system",
            }));
        }
    }

    Json(json!({
        "object": "list",
        "data": model_list,
    }))
}

/// Handle `POST /v1/responses`.
pub async fn handle_responses(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let session_id = normalize_session_header(&headers)
        .unwrap_or_else(|| format!("sess_{}", uuid::Uuid::new_v4()));

    let mut unified_req = match inbound_responses_to_unified(&payload) {
        Ok(r) => r,
        Err(e) => return error_json(StatusCode::BAD_REQUEST, e.to_string(), "invalid_request"),
    };

    let (req_masking, _masking_hits) = match mask_unified_request(&state, &mut unified_req) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };

    let (prov, _model) = crate::gateway::routing::split_target_spec(&unified_req.model, &state.default_provider_id);

    let res = if let Some(ref handler) = state.custom_handler {
        handler(unified_req, Some(session_id)).await
    } else {
        execute_upstream_request(&state, &prov, &unified_req).await
    };

    match res {
        Ok(mut resp) => {
            unmask_unified_response(&mut resp, req_masking.as_deref());
            Json(unified_to_responses_json(&resp)).into_response()
        }
        Err(e) => error_json(StatusCode::BAD_GATEWAY, e, "upstream_error"),
    }
}

/// Handle `POST /v1/messages`.
pub async fn handle_messages(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let session_id = normalize_session_header(&headers)
        .unwrap_or_else(|| format!("sess_{}", uuid::Uuid::new_v4()));

    let mut unified_req = match inbound_anthropic_to_unified(&payload) {
        Ok(r) => r,
        Err(e) => return error_json(StatusCode::BAD_REQUEST, e.to_string(), "invalid_request"),
    };

    let (req_masking, _masking_hits) = match mask_unified_request(&state, &mut unified_req) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };

    let (prov, _model) = crate::gateway::routing::split_target_spec(&unified_req.model, &state.default_provider_id);

    let res = if let Some(ref handler) = state.custom_handler {
        handler(unified_req, Some(session_id)).await
    } else {
        execute_upstream_request(&state, &prov, &unified_req).await
    };

    match res {
        Ok(mut resp) => {
            unmask_unified_response(&mut resp, req_masking.as_deref());
            Json(unified_to_anthropic_json(&resp)).into_response()
        }
        Err(e) => error_json(StatusCode::BAD_GATEWAY, e, "upstream_error"),
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct QuotasView {
    pub rests: HashMap<String, RestState>,
    pub seats: HashMap<String, RouteSeatMetrics>,
    pub forbidden_alike: HashSet<String>,
}

/// Handle `GET /v1/magpie/quotas`.
pub async fn handle_quotas(State(state): State<GatewayState>) -> Json<QuotasView> {
    let metrics = state.metrics.read();
    Json(QuotasView {
        rests: metrics.circuit_breaker.rests.clone(),
        seats: metrics.seats.clone(),
        forbidden_alike: metrics.circuit_breaker.known_forbidden_alike.clone(),
    })
}

#[derive(Debug, Deserialize)]
pub struct UsageQueryParams {
    pub session: Option<String>,
    pub since_ms: Option<i64>,
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UsageResponseView {
    pub summary: UsageSummary,
    pub records: Vec<UsageRecord>,
}

/// Handle `GET /v1/magpie/usage`.
pub async fn handle_usage(
    State(state): State<GatewayState>,
    Query(params): Query<UsageQueryParams>,
) -> Json<UsageResponseView> {
    let limit = params.limit.unwrap_or(50).min(500);
    let summary = if let Some(ref sess) = params.session {
        state.ledger.summary_for_session(sess)
    } else {
        state.ledger.summary(params.since_ms)
    };
    let records = state.ledger.query_records(limit, params.session.as_deref());

    Json(UsageResponseView { summary, records })
}

/// Embedded loopback gateway server handle.
pub struct GatewayServerHandle {
    pub(super) addr: SocketAddr,
    pub(super) shutdown_tx: watch::Sender<bool>,
    pub(super) task_handle: tokio::task::JoinHandle<()>,
}

impl GatewayServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.task_handle.await;
    }
}

/// Loopback server capable of binding to `127.0.0.1:<port>` with graceful shutdown.
pub struct GatewayServer {
    pub(super) state: GatewayState,
    pub(super) listener: Option<tokio::net::TcpListener>,
    pub(super) addr: Option<SocketAddr>,
    pub(super) shutdown_tx: Option<watch::Sender<bool>>,
    pub(super) shutdown_rx: Option<watch::Receiver<bool>>,
}

impl GatewayServer {
    pub async fn bind(state: GatewayState, addr: SocketAddr) -> Result<Self, std::io::Error> {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        Ok(Self {
            state,
            listener: Some(listener),
            addr: Some(local_addr),
            shutdown_tx: Some(shutdown_tx),
            shutdown_rx: Some(shutdown_rx),
        })
    }

    pub async fn bind_loopback(state: GatewayState, port: u16) -> Result<Self, std::io::Error> {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        Self::bind(state, addr).await
    }

    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.addr
    }

    pub fn run_background(mut self) -> GatewayServerHandle {
        let addr = self.addr.expect("server must be bound");
        let listener = self.listener.take().expect("listener must exist");
        let shutdown_tx = self.shutdown_tx.take().expect("shutdown_tx must exist");
        let mut shutdown_rx = self.shutdown_rx.take().expect("shutdown_rx must exist");
        let router = create_gateway_router(self.state);

        let task_handle = tokio::spawn(async move {
            let srv = axum::serve(listener, router).with_graceful_shutdown(async move {
                let _ = shutdown_rx.changed().await;
            });
            let _ = srv.await;
        });

        GatewayServerHandle {
            addr,
            shutdown_tx,
            task_handle,
        }
    }
}
