use super::*;

/// Outbound `UnifiedResponse` -> Anthropic `/v1/messages` JSON.
pub fn unified_to_anthropic_json(resp: &UnifiedResponse) -> Value {
    let mut blocks = Vec::new();
    if let Some(ref reason) = resp.reasoning {
        blocks.push(json!({
            "type": "thinking",
            "thinking": reason,
        }));
    }
    if !resp.content.is_empty() || resp.tool_calls.is_empty() {
        blocks.push(json!({
            "type": "text",
            "text": resp.content,
        }));
    }
    for tc in &resp.tool_calls {
        let input_val: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
        blocks.push(json!({
            "type": "tool_use",
            "id": tc.id,
            "name": tc.name,
            "input": input_val,
        }));
    }
    json!({
        "id": format!("msg_magpie_{}", resp.provider_id),
        "type": "message",
        "role": "assistant",
        "model": resp.model,
        "content": blocks,
        "stop_reason": if resp.tool_calls.is_empty() { "end_turn" } else { "tool_use" },
        "usage": {
            "input_tokens": resp.usage.input_tokens,
            "output_tokens": resp.usage.output_tokens,
            "cache_read_input_tokens": resp.usage.cache_read_tokens,
        }
    })
}

/// Unified streaming SSE chunk exchanged across providers and clients.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UnifiedStreamChunk {
    pub text_delta: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_delta: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<UnifiedToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UnifiedUsage>,
}

/// Extracts inline base64 images from OpenAI Chat / Responses `content` arrays (`image_url` / `input_image`).
pub(super) fn extract_images_from_content_value(
    content: Option<&Value>,
) -> Vec<UnifiedImageAttachment> {
    let mut out = Vec::new();
    let Some(arr) = content.and_then(Value::as_array) else {
        return out;
    };
    for part in arr {
        let ptype = part.get("type").and_then(Value::as_str).unwrap_or("");
        let data_url = match ptype {
            "image_url" => part
                .get("image_url")
                .and_then(|v| v.as_str().or_else(|| v.get("url").and_then(Value::as_str))),
            "input_image" => part.get("image_url").and_then(Value::as_str),
            _ => None,
        };
        if let Some(url) = data_url {
            if let Some(rest) = url.strip_prefix("data:") {
                if let Some((meta, b64)) = rest.split_once(",") {
                    let mime = meta.split(';').next().unwrap_or("image/png").trim();
                    if !b64.trim().is_empty() {
                        out.push(UnifiedImageAttachment {
                            mime_type: if mime.is_empty() {
                                "image/png".to_string()
                            } else {
                                mime.to_string()
                            },
                            data_base64: b64.trim().to_string(),
                            filename: None,
                        });
                    }
                }
            }
        }
    }
    out
}

pub(super) fn build_interrupted_unified_tool_result(tool_name: &str) -> String {
    let name = if tool_name.trim().is_empty() {
        "tool"
    } else {
        tool_name.trim()
    };
    json!({
        "ok": false,
        "aborted": true,
        "action_executed": false,
        "tool": name,
        "error": "Tool execution was interrupted before producing output in a previous turn."
    })
    .to_string()
}

/// Ensures every assistant `tool_call` in `messages` has a unique non-empty ID and is immediately
/// followed by a matching `UnifiedRole::Tool` response (relocating late responses or synthesizing
/// a deterministic interrupted output), and drops orphaned/duplicate `UnifiedRole::Tool` messages.
pub fn sanitize_unified_messages(messages: &[UnifiedMessage]) -> Vec<UnifiedMessage> {
    struct PendingSlot {
        orig_id: String,
        effective_id: String,
        tool_name: String,
        matched_idx: Option<usize>,
        matched_contiguous: bool,
    }

    let mut out = Vec::with_capacity(messages.len());
    let mut consumed_tool_indices = std::collections::HashSet::<usize>::new();
    let mut used_call_ids = std::collections::HashSet::<String>::new();

    for idx in 0..messages.len() {
        if consumed_tool_indices.contains(&idx) {
            continue;
        }
        let msg = &messages[idx];
        match msg.role {
            UnifiedRole::System | UnifiedRole::User => out.push(msg.clone()),
            UnifiedRole::Tool => {
                // Drop orphan tool output with no matching preceding assistant tool call.
            }
            UnifiedRole::Assistant if msg.tool_calls.is_empty() => out.push(msg.clone()),
            UnifiedRole::Assistant => {
                let mut asst = msg.clone();
                let mut slots = Vec::with_capacity(asst.tool_calls.len());

                for (tc_idx, tc) in asst.tool_calls.iter_mut().enumerate() {
                    let orig_id = tc.id.trim().to_string();
                    let effective_id = if orig_id.is_empty() {
                        let base = format!("call_{tc_idx}");
                        if !used_call_ids.contains(&base) {
                            base
                        } else {
                            let mut cand = format!("call_{idx}_{tc_idx}");
                            let mut suffix = 1usize;
                            while used_call_ids.contains(&cand) {
                                cand = format!("call_{idx}_{tc_idx}_{suffix}");
                                suffix += 1;
                            }
                            cand
                        }
                    } else if used_call_ids.contains(&orig_id) {
                        let mut cand = format!("{orig_id}_r{idx}_{tc_idx}");
                        let mut suffix = 1usize;
                        while used_call_ids.contains(&cand) {
                            cand = format!("{orig_id}_r{idx}_{tc_idx}_{suffix}");
                            suffix += 1;
                        }
                        cand
                    } else {
                        orig_id.clone()
                    };
                    tc.id = effective_id.clone();
                    used_call_ids.insert(effective_id.clone());
                    slots.push(PendingSlot {
                        orig_id,
                        effective_id,
                        tool_name: tc.name.clone(),
                        matched_idx: None,
                        matched_contiguous: false,
                    });
                }

                out.push(asst);

                let mut contiguous_order: Vec<(usize, usize)> = Vec::new();
                let mut j = idx + 1;
                while j < messages.len() && messages[j].role == UnifiedRole::Tool {
                    if !consumed_tool_indices.contains(&j) {
                        let tid = messages[j]
                            .tool_call_id
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or("");
                        let tname = messages[j].name.as_deref().map(str::trim).unwrap_or("");
                        let matched_slot = if !tid.is_empty() {
                            slots.iter().position(|s| {
                                s.matched_idx.is_none()
                                    && (s.orig_id == tid
                                        || (s.orig_id.is_empty() && s.effective_id == tid))
                            })
                        } else {
                            slots
                                .iter()
                                .position(|s| {
                                    s.matched_idx.is_none()
                                        && !tname.is_empty()
                                        && s.tool_name == tname
                                })
                                .or_else(|| {
                                    slots.iter().position(|s| {
                                        s.matched_idx.is_none() && s.orig_id.is_empty()
                                    })
                                })
                                .or_else(|| slots.iter().position(|s| s.matched_idx.is_none()))
                        };
                        consumed_tool_indices.insert(j);
                        if let Some(slot_idx) = matched_slot {
                            slots[slot_idx].matched_idx = Some(j);
                            slots[slot_idx].matched_contiguous = true;
                            contiguous_order.push((slot_idx, j));
                        }
                    }
                    j += 1;
                }

                if slots.iter().any(|s| s.matched_idx.is_none()) {
                    let mut shadowed_ids = std::collections::HashSet::<String>::new();
                    for k in j..messages.len() {
                        if consumed_tool_indices.contains(&k) {
                            continue;
                        }
                        match messages[k].role {
                            UnifiedRole::Assistant => {
                                for later_tc in &messages[k].tool_calls {
                                    let lid = later_tc.id.trim();
                                    if !lid.is_empty() {
                                        shadowed_ids.insert(lid.to_string());
                                    }
                                }
                            }
                            UnifiedRole::Tool => {
                                let tid = messages[k]
                                    .tool_call_id
                                    .as_deref()
                                    .map(str::trim)
                                    .unwrap_or("");
                                if !tid.is_empty() && !shadowed_ids.contains(tid) {
                                    if let Some(slot_idx) = slots
                                        .iter()
                                        .position(|s| s.matched_idx.is_none() && s.orig_id == tid)
                                    {
                                        slots[slot_idx].matched_idx = Some(k);
                                        consumed_tool_indices.insert(k);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }

                for (slot_idx, msg_idx) in contiguous_order {
                    let mut tool_msg = messages[msg_idx].clone();
                    tool_msg.tool_call_id = Some(slots[slot_idx].effective_id.clone());
                    if tool_msg
                        .name
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("")
                        .is_empty()
                        && !slots[slot_idx].tool_name.is_empty()
                    {
                        tool_msg.name = Some(slots[slot_idx].tool_name.clone());
                    }
                    out.push(tool_msg);
                }

                for slot in slots {
                    if slot.matched_contiguous {
                        continue;
                    }
                    if let Some(msg_idx) = slot.matched_idx {
                        let mut tool_msg = messages[msg_idx].clone();
                        tool_msg.tool_call_id = Some(slot.effective_id);
                        if tool_msg
                            .name
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or("")
                            .is_empty()
                            && !slot.tool_name.is_empty()
                        {
                            tool_msg.name = Some(slot.tool_name);
                        }
                        out.push(tool_msg);
                    } else {
                        out.push(UnifiedMessage {
                            role: UnifiedRole::Tool,
                            content: build_interrupted_unified_tool_result(&slot.tool_name),
                            name: (!slot.tool_name.is_empty()).then_some(slot.tool_name),
                            tool_call_id: Some(slot.effective_id),
                            tool_calls: Vec::new(),
                            reasoning: None,
                            images: Vec::new(),
                            audio: Vec::new(),
                        });
                    }
                }
            }
        }
    }

    out
}

pub(crate) fn audio_input_format_from_mime(mime_type: &str) -> &'static str {
    match mime_type.trim().to_ascii_lowercase().as_str() {
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/ogg" | "audio/opus" => "ogg",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/webm" => "webm",
        _ => "wav",
    }
}

/// Outbound `UnifiedRequest` -> OpenAI `/v1/chat/completions` request JSON.
pub fn unified_to_chat_completions_request_json(req: &UnifiedRequest) -> Value {
    let sanitized_messages = sanitize_unified_messages(&req.messages);
    let mut messages = Vec::new();
    if !req.system_prompt.trim().is_empty() {
        messages.push(json!({
            "role": "system",
            "content": req.system_prompt.trim(),
        }));
    }
    for msg in &sanitized_messages {
        let role_str = match msg.role {
            UnifiedRole::System => "system",
            UnifiedRole::User => "user",
            UnifiedRole::Assistant => "assistant",
            UnifiedRole::Tool => "tool",
        };
        let content_val =
            if msg.role == UnifiedRole::User && (!msg.images.is_empty() || !msg.audio.is_empty()) {
                let mut parts = Vec::new();
                if !msg.content.is_empty() {
                    parts.push(json!({ "type": "text", "text": msg.content }));
                }
                for img in &msg.images {
                    parts.push(json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:{};base64,{}", img.mime_type, img.data_base64)
                        }
                    }));
                }
                for aud in &msg.audio {
                    parts.push(json!({
                        "type": "input_audio",
                        "input_audio": {
                            "data": aud.data_base64,
                            "format": audio_input_format_from_mime(&aud.mime_type),
                        }
                    }));
                }
                Value::Array(parts)
            } else {
                Value::String(msg.content.clone())
            };
        let mut obj = json!({
            "role": role_str,
            "content": content_val,
        });
        if let Some(ref name) = msg.name {
            obj["name"] = Value::String(name.clone());
        }
        if let Some(ref tid) = msg.tool_call_id {
            obj["tool_call_id"] = Value::String(tid.clone());
        }
        if !msg.tool_calls.is_empty() {
            let tcs: Vec<Value> = msg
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
            obj["tool_calls"] = Value::Array(tcs);
        }
        messages.push(obj);
    }

    let mut body = json!({
        "model": req.model,
        "messages": messages,
        "stream": req.stream,
    });
    if let Some(temp) = req.temperature {
        body["temperature"] = json!(temp);
    }
    if let Some(max_tok) = req.max_tokens {
        body["max_tokens"] = json!(max_tok);
    }
    if !req.tools.is_empty() {
        let tools_val: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        body["tools"] = Value::Array(tools_val);
    }
    body
}

/// Outbound `UnifiedRequest` -> OpenAI `/v1/responses` request JSON.
pub fn unified_to_responses_request_json(req: &UnifiedRequest) -> Value {
    let sanitized_messages = sanitize_unified_messages(&req.messages);
    let mut input = Vec::new();
    for msg in &sanitized_messages {
        match msg.role {
            UnifiedRole::Tool => {
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": msg.tool_call_id.clone().unwrap_or_default(),
                    "output": msg.content,
                }));
            }
            UnifiedRole::Assistant if !msg.tool_calls.is_empty() => {
                if !msg.content.is_empty() {
                    input.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": msg.content,
                    }));
                }
                for tc in &msg.tool_calls {
                    input.push(json!({
                        "type": "function_call",
                        "call_id": tc.id,
                        "name": tc.name,
                        "arguments": tc.arguments,
                    }));
                }
            }
            UnifiedRole::Assistant => {
                input.push(json!({
                    "type": "message",
                    "role": "assistant",
                    "content": msg.content,
                }));
            }
            UnifiedRole::System => {
                input.push(json!({
                    "type": "message",
                    "role": "developer",
                    "content": msg.content,
                }));
            }
            UnifiedRole::User => {
                let content_val = if !msg.images.is_empty() {
                    let mut parts = Vec::new();
                    if !msg.content.is_empty() {
                        parts.push(json!({ "type": "input_text", "text": msg.content }));
                    }
                    for img in &msg.images {
                        parts.push(json!({
                            "type": "input_image",
                            "image_url": format!("data:{};base64,{}", img.mime_type, img.data_base64),
                        }));
                    }
                    Value::Array(parts)
                } else {
                    Value::String(msg.content.clone())
                };
                input.push(json!({
                    "type": "message",
                    "role": "user",
                    "content": content_val,
                }));
            }
        }
    }

    let mut body = json!({
        "model": req.model,
        "input": input,
        "stream": req.stream,
    });
    if !req.system_prompt.is_empty() {
        body["instructions"] = json!(req.system_prompt);
    }
    if let Some(temp) = req.temperature {
        body["temperature"] = json!(temp);
    }
    if let Some(max_tok) = req.max_tokens {
        body["max_output_tokens"] = json!(max_tok);
    }
    if !req.tools.is_empty() {
        let tools_val: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                })
            })
            .collect();
        body["tools"] = Value::Array(tools_val);
    }
    body
}

/// Outbound `UnifiedRequest` -> Anthropic `/v1/messages` request JSON.
pub fn unified_to_anthropic_request_json(req: &UnifiedRequest) -> Value {
    let sanitized_messages = sanitize_unified_messages(&req.messages);
    let mut messages: Vec<Value> = Vec::new();
    for msg in &sanitized_messages {
        match msg.role {
            UnifiedRole::System => {}
            UnifiedRole::Tool => {
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": msg.tool_call_id.clone().unwrap_or_default(),
                    "content": msg.content,
                });
                let should_merge = messages
                    .last()
                    .and_then(|last| last.get("role"))
                    .and_then(Value::as_str)
                    == Some("user");
                if should_merge {
                    if let Some(arr) = messages
                        .last_mut()
                        .and_then(|last| last.get_mut("content"))
                        .and_then(Value::as_array_mut)
                    {
                        arr.push(block);
                        continue;
                    }
                }
                messages.push(json!({
                    "role": "user",
                    "content": [block]
                }));
            }
            UnifiedRole::Assistant => {
                let mut blocks = Vec::new();
                if !msg.content.is_empty() {
                    blocks.push(json!({
                        "type": "text",
                        "text": msg.content,
                    }));
                }
                for tc in &msg.tool_calls {
                    let input_val: Value =
                        serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": tc.id,
                        "name": tc.name,
                        "input": input_val,
                    }));
                }
                if blocks.is_empty() {
                    blocks.push(json!({
                        "type": "text",
                        "text": "",
                    }));
                }
                messages.push(json!({
                    "role": "assistant",
                    "content": blocks,
                }));
            }
            UnifiedRole::User => {
                let mut blocks = Vec::new();
                for img in &msg.images {
                    blocks.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": img.mime_type,
                            "data": img.data_base64,
                        }
                    }));
                }
                if !msg.content.is_empty() || blocks.is_empty() {
                    blocks.push(json!({
                        "type": "text",
                        "text": msg.content,
                    }));
                }
                let should_merge = messages
                    .last()
                    .and_then(|last| last.get("role"))
                    .and_then(Value::as_str)
                    == Some("user");
                if should_merge {
                    if let Some(arr) = messages
                        .last_mut()
                        .and_then(|last| last.get_mut("content"))
                        .and_then(Value::as_array_mut)
                    {
                        arr.extend(blocks);
                        continue;
                    }
                }
                messages.push(json!({
                    "role": "user",
                    "content": blocks,
                }));
            }
        }
    }

    let max_tokens = req.max_tokens.unwrap_or(4096);
    let mut body = json!({
        "model": req.model,
        "messages": messages,
        "max_tokens": max_tokens,
        "stream": req.stream,
    });
    if !req.system_prompt.is_empty() {
        body["system"] = json!(req.system_prompt);
    }
    if let Some(temp) = req.temperature {
        body["temperature"] = json!(temp);
    }
    if !req.tools.is_empty() {
        let tools_val: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();
        body["tools"] = Value::Array(tools_val);
    }
    if let Some(budget) = req.thinking_budget_tokens {
        if budget > 0 {
            body["thinking"] = json!({
                "type": "enabled",
                "budget_tokens": budget,
            });
        }
    }
    body
}

#[cfg(test)]
mod audio_protocol_tests {
    use super::*;
    use crate::gateway::protocol::{
        UnifiedAudioAttachment, UnifiedMessage, UnifiedRequest, UnifiedRole,
        build_gemini_generate_content_payload,
    };

    #[test]
    fn multimodal_audio_serializes_for_gemini_and_chat_completions() {
        let msg = UnifiedMessage {
            role: UnifiedRole::User,
            content: "Transcribe this voice note".to_string(),
            name: None,
            tool_call_id: None,
            tool_calls: Vec::new(),
            reasoning: None,
            images: Vec::new(),
            audio: vec![UnifiedAudioAttachment {
                mime_type: "audio/wav".to_string(),
                data_base64: "UklGRg==".to_string(),
                filename: Some("voice.wav".to_string()),
            }],
        };
        let req = UnifiedRequest {
            model: "gemini-2.5-flash".to_string(),
            system_prompt: String::new(),
            messages: vec![msg],
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
            thinking_budget_tokens: None,
            stream: false,
        };

        let gemini_payload = build_gemini_generate_content_payload(&req);
        let parts = gemini_payload["contents"][0]["parts"]
            .as_array()
            .expect("gemini parts array");
        assert!(
            parts.iter().any(|p| {
                p["inlineData"]["mimeType"] == "audio/wav"
                    && p["inlineData"]["data"] == "UklGRg=="
            }),
            "Gemini payload must include inlineData audio part: {gemini_payload}"
        );
        assert!(
            parts
                .iter()
                .any(|p| p["text"] == "Transcribe this voice note"),
            "Gemini payload must retain text prompt alongside audio"
        );

        let openai_payload = unified_to_chat_completions_request_json(&req);
        let content = openai_payload["messages"][0]["content"]
            .as_array()
            .expect("openai content array");
        assert!(
            content.iter().any(|p| {
                p["type"] == "input_audio"
                    && p["input_audio"]["data"] == "UklGRg=="
                    && p["input_audio"]["format"] == "wav"
            }),
            "ChatCompletions payload must include input_audio part: {openai_payload}"
        );
        assert_eq!(audio_input_format_from_mime("audio/mpeg"), "mp3");
        assert_eq!(audio_input_format_from_mime("audio/ogg"), "ogg");
        assert_eq!(audio_input_format_from_mime("audio/wav"), "wav");
    }
}

