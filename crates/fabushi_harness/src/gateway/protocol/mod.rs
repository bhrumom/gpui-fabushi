use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

/// Canonical message role used across Rosetta wire adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnifiedRole {
    System,
    User,
    Assistant,
    Tool,
}

/// Canonical tool schema definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnifiedToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Canonical model-emitted function/tool invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnifiedToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
}

/// Inline base64 image attachment carried inside a `UnifiedMessage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnifiedImageAttachment {
    pub mime_type: String,
    pub data_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
}

/// Inline base64 audio attachment carried inside a `UnifiedMessage` for multimodal audio models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnifiedAudioAttachment {
    pub mime_type: String,
    pub data_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
}

/// Canonical chat message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnifiedMessage {
    pub role: UnifiedRole,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<UnifiedToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<UnifiedImageAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<UnifiedAudioAttachment>,
}

/// Canonical token usage summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnifiedUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub total_tokens: u64,
}

/// Canonical inbound/outbound request IR for Rosetta protocol conversion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnifiedRequest {
    pub model: String,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default)]
    pub messages: Vec<UnifiedMessage>,
    #[serde(default)]
    pub tools: Vec<UnifiedToolSpec>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub thinking_budget_tokens: Option<usize>,
    #[serde(default)]
    pub stream: bool,
}

/// Canonical parsed response from any upstream wire protocol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnifiedResponse {
    pub provider_id: String,
    pub model: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<UnifiedToolCall>,
    pub finish_reason: String,
    pub usage: UnifiedUsage,
}

/// Incremental SSE event extracted from a Gemini `streamGenerateContent?alt=sse` payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GeminiSseDelta {
    pub text_delta: String,
    pub thinking_delta: String,
    pub tool_calls: Vec<UnifiedToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UnifiedUsage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProtocolError {
    #[error("Invalid protocol payload JSON: {0}")]
    InvalidJson(String),
    #[error("Upstream protocol error: {0}")]
    Upstream(String),
    #[error("Missing required field: {0}")]
    MissingField(String),
}

/// Normalize an Anthropic Messages base URL into `{base}/v1/messages` or `{base}/messages`.
pub fn resolve_anthropic_messages_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/v1/messages") || trimmed.ends_with("/messages") {
        return trimmed.to_string();
    }
    if trimmed.ends_with("/v1") {
        return format!("{trimmed}/messages");
    }
    format!("{trimmed}/v1/messages")
}

/// Returns `true` when `base_url` targets Google Cloud Code Assist's internal endpoint
/// (`cloudcode-pa.googleapis.com` or a `/v1internal` base path), which expects
/// `{base}:(stream)GenerateContent` with a `{model, request}` envelope instead of
/// `{base}/models/{model}:(stream)GenerateContent`.
pub fn is_cloudcode_pa_url(base_url: &str) -> bool {
    let lower = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    lower.contains("cloudcode-pa.googleapis.com")
        || lower.ends_with("/v1internal")
        || lower.contains("/v1internal:")
}

/// Normalize a Gemini API base URL and resolve `{base}/models/{model}:(stream)generateContent`
/// (or `{base}:(stream)GenerateContent` for Cloud Code Assist `/v1internal` endpoints).
pub fn resolve_gemini_endpoint_url(base_url: &str, model: &str, stream: bool) -> String {
    let mut base = base_url.trim().trim_end_matches('/').to_string();
    if !base.is_empty() && !base.contains("://") {
        base = format!("https://{base}");
    }
    if let Some(stripped) = base.strip_suffix("/openai") {
        base = stripped.trim_end_matches('/').to_string();
    }
    if let Some(idx) = base.find("/models") {
        base = base[..idx].trim_end_matches('/').to_string();
    }
    if is_cloudcode_pa_url(&base) {
        if let Some(colon_idx) = base.rfind(':') {
            let after_scheme = base.find("://").map(|i| i + 3).unwrap_or(0);
            if colon_idx > after_scheme && base[colon_idx..].contains("GenerateContent") {
                base = base[..colon_idx].to_string();
            }
        }
        if !base.to_ascii_lowercase().contains("/v1internal") {
            base.push_str("/v1internal");
        }
        return if stream {
            format!("{base}:streamGenerateContent?alt=sse")
        } else {
            format!("{base}:generateContent")
        };
    }
    // If bare host with empty path (e.g. https://generativelanguage.googleapis.com or bare proxy host), add /v1beta.
    if let Some(scheme_idx) = base.find("://") {
        let after_scheme = &base[scheme_idx + 3..];
        if !after_scheme.contains('/') {
            base.push_str("/v1beta");
        }
    }
    let clean_model = model.trim().strip_prefix("models/").unwrap_or(model.trim());
    if stream {
        format!("{base}/models/{clean_model}:streamGenerateContent?alt=sse")
    } else {
        format!("{base}/models/{clean_model}:generateContent")
    }
}

/// Recursively normalizes a JSON Schema object into Google Gemini / Vertex AI OpenAPI 3.0 Proto
/// `Schema` format:
/// - Converts JSON Schema union `"type": ["string", "null"]` or `["string", "integer"]` into a
///   single scalar `"type"` string (setting `"nullable": true` when `"null"` was present).
/// - Strips unsupported meta-keywords (`$schema`, `additionalProperties`, `default`, `title`,
///   `examples`, `$defs`, `definitions`) that cause Vertex AI HTTP 400 `INVALID_ARGUMENT`.
pub fn sanitize_schema_for_gemini(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            let mut inferred_nullable = false;

            for (k, v) in map {
                match k.as_str() {
                    "$schema"
                    | "additionalProperties"
                    | "default"
                    | "title"
                    | "examples"
                    | "$defs"
                    | "definitions"
                    | "$id"
                    | "const" => continue,
                    "type" => match v {
                        Value::Array(arr) => {
                            let mut chosen: Option<&str> = None;
                            for item in arr {
                                if let Some(s) = item.as_str() {
                                    if s.eq_ignore_ascii_case("null") {
                                        inferred_nullable = true;
                                    } else if chosen.is_none() {
                                        chosen = Some(s);
                                    }
                                }
                            }
                            out.insert(
                                "type".to_string(),
                                Value::String(chosen.unwrap_or("string").to_string()),
                            );
                        }
                        Value::String(s) => {
                            if s.eq_ignore_ascii_case("null") {
                                inferred_nullable = true;
                                out.insert("type".to_string(), Value::String("string".to_string()));
                            } else {
                                out.insert("type".to_string(), Value::String(s.clone()));
                            }
                        }
                        _ => {}
                    },
                    "properties" => {
                        if let Value::Object(props) = v {
                            let mut clean_props = serde_json::Map::new();
                            for (pk, pv) in props {
                                clean_props.insert(pk.clone(), sanitize_schema_for_gemini(pv));
                            }
                            out.insert("properties".to_string(), Value::Object(clean_props));
                        }
                    }
                    "items" => {
                        out.insert("items".to_string(), sanitize_schema_for_gemini(v));
                    }
                    "anyOf" | "oneOf" | "allOf" => {
                        if let Value::Array(arr) = v {
                            let clean_arr: Vec<Value> =
                                arr.iter().map(sanitize_schema_for_gemini).collect();
                            out.insert(k.clone(), Value::Array(clean_arr));
                        }
                    }
                    _ => {
                        out.insert(k.clone(), v.clone());
                    }
                }
            }

            if inferred_nullable && !out.contains_key("nullable") {
                out.insert("nullable".to_string(), Value::Bool(true));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_schema_for_gemini).collect()),
        other => other.clone(),
    }
}

/// Build a native Google Gemini `generateContent` JSON request body from a `UnifiedRequest`.
pub fn build_gemini_generate_content_payload(req: &UnifiedRequest) -> Value {
    let mut system_parts = Vec::new();
    if !req.system_prompt.trim().is_empty() {
        system_parts.push(json!({ "text": req.system_prompt.trim() }));
    }

    let mut contents: Vec<Value> = Vec::new();
    let mut pending_call_names: Vec<String> = Vec::new();
    let mut last_turn_is_tool_response = false;

    let flush_missing_tool_responses =
        |contents: &mut Vec<Value>, pending: &mut Vec<String>, in_tool_turn: &mut bool| {
            if pending.is_empty() {
                *in_tool_turn = false;
                return;
            }
            let missing_parts: Vec<Value> = pending
            .drain(..)
            .map(|missing_name| {
                json!({
                    "functionResponse": {
                        "name": if missing_name.trim().is_empty() { "tool_result".to_string() } else { missing_name },
                        "response": { "error": "Tool execution interrupted or unavailable in prior turn" },
                    }
                })
            })
            .collect();
            if *in_tool_turn {
                if let Some(parts) = contents
                    .last_mut()
                    .and_then(|turn| turn.get_mut("parts"))
                    .and_then(Value::as_array_mut)
                {
                    parts.extend(missing_parts);
                    *in_tool_turn = false;
                    return;
                }
            }
            contents.push(json!({
                "role": "user",
                "parts": missing_parts,
            }));
            *in_tool_turn = false;
        };

    for msg in &req.messages {
        match msg.role {
            UnifiedRole::System => {
                if !msg.content.trim().is_empty() {
                    system_parts.push(json!({ "text": msg.content.trim() }));
                }
            }
            UnifiedRole::User => {
                flush_missing_tool_responses(
                    &mut contents,
                    &mut pending_call_names,
                    &mut last_turn_is_tool_response,
                );
                last_turn_is_tool_response = false;
                let mut parts = Vec::new();
                if !msg.content.is_empty() || (msg.images.is_empty() && msg.audio.is_empty()) {
                    parts.push(json!({ "text": msg.content }));
                }
                for img in &msg.images {
                    parts.push(json!({
                        "inlineData": {
                            "mimeType": img.mime_type,
                            "data": img.data_base64,
                        }
                    }));
                }
                for aud in &msg.audio {
                    parts.push(json!({
                        "inlineData": {
                            "mimeType": aud.mime_type,
                            "data": aud.data_base64,
                        }
                    }));
                }
                contents.push(json!({
                    "role": "user",
                    "parts": parts,
                }));
            }
            UnifiedRole::Assistant => {
                flush_missing_tool_responses(
                    &mut contents,
                    &mut pending_call_names,
                    &mut last_turn_is_tool_response,
                );
                let mut parts = Vec::new();
                if !msg.content.is_empty() {
                    parts.push(json!({ "text": msg.content }));
                }
                let any_has_sig = msg.tool_calls.iter().any(|c| {
                    c.thought_signature
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
                });
                for (idx, tc) in msg.tool_calls.iter().enumerate() {
                    let args_val: Value =
                        serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
                    let mut part = json!({
                        "functionCall": {
                            "name": tc.name,
                            "args": args_val,
                        }
                    });
                    if let Some(sig) = tc
                        .thought_signature
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        part["thoughtSignature"] = Value::String(sig.to_string());
                    } else if !any_has_sig && idx == 0 {
                        // Official Vertex AI bypass sentinel for legacy history / cross-model fallback
                        // when prior turns were persisted without a model thought signature.
                        part["thoughtSignature"] =
                            Value::String("skip_thought_signature_validator".to_string());
                    }
                    parts.push(part);
                }
                if !parts.is_empty() {
                    contents.push(json!({
                        "role": "model",
                        "parts": parts,
                    }));
                    pending_call_names = msg.tool_calls.iter().map(|tc| tc.name.clone()).collect();
                    last_turn_is_tool_response = false;
                }
            }
            UnifiedRole::Tool => {
                if pending_call_names.is_empty() && !last_turn_is_tool_response {
                    continue;
                }
                let explicit_name = msg.name.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let matched_idx = explicit_name
                    .and_then(|en| pending_call_names.iter().position(|p| p == en))
                    .or_else(|| (!pending_call_names.is_empty()).then_some(0));
                let fn_name = if let Some(idx) = matched_idx {
                    let removed = pending_call_names.remove(idx);
                    explicit_name.map(ToString::to_string).unwrap_or_else(|| {
                        if removed.trim().is_empty() {
                            "tool_result".to_string()
                        } else {
                            removed
                        }
                    })
                } else {
                    explicit_name.unwrap_or("tool_result").to_string()
                };
                let response_val: Value = serde_json::from_str(&msg.content)
                    .unwrap_or_else(|_| json!({ "result": msg.content }));
                let response_obj = if response_val.is_object() {
                    response_val
                } else {
                    json!({ "result": response_val })
                };
                let part = json!({
                    "functionResponse": {
                        "name": fn_name,
                        "response": response_obj,
                    }
                });
                if last_turn_is_tool_response {
                    if let Some(parts) = contents
                        .last_mut()
                        .and_then(|turn| turn.get_mut("parts"))
                        .and_then(Value::as_array_mut)
                    {
                        parts.push(part);
                        continue;
                    }
                }
                contents.push(json!({
                    "role": "user",
                    "parts": [part],
                }));
                last_turn_is_tool_response = true;
            }
        }
    }
    flush_missing_tool_responses(
        &mut contents,
        &mut pending_call_names,
        &mut last_turn_is_tool_response,
    );

    let mut payload = json!({
        "contents": contents,
    });

    if !system_parts.is_empty() {
        payload["systemInstruction"] = json!({ "parts": system_parts });
    }

    if !req.tools.is_empty() {
        let decls: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": sanitize_schema_for_gemini(&t.parameters),
                })
            })
            .collect();
        payload["tools"] = json!([{ "functionDeclarations": decls }]);
    }

    let mut gen_cfg = serde_json::Map::new();
    if let Some(temp) = req.temperature {
        gen_cfg.insert("temperature".to_string(), json!(temp));
    }
    if let Some(max_tok) = req.max_tokens {
        gen_cfg.insert("maxOutputTokens".to_string(), json!(max_tok));
    }
    if let Some(budget) = req.thinking_budget_tokens {
        if budget > 0 {
            let thinking_cfg = if gemini_model_uses_thinking_level(&req.model) {
                json!({
                    "thinkingLevel": thinking_budget_to_gemini_level(budget),
                    "includeThoughts": true,
                })
            } else {
                json!({
                    "thinkingBudget": budget,
                    "includeThoughts": true,
                })
            };
            gen_cfg.insert("thinkingConfig".to_string(), thinking_cfg);
        }
    }
    if !gen_cfg.is_empty() {
        payload["generationConfig"] = Value::Object(gen_cfg);
    }

    payload
}

fn extract_gemini_error(val: &Value) -> Option<String> {
    let err = val.get("error").filter(|e| !e.is_null())?;
    err.get("message")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| err.as_str().map(ToString::to_string))
        .or_else(|| Some(err.to_string()))
}

fn parse_gemini_usage(val: &Value) -> Option<UnifiedUsage> {
    let u = val
        .get("usageMetadata")
        .or_else(|| val.get("usage_metadata"))?;
    let input_tokens = u
        .get("promptTokenCount")
        .or_else(|| u.get("prompt_token_count"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = u
        .get("candidatesTokenCount")
        .or_else(|| u.get("candidates_token_count"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read_tokens = u
        .get("cachedContentTokenCount")
        .or_else(|| u.get("cached_content_token_count"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_tokens = u
        .get("totalTokenCount")
        .or_else(|| u.get("total_token_count"))
        .and_then(Value::as_u64)
        .unwrap_or(input_tokens.saturating_add(output_tokens));
    Some(UnifiedUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        total_tokens,
    })
}

fn extract_gemini_parts(
    val: &Value,
    call_counter: usize,
) -> (String, String, Vec<UnifiedToolCall>, Option<String>) {
    let mut text = String::new();
    let mut thinking = String::new();
    let mut tool_calls = Vec::new();

    let candidate = val
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first());
    let finish_reason = candidate
        .and_then(|c| c.get("finishReason").or_else(|| c.get("finish_reason")))
        .and_then(Value::as_str)
        .map(|s| match s {
            "STOP" => "stop".to_string(),
            "MAX_TOKENS" => "length".to_string(),
            "SAFETY" | "RECITATION" => "content_filter".to_string(),
            other => other.to_ascii_lowercase(),
        });

    if let Some(parts) = candidate
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        for (idx, part) in parts.iter().enumerate() {
            let is_thought = part
                .get("thought")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(t) = part.get("text").and_then(Value::as_str) {
                if is_thought {
                    thinking.push_str(t);
                } else {
                    text.push_str(t);
                }
            }
            if let Some(fc) = part
                .get("functionCall")
                .or_else(|| part.get("function_call"))
            {
                let name = fc
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let args = fc
                    .get("args")
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "{}".to_string());
                let id = fc
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("call_gemini_{}", call_counter + idx + 1));
                let thought_signature = part
                    .get("thoughtSignature")
                    .or_else(|| part.get("thought_signature"))
                    .or_else(|| fc.get("thoughtSignature"))
                    .or_else(|| fc.get("thought_signature"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                tool_calls.push(UnifiedToolCall {
                    id,
                    name,
                    arguments: args,
                    thought_signature,
                });
            }
        }
    }

    (text, thinking, tool_calls, finish_reason)
}

/// Unwrap Cloud Code Assist's `{"response": { ... }}` envelope when present.
fn unwrap_gemini_envelope(val: &Value) -> &Value {
    if val.get("candidates").is_none() {
        if let Some(inner) = val.get("response").filter(|r| r.is_object()) {
            return inner;
        }
    }
    val
}

/// Parse a non-streaming Gemini `generateContent` JSON response into `UnifiedResponse`.
pub fn parse_gemini_response_json(
    provider_id: &str,
    model: &str,
    body: &str,
) -> Result<UnifiedResponse, ProtocolError> {
    let val: Value = serde_json::from_str(body)
        .map_err(|e| ProtocolError::InvalidJson(format!("Gemini response JSON: {e}")))?;
    let payload = unwrap_gemini_envelope(&val);
    if let Some(msg) = extract_gemini_error(&val).or_else(|| extract_gemini_error(payload)) {
        return Err(ProtocolError::Upstream(msg));
    }
    let (content, thinking, tool_calls, finish_opt) = extract_gemini_parts(payload, 0);
    let usage = parse_gemini_usage(payload).unwrap_or_default();
    let finish_reason = if !tool_calls.is_empty() {
        "tool_calls".to_string()
    } else {
        finish_opt.unwrap_or_else(|| "stop".to_string())
    };
    Ok(UnifiedResponse {
        provider_id: provider_id.to_string(),
        model: model.to_string(),
        content,
        reasoning: (!thinking.is_empty()).then_some(thinking),
        tool_calls,
        finish_reason,
        usage,
    })
}

mod part_2;
use part_2::extract_text_from_content_value;
pub use part_2::*;
mod part_3;
use part_3::extract_images_from_content_value;
pub use part_3::*;
mod part_4;
pub use part_4::*;
