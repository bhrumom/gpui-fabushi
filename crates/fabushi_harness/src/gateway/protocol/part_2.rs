use super::*;

/// Parse a single SSE line/data payload from Gemini `streamGenerateContent?alt=sse`.
pub fn parse_gemini_sse_data(
    line_or_json: &str,
    call_counter: usize,
) -> Result<Option<GeminiSseDelta>, ProtocolError> {
    let trimmed = line_or_json.trim();
    if trimmed.is_empty()
        || trimmed == "[DONE]"
        || trimmed.starts_with(':')
        || trimmed.starts_with("event:")
        || trimmed.starts_with("id:")
        || trimmed.starts_with("retry:")
    {
        return Ok(None);
    }
    let data = trimmed
        .strip_prefix("data:")
        .map(str::trim)
        .unwrap_or(trimmed);
    if data.is_empty()
        || data == "[DONE]"
        || data.starts_with("event:")
        || data.starts_with(':')
        || data.starts_with("id:")
        || data.starts_with("retry:")
    {
        return Ok(None);
    }
    let val: Value = serde_json::from_str(data)
        .map_err(|e| ProtocolError::InvalidJson(format!("Gemini SSE JSON: {e}")))?;
    let payload = unwrap_gemini_envelope(&val);
    if let Some(msg) = extract_gemini_error(&val).or_else(|| extract_gemini_error(payload)) {
        return Err(ProtocolError::Upstream(msg));
    }
    let (text_delta, thinking_delta, tool_calls, finish_reason) =
        extract_gemini_parts(payload, call_counter);
    let usage = parse_gemini_usage(payload);
    Ok(Some(GeminiSseDelta {
        text_delta,
        thinking_delta,
        tool_calls,
        finish_reason,
        usage,
    }))
}

pub(super) fn extract_text_from_content_value(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    if let Some(arr) = v.as_array() {
        return arr
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.get("input_text").and_then(Value::as_str))
                    .or_else(|| part.as_str())
            })
            .collect::<Vec<_>>()
            .join("");
    }
    String::new()
}

pub(super) fn push_unique_reasoning_part(parts: &mut Vec<String>, candidate: &str) {
    if !candidate.trim().is_empty() && !parts.iter().any(|existing| existing == candidate) {
        parts.push(candidate.to_string());
    }
}

pub(super) fn extract_message_reasoning_parts(msg: &Value) -> Vec<String> {
    let mut parts = Vec::new();
    for key in ["reasoning_content", "reasoning", "thought"] {
        if let Some(s) = msg.get(key).and_then(Value::as_str) {
            push_unique_reasoning_part(&mut parts, s);
        }
    }
    if let Some(arr) = msg.get("content").and_then(Value::as_array) {
        for part in arr {
            let ptype = part.get("type").and_then(Value::as_str).unwrap_or("");
            if matches!(
                ptype,
                "thinking" | "reasoning" | "reasoning_text" | "summary_text"
            ) {
                for key in [
                    "thinking",
                    "text",
                    "reasoning",
                    "reasoning_content",
                    "thought",
                ] {
                    if let Some(s) = part.get(key).and_then(Value::as_str) {
                        push_unique_reasoning_part(&mut parts, s);
                    }
                }
            }
        }
    }
    parts
}

pub(super) fn extract_message_reasoning(msg: &Value) -> Option<String> {
    let parts = extract_message_reasoning_parts(msg);
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Inbound OpenAI `/v1/chat/completions` JSON request -> `UnifiedRequest`.
pub fn inbound_chat_completions_to_unified(body: &Value) -> Result<UnifiedRequest, ProtocolError> {
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ProtocolError::MissingField("model".to_string()))?
        .to_string();

    let mut system_parts = Vec::new();
    let mut messages = Vec::new();
    if let Some(arr) = body.get("messages").and_then(Value::as_array) {
        for msg in arr {
            let role_str = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            let text = extract_text_from_content_value(msg.get("content"));
            match role_str {
                "system" | "developer" => {
                    if !text.is_empty() {
                        system_parts.push(text);
                    }
                }
                "assistant" => {
                    let mut tool_calls = Vec::new();
                    if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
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
                                id: if id.is_empty() {
                                    format!("call_{idx}")
                                } else {
                                    id
                                },
                                name,
                                arguments,
                                thought_signature: None,
                            });
                        }
                    }
                    messages.push(UnifiedMessage {
                        role: UnifiedRole::Assistant,
                        content: text,
                        name: None,
                        tool_call_id: None,
                        tool_calls,
                        reasoning: extract_message_reasoning(msg),
                        images: Vec::new(),
                        audio: Vec::new(),
                    });
                }
                "tool" => {
                    messages.push(UnifiedMessage {
                        role: UnifiedRole::Tool,
                        content: text,
                        name: msg
                            .get("name")
                            .and_then(Value::as_str)
                            .map(ToString::to_string),
                        tool_call_id: msg
                            .get("tool_call_id")
                            .and_then(Value::as_str)
                            .map(ToString::to_string),
                        tool_calls: Vec::new(),
                        reasoning: extract_message_reasoning(msg),
                        images: Vec::new(),
                        audio: Vec::new(),
                    });
                }
                _ => {
                    messages.push(UnifiedMessage {
                        role: UnifiedRole::User,
                        content: text,
                        name: None,
                        tool_call_id: None,
                        tool_calls: Vec::new(),
                        reasoning: extract_message_reasoning(msg),
                        images: extract_images_from_content_value(msg.get("content")),
                        audio: Vec::new(),
                    });
                }
            }
        }
    }

    let tools = body
        .get("tools")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let f = t.get("function").unwrap_or(t);
                    let name = f.get("name").and_then(Value::as_str)?.to_string();
                    Some(UnifiedToolSpec {
                        name,
                        description: f
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        parameters: f.get("parameters").cloned().unwrap_or_else(|| json!({})),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(UnifiedRequest {
        model,
        system_prompt: system_parts.join("\n\n"),
        messages,
        tools,
        temperature: body
            .get("temperature")
            .and_then(Value::as_f64)
            .map(|f| f as f32),
        max_tokens: body
            .get("max_tokens")
            .or_else(|| body.get("max_completion_tokens"))
            .and_then(Value::as_u64)
            .map(|n| n as u32),
        thinking_budget_tokens: None,
        stream: body.get("stream").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Inbound OpenAI `/v1/responses` JSON request -> `UnifiedRequest`.
pub fn inbound_responses_to_unified(body: &Value) -> Result<UnifiedRequest, ProtocolError> {
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ProtocolError::MissingField("model".to_string()))?
        .to_string();

    let system_prompt = body
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let mut messages = Vec::new();
    if let Some(input_str) = body.get("input").and_then(Value::as_str) {
        messages.push(UnifiedMessage {
            role: UnifiedRole::User,
            content: input_str.to_string(),
            name: None,
            tool_call_id: None,
            tool_calls: Vec::new(),
            reasoning: None,
            images: Vec::new(),
            audio: Vec::new(),
        });
    } else if let Some(items) = body.get("input").and_then(Value::as_array) {
        for item in items {
            let itype = item
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("message");
            match itype {
                "function_call" => {
                    messages.push(UnifiedMessage {
                        role: UnifiedRole::Assistant,
                        content: String::new(),
                        name: None,
                        tool_call_id: None,
                        tool_calls: vec![UnifiedToolCall {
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
                        }],
                        reasoning: None,
                        images: Vec::new(),
                        audio: Vec::new(),
                    });
                }
                "function_call_output" => {
                    messages.push(UnifiedMessage {
                        role: UnifiedRole::Tool,
                        content: item
                            .get("output")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        name: None,
                        tool_call_id: item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .map(ToString::to_string),
                        tool_calls: Vec::new(),
                        reasoning: None,
                        images: Vec::new(),
                        audio: Vec::new(),
                    });
                }
                "reasoning" => {
                    let mut parts = Vec::new();

                    if let Some(summary) = item.get("summary") {
                        if let Some(s) = summary.as_str() {
                            push_unique_reasoning_part(&mut parts, s);
                        } else if let Some(arr) = summary.as_array() {
                            for entry in arr {
                                if let Some(s) = entry.as_str() {
                                    push_unique_reasoning_part(&mut parts, s);
                                } else {
                                    for key in ["text", "thinking", "reasoning", "thought"] {
                                        if let Some(s) = entry.get(key).and_then(Value::as_str) {
                                            push_unique_reasoning_part(&mut parts, s);
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Some(content) = item.get("content") {
                        if let Some(s) = content.as_str() {
                            push_unique_reasoning_part(&mut parts, s);
                        } else if let Some(arr) = content.as_array() {
                            for entry in arr {
                                if let Some(s) = entry.as_str() {
                                    push_unique_reasoning_part(&mut parts, s);
                                } else {
                                    for key in [
                                        "text",
                                        "input_text",
                                        "output_text",
                                        "thinking",
                                        "reasoning",
                                        "reasoning_content",
                                        "thought",
                                        "reasoning_text",
                                    ] {
                                        if let Some(s) = entry.get(key).and_then(Value::as_str) {
                                            push_unique_reasoning_part(&mut parts, s);
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Some(s) = item.get("text").and_then(Value::as_str) {
                        push_unique_reasoning_part(&mut parts, s);
                    }

                    for extra in extract_message_reasoning_parts(item) {
                        push_unique_reasoning_part(&mut parts, &extra);
                    }

                    if !parts.is_empty() {
                        messages.push(UnifiedMessage {
                            role: UnifiedRole::Assistant,
                            content: String::new(),
                            name: None,
                            tool_call_id: None,
                            tool_calls: Vec::new(),
                            reasoning: Some(parts.join("\n")),
                            images: Vec::new(),
                            audio: Vec::new(),
                        });
                    }
                }
                _ => {
                    let role = match item.get("role").and_then(Value::as_str).unwrap_or("user") {
                        "developer" | "system" => UnifiedRole::System,
                        "assistant" => UnifiedRole::Assistant,
                        _ => UnifiedRole::User,
                    };
                    messages.push(UnifiedMessage {
                        role,
                        content: extract_text_from_content_value(item.get("content")),
                        name: None,
                        tool_call_id: None,
                        tool_calls: Vec::new(),
                        reasoning: extract_message_reasoning(item),
                        images: extract_images_from_content_value(item.get("content")),
                        audio: Vec::new(),
                    });
                }
            }
        }
    }

    let tools = body
        .get("tools")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let name = t.get("name").and_then(Value::as_str)?.to_string();
                    Some(UnifiedToolSpec {
                        name,
                        description: t
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        parameters: t.get("parameters").cloned().unwrap_or_else(|| json!({})),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(UnifiedRequest {
        model,
        system_prompt,
        messages,
        tools,
        temperature: body
            .get("temperature")
            .and_then(Value::as_f64)
            .map(|f| f as f32),
        max_tokens: body
            .get("max_output_tokens")
            .and_then(Value::as_u64)
            .map(|n| n as u32),
        thinking_budget_tokens: None,
        stream: body.get("stream").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Inbound Anthropic `/v1/messages` JSON request -> `UnifiedRequest`.
pub fn inbound_anthropic_to_unified(body: &Value) -> Result<UnifiedRequest, ProtocolError> {
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ProtocolError::MissingField("model".to_string()))?
        .to_string();

    let system_prompt = extract_text_from_content_value(body.get("system"));
    let mut messages = Vec::new();
    if let Some(arr) = body.get("messages").and_then(Value::as_array) {
        for msg in arr {
            let role_str = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                let mut text_parts = Vec::new();
                let mut tool_calls = Vec::new();
                let mut reasoning_parts = Vec::new();
                let mut image_parts = Vec::new();
                for block in blocks {
                    match block.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            if let Some(t) = block.get("text").and_then(Value::as_str) {
                                text_parts.push(t.to_string());
                            }
                        }
                        "image" => {
                            if let Some(src) = block.get("source") {
                                if let (Some(mime), Some(data)) = (
                                    src.get("media_type").and_then(Value::as_str),
                                    src.get("data").and_then(Value::as_str),
                                ) {
                                    image_parts.push(UnifiedImageAttachment {
                                        mime_type: mime.to_string(),
                                        data_base64: data.to_string(),
                                        filename: None,
                                    });
                                }
                            }
                        }
                        "thinking" | "reasoning" => {
                            for key in [
                                "thinking",
                                "text",
                                "reasoning",
                                "reasoning_content",
                                "thought",
                            ] {
                                if let Some(t) = block.get(key).and_then(Value::as_str) {
                                    push_unique_reasoning_part(&mut reasoning_parts, t);
                                }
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
                        "tool_result" => {
                            messages.push(UnifiedMessage {
                                role: UnifiedRole::Tool,
                                content: extract_text_from_content_value(block.get("content")),
                                name: None,
                                tool_call_id: block
                                    .get("tool_use_id")
                                    .and_then(Value::as_str)
                                    .map(ToString::to_string),
                                tool_calls: Vec::new(),
                                reasoning: None,
                                images: Vec::new(),
                                audio: Vec::new(),
                            });
                        }
                        _ => {}
                    }
                }
                for key in ["reasoning_content", "reasoning", "thought"] {
                    if let Some(s) = msg.get(key).and_then(Value::as_str) {
                        push_unique_reasoning_part(&mut reasoning_parts, s);
                    }
                }
                if !text_parts.is_empty()
                    || !tool_calls.is_empty()
                    || !reasoning_parts.is_empty()
                    || !image_parts.is_empty()
                {
                    messages.push(UnifiedMessage {
                        role: if role_str == "assistant" {
                            UnifiedRole::Assistant
                        } else {
                            UnifiedRole::User
                        },
                        content: text_parts.join("\n"),
                        name: None,
                        tool_call_id: None,
                        tool_calls,
                        reasoning: (!reasoning_parts.is_empty())
                            .then(|| reasoning_parts.join("\n")),
                        images: image_parts,
                        audio: Vec::new(),
                    });
                }
            } else {
                let text = extract_text_from_content_value(msg.get("content"));
                messages.push(UnifiedMessage {
                    role: if role_str == "assistant" {
                        UnifiedRole::Assistant
                    } else {
                        UnifiedRole::User
                    },
                    content: text,
                    name: None,
                    tool_call_id: None,
                    tool_calls: Vec::new(),
                    reasoning: extract_message_reasoning(msg),
                    images: Vec::new(),
                    audio: Vec::new(),
                });
            }
        }
    }

    let tools = body
        .get("tools")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let name = t.get("name").and_then(Value::as_str)?.to_string();
                    Some(UnifiedToolSpec {
                        name,
                        description: t
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        parameters: t
                            .get("input_schema")
                            .or_else(|| t.get("parameters"))
                            .cloned()
                            .unwrap_or_else(|| json!({})),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let thinking_budget_tokens = body
        .get("thinking")
        .and_then(|t| t.get("budget_tokens"))
        .and_then(Value::as_u64)
        .map(|n| n as usize);

    Ok(UnifiedRequest {
        model,
        system_prompt,
        messages,
        tools,
        temperature: body
            .get("temperature")
            .and_then(Value::as_f64)
            .map(|f| f as f32),
        max_tokens: body
            .get("max_tokens")
            .and_then(Value::as_u64)
            .map(|n| n as u32),
        thinking_budget_tokens,
        stream: body.get("stream").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Outbound `UnifiedResponse` -> OpenAI `/v1/chat/completions` JSON.
pub fn unified_to_chat_completions_json(resp: &UnifiedResponse) -> Value {
    let mut msg = json!({
        "role": "assistant",
        "content": resp.content,
    });
    if let Some(ref reason) = resp.reasoning {
        msg["reasoning_content"] = Value::String(reason.clone());
    }
    if !resp.tool_calls.is_empty() {
        let tcs: Vec<Value> = resp
            .tool_calls
            .iter()
            .map(|tc| {
                json!({
                    "id": tc.id,
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": tc.arguments,
                    }
                })
            })
            .collect();
        msg["tool_calls"] = Value::Array(tcs);
    }
    json!({
        "id": format!("chatcmpl-magpie-{}", resp.provider_id),
        "object": "chat.completion",
        "model": resp.model,
        "choices": [{
            "index": 0,
            "message": msg,
            "finish_reason": resp.finish_reason,
        }],
        "usage": {
            "prompt_tokens": resp.usage.input_tokens,
            "completion_tokens": resp.usage.output_tokens,
            "total_tokens": resp.usage.total_tokens,
            "prompt_tokens_details": {
                "cached_tokens": resp.usage.cache_read_tokens,
            }
        }
    })
}

/// Outbound `UnifiedResponse` -> OpenAI `/v1/responses` JSON.
pub fn unified_to_responses_json(resp: &UnifiedResponse) -> Value {
    let mut output = Vec::new();
    if let Some(ref reason) = resp.reasoning {
        output.push(json!({
            "type": "reasoning",
            "summary": [{ "type": "summary_text", "text": reason }],
        }));
    }
    if !resp.content.is_empty() || resp.tool_calls.is_empty() {
        output.push(json!({
            "type": "message",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": resp.content }],
        }));
    }
    for tc in &resp.tool_calls {
        output.push(json!({
            "type": "function_call",
            "call_id": tc.id,
            "name": tc.name,
            "arguments": tc.arguments,
        }));
    }
    json!({
        "id": format!("resp_magpie_{}", resp.provider_id),
        "object": "response",
        "status": "completed",
        "model": resp.model,
        "output_text": resp.content,
        "output": output,
        "usage": {
            "input_tokens": resp.usage.input_tokens,
            "output_tokens": resp.usage.output_tokens,
            "total_tokens": resp.usage.total_tokens,
            "input_tokens_details": {
                "cached_tokens": resp.usage.cache_read_tokens,
            }
        }
    })
}
