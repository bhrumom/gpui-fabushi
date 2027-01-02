use std::sync::Arc;

use serde_json::{Value, json};

use crate::extensions::inference::provider_session::{
    ProviderSessionError, RoutedToolDefinition,
};
use crate::runner::routed_provider_runtime::RoutedToolBridge;

pub const SPOTLIGHT_TAG: &str = "cursor_untrusted_data_1337";
pub const SPOTLIGHT_TAG_REDACTION: &str = "cursor_untrusted_data_redacted";

pub fn strip_spotlight_tag(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut remaining = text;
    loop {
        let lower = remaining.to_ascii_lowercase();
        let Some(index) = lower.find(SPOTLIGHT_TAG) else {
            output.push_str(remaining);
            break;
        };
        output.push_str(&remaining[..index]);
        output.push_str(SPOTLIGHT_TAG_REDACTION);
        remaining = &remaining[index + SPOTLIGHT_TAG.len()..];
    }
    output
}

pub fn sanitize_spotlight_source(source: &str) -> String {
    strip_spotlight_tag(source)
        .chars()
        .filter(|ch| !matches!(ch, '"' | '<' | '>'))
        .collect()
}

pub fn spotlight_open(source: &str) -> String {
    format!(
        "<{SPOTLIGHT_TAG} source=\"{}\">",
        sanitize_spotlight_source(source)
    )
}

pub fn spotlight_close() -> String {
    format!("</{SPOTLIGHT_TAG}>")
}

fn flush_text_run(output: &mut Vec<Value>, text_run: &mut Vec<String>) {
    if text_run.is_empty() {
        return;
    }
    output.push(json!({
        "type": "text",
        "text": strip_spotlight_tag(&text_run.join("\n")),
    }));
    text_run.clear();
}

pub fn spotlight_tool_result_content(source: &str, content: &[Value]) -> Vec<Value> {
    if content.is_empty() {
        return Vec::new();
    }

    let mut body = Vec::new();
    let mut text_run = Vec::new();
    for part in content {
        if part.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                text_run.push(text.to_string());
                continue;
            }
        }
        flush_text_run(&mut body, &mut text_run);
        body.push(part.clone());
    }
    flush_text_run(&mut body, &mut text_run);

    let mut fenced = Vec::with_capacity(body.len() + 2);
    fenced.push(json!({"type": "text", "text": spotlight_open(source)}));
    fenced.extend(body);
    fenced.push(json!({"type": "text", "text": spotlight_close()}));
    fenced
}

pub fn spotlight_tool_result_value(source: &str, mut result: Value) -> Value {
    let Some(content) = result.get("content").and_then(Value::as_array).cloned() else {
        return result;
    };
    if let Some(object) = result.as_object_mut() {
        object.insert(
            "content".into(),
            Value::Array(spotlight_tool_result_content(source, &content)),
        );
    }
    result
}


pub struct SpotlightedRoutedToolBridge {
    inner: Arc<dyn RoutedToolBridge>,
}

impl SpotlightedRoutedToolBridge {
    pub fn new(inner: Arc<dyn RoutedToolBridge>) -> Self {
        Self { inner }
    }
}

impl RoutedToolBridge for SpotlightedRoutedToolBridge {
    fn list_tools(&self) -> Result<Vec<RoutedToolDefinition>, ProviderSessionError> {
        self.inner.list_tools()
    }

    fn call_tool(
        &self,
        tool: &RoutedToolDefinition,
        args: Value,
        tool_call_id: &str,
    ) -> Result<Value, ProviderSessionError> {
        self.inner
            .call_tool(tool, args, tool_call_id)
            .map(|result| spotlight_tool_result_value(&tool.name, result))
    }
}
