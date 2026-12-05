use super::*;

/// Encode a `UnifiedStreamChunk` into Anthropic SSE event strings.
pub fn encode_anthropic_sse_events(
    _msg_id: &str,
    _model: &str,
    chunk: &UnifiedStreamChunk,
    block_index: usize,
) -> Vec<String> {
    let mut out = Vec::new();

    if let Some(ref reason) = chunk.reasoning_delta {
        out.push(format!(
            "event: content_block_delta\ndata: {}\n\n",
            json!({
                "type": "content_block_delta",
                "index": block_index,
                "delta": {
                    "type": "thinking_delta",
                    "thinking": reason,
                }
            })
        ));
    }

    if !chunk.text_delta.is_empty() {
        out.push(format!(
            "event: content_block_delta\ndata: {}\n\n",
            json!({
                "type": "content_block_delta",
                "index": block_index,
                "delta": {
                    "type": "text_delta",
                    "text": chunk.text_delta,
                }
            })
        ));
    }

    for tc in &chunk.tool_calls {
        out.push(format!(
            "event: content_block_delta\ndata: {}\n\n",
            json!({
                "type": "content_block_delta",
                "index": block_index,
                "delta": {
                    "type": "input_json_delta",
                    "partial_json": tc.arguments,
                }
            })
        ));
    }

    if let Some(ref finish) = chunk.finish_reason {
        let stop_reason = match finish.as_str() {
            "stop" => "end_turn",
            "tool_calls" => "tool_use",
            "length" => "max_tokens",
            other => other,
        };
        out.push(format!(
            "event: message_delta\ndata: {}\n\n",
            json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": stop_reason,
                    "stop_sequence": null,
                },
                "usage": chunk.usage.as_ref().map(|u| json!({
                    "output_tokens": u.output_tokens,
                }))
            })
        ));
        out.push("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_string());
    }

    out
}

/// Encode a `UnifiedStreamChunk` into a Google Gemini SSE event line.
pub fn encode_gemini_sse_chunk(chunk: &UnifiedStreamChunk) -> String {
    let mut parts = Vec::new();
    if let Some(ref reason) = chunk.reasoning_delta {
        parts.push(json!({
            "thought": true,
            "text": reason,
        }));
    }
    if !chunk.text_delta.is_empty() {
        parts.push(json!({
            "text": chunk.text_delta,
        }));
    }
    for tc in &chunk.tool_calls {
        let args_val: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
        parts.push(json!({
            "functionCall": {
                "name": tc.name,
                "args": args_val,
            }
        }));
    }

    let finish_reason = chunk.finish_reason.as_deref().map(|s| match s {
        "stop" => "STOP",
        "length" => "MAX_TOKENS",
        "content_filter" => "SAFETY",
        other => other,
    });

    let payload = json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": parts,
            },
            "finishReason": finish_reason,
        }],
        "usageMetadata": chunk.usage.as_ref().map(|u| json!({
            "promptTokenCount": u.input_tokens,
            "candidatesTokenCount": u.output_tokens,
            "totalTokenCount": u.total_tokens,
        }))
    });

    format!("data: {payload}\n\n")
}
