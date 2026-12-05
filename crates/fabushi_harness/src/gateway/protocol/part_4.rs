use super::*;

/// Parse an OpenAI `/v1/chat/completions` JSON response into `UnifiedResponse`.
pub fn parse_chat_completions_response_json(
    provider_id: &str,
    model: &str,
    body: &str,
) -> Result<UnifiedResponse, ProtocolError> {
    let val: Value = serde_json::from_str(body)
        .map_err(|e| ProtocolError::InvalidJson(format!("OpenAI response JSON: {e}")))?;
    if let Some(err) = val.get("error").filter(|e| !e.is_null()) {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Unknown upstream OpenAI error");
        return Err(ProtocolError::Upstream(msg.to_string()));
    }
    let choice = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .ok_or_else(|| ProtocolError::InvalidJson("Missing choices in response".to_string()))?;

    let message = choice
        .get("message")
        .ok_or_else(|| ProtocolError::InvalidJson("Missing message in choice".to_string()))?;
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let reasoning = message
        .get("reasoning_content")
        .or_else(|| message.get("thought"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let finish_reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("stop")
        .to_string();

    let mut tool_calls = Vec::new();
    if let Some(tcs) = message.get("tool_calls").and_then(Value::as_array) {
        for (idx, tc) in tcs.iter().enumerate() {
            let id = tc
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = tc
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let arguments = tc
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or("{}")
                .to_string();
            tool_calls.push(UnifiedToolCall {
                id: if id.is_empty() { format!("call_{idx}") } else { id },
                name,
                arguments,
                thought_signature: None,
            });
        }
    }

    let usage = if let Some(u) = val.get("usage") {
        let input_tokens = u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0);
        let output_tokens = u.get("completion_tokens").and_then(Value::as_u64).unwrap_or(0);
        let cache_read_tokens = u
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total_tokens = u
            .get("total_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(input_tokens + output_tokens);
        UnifiedUsage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            total_tokens,
        }
    } else {
        UnifiedUsage::default()
    };

    Ok(UnifiedResponse {
        provider_id: provider_id.to_string(),
        model: model.to_string(),
        content,
        reasoning,
        tool_calls,
        finish_reason,
        usage,
    })
}

/// Parse an OpenAI `/v1/responses` JSON response into `UnifiedResponse`.
pub fn parse_responses_response_json(
    provider_id: &str,
    model: &str,
    body: &str,
) -> Result<UnifiedResponse, ProtocolError> {
    let val: Value = serde_json::from_str(body)
        .map_err(|e| ProtocolError::InvalidJson(format!("OpenAI responses JSON: {e}")))?;
    if let Some(err) = val.get("error").filter(|e| !e.is_null()) {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Unknown upstream error");
        return Err(ProtocolError::Upstream(msg.to_string()));
    }

    let mut content = val
        .get("output_text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut reasoning = None;
    let mut tool_calls = Vec::new();

    if let Some(output) = val.get("output").and_then(Value::as_array) {
        for item in output {
            let itype = item.get("type").and_then(Value::as_str).unwrap_or("");
            match itype {
                "message" => {
                    if content.is_empty() {
                        content = extract_text_from_content_value(item.get("content"));
                    }
                }
                "reasoning" => {
                    if let Some(summary) = item.get("summary").and_then(Value::as_array) {
                        for s in summary {
                            if let Some(t) = s.get("text").and_then(Value::as_str) {
                                reasoning = Some(t.to_string());
                            }
                        }
                    }
                }
                "function_call" => {
                    tool_calls.push(UnifiedToolCall {
                        id: item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("call_1")
                            .to_string(),
                        name: item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        arguments: item
                            .get("arguments")
                            .and_then(Value::as_str)
                            .unwrap_or("{}")
                            .to_string(),
                        thought_signature: None,
                    });
                }
                _ => {}
            }
        }
    }

    let usage = if let Some(u) = val.get("usage") {
        let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
        let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
        let cache_read_tokens = u
            .get("input_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total_tokens = u
            .get("total_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(input_tokens + output_tokens);
        UnifiedUsage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            total_tokens,
        }
    } else {
        UnifiedUsage::default()
    };

    Ok(UnifiedResponse {
        provider_id: provider_id.to_string(),
        model: model.to_string(),
        content,
        reasoning,
        finish_reason: if tool_calls.is_empty() { "stop".to_string() } else { "tool_calls".to_string() },
        tool_calls,
        usage,
    })
}

/// Parse an Anthropic `/v1/messages` JSON response into `UnifiedResponse`.
pub fn parse_anthropic_response_json(
    provider_id: &str,
    model: &str,
    body: &str,
) -> Result<UnifiedResponse, ProtocolError> {
    let val: Value = serde_json::from_str(body)
        .map_err(|e| ProtocolError::InvalidJson(format!("Anthropic response JSON: {e}")))?;
    if let Some(err) = val.get("error").filter(|e| !e.is_null()) {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Unknown upstream Anthropic error");
        return Err(ProtocolError::Upstream(msg.to_string()));
    }

    let mut text_parts = Vec::new();
    let mut reasoning = None;
    let mut tool_calls = Vec::new();

    if let Some(content) = val.get("content").and_then(Value::as_array) {
        for block in content {
            match block.get("type").and_then(Value::as_str).unwrap_or("") {
                "text" => {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        text_parts.push(t.to_string());
                    }
                }
                "thinking" => {
                    if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                        reasoning = Some(t.to_string());
                    }
                }
                "tool_use" => {
                    tool_calls.push(UnifiedToolCall {
                        id: block
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("toolu_1")
                            .to_string(),
                        name: block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        arguments: block
                            .get("input")
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "{}".to_string()),
                        thought_signature: None,
                    });
                }
                _ => {}
            }
        }
    }

    let finish_reason = val
        .get("stop_reason")
        .and_then(Value::as_str)
        .map(|s| match s {
            "end_turn" | "stop_sequence" => "stop".to_string(),
            "max_tokens" => "length".to_string(),
            "tool_use" => "tool_calls".to_string(),
            other => other.to_string(),
        })
        .unwrap_or_else(|| "stop".to_string());

    let usage = if let Some(u) = val.get("usage") {
        let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
        let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
        let cache_read_tokens = u
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        UnifiedUsage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            total_tokens: input_tokens + output_tokens,
        }
    } else {
        UnifiedUsage::default()
    };

    Ok(UnifiedResponse {
        provider_id: provider_id.to_string(),
        model: model.to_string(),
        content: text_parts.join("\n"),
        reasoning,
        tool_calls,
        finish_reason,
        usage,
    })
}

/// Parse a single OpenAI streaming SSE chunk line (e.g. `data: {"choices":[{"delta":{"content":"..."}}]}`).
pub fn parse_openai_sse_chunk(line_or_json: &str) -> Result<Option<UnifiedStreamChunk>, ProtocolError> {
    let trimmed = line_or_json.trim();
    let data = trimmed.strip_prefix("data:").map(str::trim).unwrap_or(trimmed);
    if data.is_empty() || data.starts_with(':') || data.starts_with("event:") {
        return Ok(None);
    }
    if data == "[DONE]" {
        return Ok(None);
    }

    let val: Value = serde_json::from_str(data)
        .map_err(|e| ProtocolError::InvalidJson(format!("OpenAI SSE JSON: {e}")))?;
    if let Some(err) = val.get("error").filter(|e| !e.is_null()) {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err.as_str())
            .unwrap_or("SSE upstream error");
        return Err(ProtocolError::Upstream(msg.to_string()));
    }
    if val.get("type").and_then(Value::as_str) == Some("error") {
        let msg = val
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| val.get("code").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or("SSE upstream error");
        return Err(ProtocolError::Upstream(msg.to_string()));
    }

    let choice = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first());

    let text_delta = choice
        .and_then(|c| c.get("delta"))
        .and_then(|d| d.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let reasoning_delta = choice
        .and_then(|c| c.get("delta"))
        .and_then(|d| d.get("reasoning_content").or_else(|| d.get("thought")))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let finish_reason = choice
        .and_then(|c| c.get("finish_reason"))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let mut tool_calls = Vec::new();
    if let Some(tcs) = choice
        .and_then(|c| c.get("delta"))
        .and_then(|d| d.get("tool_calls"))
        .and_then(Value::as_array)
    {
        for (idx, tc) in tcs.iter().enumerate() {
            let id = tc
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = tc
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let arguments = tc
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            tool_calls.push(UnifiedToolCall {
                id: if id.is_empty() { format!("call_{idx}") } else { id },
                name,
                arguments,
                thought_signature: None,
            });
        }
    }

    let usage = val.get("usage").map(|u| {
        let input_tokens = u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0);
        let output_tokens = u.get("completion_tokens").and_then(Value::as_u64).unwrap_or(0);
        let cache_read_tokens = u
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total_tokens = u
            .get("total_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(input_tokens + output_tokens);
        UnifiedUsage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            total_tokens,
        }
    });

    Ok(Some(UnifiedStreamChunk {
        text_delta,
        reasoning_delta,
        tool_calls,
        finish_reason,
        usage,
    }))
}

/// Parse an Anthropic streaming SSE event (`content_block_delta`, `message_delta`, etc.).
pub fn parse_anthropic_sse_event(
    event_type: &str,
    data: &str,
) -> Result<Option<UnifiedStreamChunk>, ProtocolError> {
    let trimmed = data.trim();
    let json_str = trimmed.strip_prefix("data:").map(str::trim).unwrap_or(trimmed);
    if json_str.is_empty() || json_str == "[DONE]" || json_str.starts_with(':') {
        return Ok(None);
    }

    let val: Value = serde_json::from_str(json_str)
        .map_err(|e| ProtocolError::InvalidJson(format!("Anthropic SSE JSON: {e}")))?;
    if let Some(err) = val.get("error").filter(|e| !e.is_null()) {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err.as_str())
            .unwrap_or("Anthropic SSE upstream error");
        return Err(ProtocolError::Upstream(msg.to_string()));
    }

    let etype = if event_type.is_empty() {
        val.get("type").and_then(Value::as_str).unwrap_or("")
    } else {
        event_type
    };

    if etype == "error" || val.get("type").and_then(Value::as_str) == Some("error") {
        let msg = val
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                val.get("code")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("Anthropic SSE upstream error");
        return Err(ProtocolError::Upstream(msg.to_string()));
    }

    match etype {
        "error" => unreachable!("handled above"),
        "content_block_delta" => {
            let delta = val.get("delta");
            let dtype = delta.and_then(|d| d.get("type")).and_then(Value::as_str).unwrap_or("");
            match dtype {
                "text_delta" => {
                    let text = delta
                        .and_then(|d| d.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    Ok(Some(UnifiedStreamChunk {
                        text_delta: text,
                        ..Default::default()
                    }))
                }
                "thinking_delta" => {
                    let thinking = delta
                        .and_then(|d| d.get("thinking"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    Ok(Some(UnifiedStreamChunk {
                        reasoning_delta: Some(thinking),
                        ..Default::default()
                    }))
                }
                "input_json_delta" => {
                    let partial = delta
                        .and_then(|d| d.get("partial_json"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0);
                    Ok(Some(UnifiedStreamChunk {
                        tool_calls: vec![UnifiedToolCall {
                            id: format!("toolu_{idx}"),
                            name: String::new(),
                            arguments: partial,
                            thought_signature: None,
                        }],
                        ..Default::default()
                    }))
                }
                _ => Ok(None),
            }
        }
        "content_block_start" => {
            let block = val.get("content_block");
            if block.and_then(|b| b.get("type")).and_then(Value::as_str) == Some("tool_use") {
                let id = block
                    .and_then(|b| b.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("toolu_1")
                    .to_string();
                let name = block
                    .and_then(|b| b.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                Ok(Some(UnifiedStreamChunk {
                    tool_calls: vec![UnifiedToolCall {
                        id,
                        name,
                        arguments: String::new(),
                        thought_signature: None,
                    }],
                    ..Default::default()
                }))
            } else {
                Ok(None)
            }
        }
        "message_delta" => {
            let finish_reason = val
                .get("delta")
                .and_then(|d| d.get("stop_reason"))
                .and_then(Value::as_str)
                .map(|s| match s {
                    "end_turn" | "stop_sequence" => "stop".to_string(),
                    "tool_use" => "tool_calls".to_string(),
                    "max_tokens" => "length".to_string(),
                    other => other.to_string(),
                });
            let usage = val.get("usage").map(|u| {
                let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                UnifiedUsage {
                    output_tokens,
                    total_tokens: output_tokens,
                    ..Default::default()
                }
            });
            Ok(Some(UnifiedStreamChunk {
                finish_reason,
                usage,
                ..Default::default()
            }))
        }
        "message_start" => {
            let usage = val.get("message").and_then(|m| m.get("usage")).map(|u| {
                let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let cache_read = u
                    .get("cache_read_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                UnifiedUsage {
                    input_tokens,
                    cache_read_tokens: cache_read,
                    total_tokens: input_tokens,
                    ..Default::default()
                }
            });
            Ok(Some(UnifiedStreamChunk {
                usage,
                ..Default::default()
            }))
        }
        _ => Ok(None),
    }
}

/// Parse a Gemini SSE delta line into `UnifiedStreamChunk`.
pub fn parse_gemini_sse_chunk(
    line_or_json: &str,
    call_counter: usize,
) -> Result<Option<UnifiedStreamChunk>, ProtocolError> {
    let delta = parse_gemini_sse_data(line_or_json, call_counter)?;
    let Some(d) = delta else {
        return Ok(None);
    };
    Ok(Some(UnifiedStreamChunk {
        text_delta: d.text_delta,
        reasoning_delta: (!d.thinking_delta.is_empty()).then_some(d.thinking_delta),
        tool_calls: d.tool_calls,
        finish_reason: d.finish_reason,
        usage: d.usage,
    }))
}

/// Encode a `UnifiedStreamChunk` into an OpenAI-compatible `data: {...}\n\n` SSE line.
pub fn encode_openai_chat_chunk(
    chunk_id: &str,
    model: &str,
    chunk: &UnifiedStreamChunk,
) -> String {
    let mut delta_obj = serde_json::Map::new();
    if !chunk.text_delta.is_empty() {
        delta_obj.insert("content".to_string(), json!(chunk.text_delta));
    }
    if let Some(ref reason) = chunk.reasoning_delta {
        delta_obj.insert("reasoning_content".to_string(), json!(reason));
    }
    if !chunk.tool_calls.is_empty() {
        let tcs: Vec<Value> = chunk
            .tool_calls
            .iter()
            .enumerate()
            .map(|(idx, tc)| {
                json!({
                    "index": idx,
                    "id": tc.id,
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": tc.arguments,
                    }
                })
            })
            .collect();
        delta_obj.insert("tool_calls".to_string(), Value::Array(tcs));
    }

    let payload = json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "model": model,
        "choices": [{
            "index": 0,
            "delta": Value::Object(delta_obj),
            "finish_reason": chunk.finish_reason,
        }],
        "usage": chunk.usage.as_ref().map(|u| json!({
            "prompt_tokens": u.input_tokens,
            "completion_tokens": u.output_tokens,
            "total_tokens": u.total_tokens,
        }))
    });

    format!("data: {payload}\n\n")
}

/// Standard OpenAI SSE terminal sequence.
pub fn encode_openai_done() -> &'static str {
    "data: [DONE]\n\n"
}

