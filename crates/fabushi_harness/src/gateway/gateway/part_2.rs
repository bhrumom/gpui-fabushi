use super::*;

/// Handle `/v1/chat/completions` supporting both synchronous JSON and streaming SSE.
pub async fn handle_chat_completions(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let session_id = normalize_session_header(&headers)
        .unwrap_or_else(|| format!("sess_{}", uuid::Uuid::new_v4()));

    let mut unified_req = match inbound_chat_completions_to_unified(&payload) {
        Ok(req) => req,
        Err(e) => return error_json(StatusCode::BAD_REQUEST, e.to_string(), "invalid_request"),
    };

    let (req_masking, masking_hits) = match mask_unified_request(&state, &mut unified_req) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };

    let now_ms = chrono::Utc::now().timestamp_millis();
    let prompt_preview = unified_req
        .messages
        .last()
        .map(|m| m.content.as_str())
        .unwrap_or("");

    // Resolve routing group or direct provider/model
    let candidates = {
        let groups = state.groups.read();
        let mut metrics = state.metrics.write();
        let is_group = unified_req.model.starts_with("group/")
            || groups.contains_key(unified_req.model.trim());
        if is_group {
            match resolve_group_targets(
                &unified_req.model,
                &groups,
                &mut metrics,
                &state.default_provider_id,
                Some(&session_id),
                prompt_preview,
                unified_req.messages.len(),
                unified_req.tools.len(),
                now_ms,
            ) {
                Ok(targets) => targets,
                Err(e) => {
                    return error_json(StatusCode::NOT_FOUND, e.to_string(), "routing_group_error");
                }
            }
        } else {
            let (prov, m) = crate::gateway::routing::split_target_spec(
                &unified_req.model,
                &state.default_provider_id,
            );
            vec![crate::gateway::routing::ResolvedRouteTarget {
                provider_id: prov,
                model: m,
                strategy: crate::gateway::routing::RoutingStrategy::Order,
                reason: "direct_model".to_string(),
            }]
        }
    };

    // Filter to non-cooled candidates and iterate with failover on 429/5xx
    let active_candidates: Vec<_> = {
        let m = state.metrics.read();
        candidates
            .into_iter()
            .filter(|c| {
                let target_key = format!("{}/{}", c.provider_id, c.model);
                let cooled = m.seats.get(&target_key).is_some_and(|s| s.is_in_cooldown(now_ms))
                    || m.circuit_breaker.is_in_rest(&target_key, now_ms);
                !cooled
            })
            .collect()
    };

    if active_candidates.is_empty() {
        return error_json(
            StatusCode::SERVICE_UNAVAILABLE,
            "All candidate providers/seats are currently in cooldown or rest",
            "circuit_open",
        );
    }

    let candidates_considered = active_candidates.len();
    let requested_model_str = payload["model"].as_str().unwrap_or("").to_string();
    let mut last_err: Option<UpstreamExecError> = None;

    for target in active_candidates {
        let mut attempt_req = unified_req.clone();
        attempt_req.model = target.model.clone();
        let start_instant = std::time::Instant::now();

        let outcome_res = if let Some(ref handler) = state.custom_handler {
            match handler(attempt_req.clone(), Some(session_id.clone())).await {
                Ok(resp) => Ok(UpstreamOutcome::Buffered(resp)),
                Err(err_msg) => {
                    let (status, retry_after_secs) = parse_error_status_and_retry_after(&err_msg);
                    Err(UpstreamExecError {
                        status,
                        retry_after_secs,
                        message: err_msg,
                    })
                }
            }
        } else {
            start_upstream_request(&state, &target.provider_id, &attempt_req).await
        };

        match outcome_res {
            Ok(UpstreamOutcome::Buffered(mut resp)) => {
                let elapsed_ms = start_instant.elapsed().as_millis() as u64;
                unmask_unified_response(&mut resp, req_masking.as_deref());
                record_successful_completion(
                    &state,
                    session_id,
                    &target,
                    &requested_model_str,
                    &resp.usage,
                    Some(elapsed_ms),
                    elapsed_ms,
                    candidates_considered,
                    masking_hits,
                    now_ms,
                );

                if unified_req.stream {
                    let chunk_id = format!("chatcmpl-{}", uuid::Uuid::new_v4());
                    let model_name = resp.model.clone();
                    let stream_chunk = UnifiedStreamChunk {
                        text_delta: resp.content,
                        reasoning_delta: resp.reasoning,
                        tool_calls: resp.tool_calls,
                        finish_reason: Some(resp.finish_reason),
                        usage: Some(resp.usage),
                    };

                    let events = vec![
                        Ok::<_, Infallible>(format_sse_event_from_chunk(&chunk_id, &model_name, &stream_chunk)),
                        Ok::<_, Infallible>(Event::default().data("[DONE]")),
                    ];
                    return Sse::new(stream::iter(events))
                        .keep_alive(KeepAlive::default())
                        .into_response();
                } else {
                    let out_val = unified_to_chat_completions_json(&resp);
                    return Json(out_val).into_response();
                }
            }
            Ok(UpstreamOutcome::Sse {
                response,
                provider_id: _prov_id,
                model: stream_model,
                proto,
            }) => {
                let chunk_id = format!("chatcmpl-{}", uuid::Uuid::new_v4());
                let state_clone = state.clone();
                let target_clone = target.clone();
                let session_clone = session_id.clone();
                let req_model_clone = requested_model_str.clone();
                let masking_clone = req_masking.clone();

                let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(64);
                let task = tokio::spawn(async move {
                    let mut resp = response;
                    let mut raw_bytes = Vec::<u8>::new();
                    let mut current_event = String::new();
                    let mut text_unmasker = StreamingUnmasker::new();
                    let mut think_unmasker = StreamingUnmasker::new();
                    let mut total_usage = UnifiedUsage::default();
                    let mut ttft_ms: Option<u64> = None;
                    let mut call_counter = 0usize;
                    let mut sent_done = false;
                    let mut finished_ok = true;
                    let mut stream_err: Option<(u16, String)> = None;

                    let mut process_line = |line: &str| -> Result<Option<UnifiedStreamChunk>, ProtocolError> {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            current_event.clear();
                            return Ok(None);
                        }
                        if trimmed.starts_with(':')
                            || trimmed.starts_with("id:")
                            || trimmed.starts_with("retry:")
                        {
                            return Ok(None);
                        }
                        if let Some(ev) = trimmed.strip_prefix("event:") {
                            current_event = ev.trim().to_string();
                            return Ok(None);
                        }
                        match proto {
                            ProtocolKind::ChatCompletions => parse_openai_sse_chunk(trimmed),
                            ProtocolKind::GeminiGenerateContent => {
                                let res = parse_gemini_sse_chunk(trimmed, call_counter);
                                if let Ok(Some(ref c)) = res {
                                    call_counter += c.tool_calls.len();
                                }
                                res
                            }
                            ProtocolKind::AnthropicMessages => {
                                parse_anthropic_sse_event(&current_event, trimmed)
                            }
                            ProtocolKind::CodexResponses => {
                                parse_responses_sse_chunk(&current_event, trimmed)
                            }
                        }
                    };

                    'outer: loop {
                        let bytes_chunk = match resp.chunk().await {
                            Ok(Some(chunk)) => chunk,
                            Ok(None) => break 'outer,
                            Err(e) => {
                                finished_ok = false;
                                stream_err = Some((502, format!("Upstream SSE stream read failed: {e}")));
                                break 'outer;
                            }
                        };
                        if tx.is_closed() {
                            finished_ok = false;
                            break;
                        }
                        raw_bytes.extend_from_slice(&bytes_chunk);
                        while let Some(pos) = raw_bytes.iter().position(|&b| b == b'\n') {
                            let line = String::from_utf8_lossy(&raw_bytes[..pos])
                                .trim_end_matches('\r')
                                .to_string();
                            raw_bytes.drain(..=pos);
                            let line_trim = line.trim();
                            let data_part = line_trim.strip_prefix("data:").map(str::trim).unwrap_or(line_trim);
                            if data_part == "[DONE]" {
                                sent_done = true;
                                break 'outer;
                            }
                            match process_line(&line) {
                                Ok(Some(mut uchunk)) => {
                                    if let Some(ref u) = uchunk.usage {
                                        if u.input_tokens > 0 {
                                            total_usage.input_tokens = u.input_tokens;
                                        }
                                        if u.output_tokens > 0 {
                                            total_usage.output_tokens = u.output_tokens;
                                        }
                                        if u.cache_read_tokens > 0 {
                                            total_usage.cache_read_tokens = u.cache_read_tokens;
                                        }
                                        total_usage.total_tokens = if u.total_tokens > 0 {
                                            u.total_tokens
                                        } else {
                                            total_usage.input_tokens + total_usage.output_tokens
                                        };
                                    }
                                    if let Some(ref eng) = masking_clone {
                                        if !uchunk.text_delta.is_empty() {
                                            uchunk.text_delta = text_unmasker.push(&uchunk.text_delta, eng);
                                        }
                                        if let Some(ref r) = uchunk.reasoning_delta {
                                            let unmasked_r = think_unmasker.push(r, eng);
                                            uchunk.reasoning_delta = (!unmasked_r.is_empty()).then_some(unmasked_r);
                                        }
                                        for tc in &mut uchunk.tool_calls {
                                            tc.arguments = eng.unmask_text(&tc.arguments);
                                        }
                                    }
                                    if ttft_ms.is_none()
                                        && (!uchunk.text_delta.is_empty() || uchunk.reasoning_delta.is_some())
                                    {
                                        ttft_ms = Some(start_instant.elapsed().as_millis() as u64);
                                    }
                                    if !uchunk.text_delta.is_empty()
                                        || uchunk.reasoning_delta.is_some()
                                        || !uchunk.tool_calls.is_empty()
                                        || uchunk.finish_reason.is_some()
                                        || uchunk.usage.is_some()
                                    {
                                        let ev = format_sse_event_from_chunk(&chunk_id, &stream_model, &uchunk);
                                        if tx.send(Ok(ev)).await.is_err() {
                                            finished_ok = false;
                                            break 'outer;
                                        }
                                    }
                                }
                                Ok(None) => {}
                                Err(ProtocolError::Upstream(msg)) => {
                                    finished_ok = false;
                                    stream_err = Some((502, msg));
                                    break 'outer;
                                }
                                Err(ProtocolError::InvalidJson(msg))
                                | Err(ProtocolError::MissingField(msg)) => {
                                    if line_trim
                                        .strip_prefix("data:")
                                        .is_some_and(|d| !d.trim().is_empty())
                                    {
                                        finished_ok = false;
                                        stream_err = Some((502, msg));
                                        break 'outer;
                                    }
                                }
                            }
                        }
                    }

                    if finished_ok && !raw_bytes.is_empty() && !sent_done {
                        let line = String::from_utf8_lossy(&raw_bytes)
                            .trim_end_matches('\r')
                            .to_string();
                        let line_trim = line.trim();
                        let data_part = line_trim.strip_prefix("data:").map(str::trim).unwrap_or(line_trim);
                        if data_part != "[DONE]" {
                            match process_line(&line) {
                                Ok(Some(mut uchunk)) => {
                                    if let Some(ref eng) = masking_clone {
                                        if !uchunk.text_delta.is_empty() {
                                            uchunk.text_delta = text_unmasker.push(&uchunk.text_delta, eng);
                                        }
                                        if let Some(ref r) = uchunk.reasoning_delta {
                                            let unmasked_r = think_unmasker.push(r, eng);
                                            uchunk.reasoning_delta = (!unmasked_r.is_empty()).then_some(unmasked_r);
                                        }
                                        for tc in &mut uchunk.tool_calls {
                                            tc.arguments = eng.unmask_text(&tc.arguments);
                                        }
                                    }
                                    let ev = format_sse_event_from_chunk(&chunk_id, &stream_model, &uchunk);
                                    let _ = tx.send(Ok(ev)).await;
                                }
                                Ok(None) => {}
                                Err(ProtocolError::Upstream(msg)) => {
                                    finished_ok = false;
                                    stream_err = Some((502, msg));
                                }
                                Err(ProtocolError::InvalidJson(msg))
                                | Err(ProtocolError::MissingField(msg)) => {
                                    if line_trim
                                        .strip_prefix("data:")
                                        .is_some_and(|d| !d.trim().is_empty())
                                    {
                                        finished_ok = false;
                                        stream_err = Some((502, msg));
                                    }
                                }
                            }
                        }
                    }

                    if finished_ok {
                        if let Some(ref eng) = masking_clone {
                            let rem_think = think_unmasker.finish(eng);
                            let rem_text = text_unmasker.finish(eng);
                            if !rem_think.is_empty() || !rem_text.is_empty() {
                                let flush_chunk = UnifiedStreamChunk {
                                    text_delta: rem_text,
                                    reasoning_delta: (!rem_think.is_empty()).then_some(rem_think),
                                    ..Default::default()
                                };
                                let ev = format_sse_event_from_chunk(&chunk_id, &stream_model, &flush_chunk);
                                let _ = tx.send(Ok(ev)).await;
                            }
                        }
                        let _ = tx.send(Ok(Event::default().data("[DONE]"))).await;
                        let elapsed_ms = start_instant.elapsed().as_millis() as u64;
                        record_successful_completion(
                            &state_clone,
                            session_clone,
                            &target_clone,
                            &req_model_clone,
                            &total_usage,
                            ttft_ms,
                            elapsed_ms,
                            candidates_considered,
                            masking_hits,
                            now_ms,
                        );
                    } else if let Some((err_status, err_msg)) = stream_err {
                        let err_payload = json!({
                            "error": {
                                "message": &err_msg,
                                "type": "upstream_error",
                            }
                        });
                        let _ = tx
                            .send(Ok(Event::default().data(err_payload.to_string())))
                            .await;
                        let seat_key = format!("{}/{}", target_clone.provider_id, target_clone.model);
                        let (parsed_status, retry_after) =
                            parse_error_status_and_retry_after(&err_msg);
                        let mut metrics = state_clone.metrics.write();
                        metrics.record_failure_disambiguated(
                            &seat_key,
                            &target_clone.provider_id,
                            parsed_status.unwrap_or(err_status),
                            &err_msg,
                            retry_after,
                            None,
                            chrono::Utc::now().timestamp_millis(),
                        );
                    }
                });

                struct SseTaskAbortGuard(Option<tokio::task::JoinHandle<()>>);
                impl Drop for SseTaskAbortGuard {
                    fn drop(&mut self) {
                        if let Some(h) = self.0.take() {
                            h.abort();
                        }
                    }
                }
                let guard = SseTaskAbortGuard(Some(task));
                let sse_stream = stream::unfold((rx, guard), |(mut rx, guard)| async move {
                    rx.recv().await.map(|item| (item, (rx, guard)))
                });
                return Sse::new(sse_stream)
                    .keep_alive(KeepAlive::default())
                    .into_response();
            }
            Err(err) => {
                let seat_key = format!("{}/{}", target.provider_id, target.model);
                {
                    let mut metrics = state.metrics.write();
                    metrics.record_failure_disambiguated(
                        &seat_key,
                        &target.provider_id,
                        err.status.unwrap_or(502),
                        &err.message,
                        err.retry_after_secs,
                        None,
                        now_ms,
                    );
                }
                let retry = err.is_failover_eligible();
                last_err = Some(err);
                if !retry {
                    break;
                }
            }
        }
    }

    let final_err = last_err.unwrap_or(UpstreamExecError {
        status: Some(502),
        retry_after_secs: None,
        message: "All upstream candidates failed".to_string(),
    });
    let resp_status = final_err
        .status
        .and_then(|c| StatusCode::from_u16(c).ok())
        .filter(|s| s.as_u16() == 429 || s.as_u16() == 504 || s.as_u16() == 503 || s.as_u16() == 401 || s.as_u16() == 400)
        .unwrap_or(StatusCode::BAD_GATEWAY);
    error_json(resp_status, final_err.message, "upstream_error")
}

pub(super) fn parse_responses_sse_chunk(event_type: &str, data_line: &str) -> Result<Option<UnifiedStreamChunk>, ProtocolError> {
    let trimmed = data_line.trim();
    let json_str = trimmed.strip_prefix("data:").map(str::trim).unwrap_or(trimmed);
    if json_str.is_empty() || json_str == "[DONE]" || json_str.starts_with("event:") || json_str.starts_with(':') {
        return Ok(None);
    }
    let val: Value = serde_json::from_str(json_str)
        .map_err(|e| ProtocolError::InvalidJson(format!("Responses SSE JSON: {e}")))?;
    if let Some(err) = val.get("error").filter(|e| !e.is_null()) {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err.as_str())
            .unwrap_or("Responses SSE upstream error");
        return Err(ProtocolError::Upstream(msg.to_string()));
    }
    let etype = if event_type.is_empty() {
        val.get("type").and_then(Value::as_str).unwrap_or("")
    } else {
        event_type
    };
    if etype == "error" || val.get("type").and_then(Value::as_str) == Some("error") {
        let code = val
            .get("code")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let msg = val
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let err_text = match (code, msg) {
            (Some(c), Some(m)) => format!("{c}: {m}"),
            (None, Some(m)) => m.to_string(),
            (Some(c), None) => c.to_string(),
            (None, None) => "Responses SSE upstream error".to_string(),
        };
        return Err(ProtocolError::Upstream(err_text));
    }
    match etype {
        "error" => unreachable!("handled above"),
        "response.failed" => {
            let msg = val
                .get("response")
                .and_then(|r| r.get("error"))
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .or_else(|| val.get("message").and_then(Value::as_str))
                .unwrap_or("Responses stream failed");
            Err(ProtocolError::Upstream(msg.to_string()))
        }
        "response.incomplete" => {
            let resp = val.get("response");
            let status_failed = resp
                .and_then(|r| r.get("status"))
                .and_then(Value::as_str)
                == Some("failed");
            let resp_err = resp
                .and_then(|r| r.get("error"))
                .filter(|e| !e.is_null());
            if status_failed || resp_err.is_some() {
                let msg = resp_err
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .or_else(|| {
                        resp.and_then(|r| r.get("incomplete_details"))
                            .and_then(|d| d.get("reason"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("Responses stream failed");
                return Err(ProtocolError::Upstream(msg.to_string()));
            }
            Ok(None)
        }
        "response.output_text.delta" => Ok(Some(UnifiedStreamChunk {
            text_delta: val.get("delta").and_then(Value::as_str).unwrap_or_default().to_string(),
            ..Default::default()
        })),
        "response.reasoning_summary_text.delta" => Ok(Some(UnifiedStreamChunk {
            reasoning_delta: val.get("delta").and_then(Value::as_str).map(ToString::to_string),
            ..Default::default()
        })),
        "response.completed" => {
            let resp = val.get("response");
            if resp.and_then(|r| r.get("status")).and_then(Value::as_str) == Some("failed") {
                let msg = resp
                    .and_then(|r| r.get("error"))
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("Responses stream failed");
                return Err(ProtocolError::Upstream(msg.to_string()));
            }
            let usage = resp.and_then(|r| r.get("usage")).map(|u| {
                let inp = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let outp = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                UnifiedUsage {
                    input_tokens: inp,
                    output_tokens: outp,
                    cache_read_tokens: 0,
                    total_tokens: u.get("total_tokens").and_then(Value::as_u64).unwrap_or(inp + outp),
                }
            });
            Ok(Some(UnifiedStreamChunk {
                finish_reason: Some("stop".to_string()),
                usage,
                ..Default::default()
            }))
        }
        _ => Ok(None),
    }
}

pub(super) fn resolve_gateway_upstream_target(
    state: &GatewayState,
    provider_id: &str,
) -> (String, ProtocolKind, Option<String>, HashMap<String, String>) {
    if let Some((url, proto, key)) = state.provider_endpoints.read().get(provider_id).cloned() {
        return (url, proto, key, HashMap::new());
    }
    if let Some(sub) = state
        .subscriptions
        .read()
        .accounts
        .iter()
        .find(|a| a.id == provider_id)
        .cloned()
    {
        if let Some(url) = sub.base_url {
            let hdrs = sub.headers.into_iter().collect();
            return (url, sub.protocol, sub.access_token, hdrs);
        }
    }
    let preset = find_preset(provider_id);
    let resolved_ep = resolve_preset_endpoints(provider_id, None, None);

    let base_url = resolved_ep
        .as_ref()
        .map(|e| e.base_url.clone())
        .or_else(|| preset.as_ref().and_then(|p| p.chat_url.clone()))
        .unwrap_or_else(|| "https://api.openai.com/v1".to_string());

    let proto = resolved_ep
        .as_ref()
        .map(|e| e.protocol)
        .or_else(|| preset.as_ref().map(|p| p.default_protocol))
        .unwrap_or(ProtocolKind::ChatCompletions);

    (base_url, proto, None, HashMap::new())
}

