use crate::error::CliError;
use reqwest::{Client, Method, Response};
use serde_json::{Value, json};
use std::time::Duration;

const MAX_ERROR_SNIPPET_CHARS: usize = 240;

#[derive(Debug, Clone)]
pub enum ActionHttpOutcome {
    Executed(Value),
    ApprovalRequired {
        gate_id: String,
        expires_at_ms: u64,
        message: String,
    },
}

fn bounded_body_snippet(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| if c == '\r' || c == '\n' || c == '\t' { ' ' } else { c })
        .collect();
    let total_chars = cleaned.chars().count();
    if total_chars <= max_chars {
        cleaned
    } else {
        let prefix: String = cleaned.chars().take(max_chars).collect();
        format!("{prefix}... ({} bytes total)", raw.len())
    }
}

fn is_html_content_type(content_type: &str) -> bool {
    let ct = content_type.trim().to_ascii_lowercase();
    ct.starts_with("text/html") || ct.starts_with("application/xhtml+xml")
}

fn extract_content_type(resp: &Response) -> String {
    resp.headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn decode_success_json(
    method: &str,
    url: &str,
    status: u16,
    content_type: &str,
    text: &str,
) -> Result<Value, CliError> {
    let trimmed = text.trim();
    if is_html_content_type(content_type) {
        let snippet = bounded_body_snippet(trimmed, MAX_ERROR_SNIPPET_CHARS);
        return Err(CliError::Http(format!(
            "HTTP {status} from {method} {url} returned HTML (Content-Type: '{content_type}') instead of JSON. Body snippet: \"{snippet}\". Remediation: verify '--server-url' / FABUSHI_SERVER_URL points to a Fabushi API server (not a login portal or reverse proxy)."
        )));
    }
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str::<Value>(trimmed).map_err(|e| {
        let ct_label = if content_type.is_empty() {
            "<missing>"
        } else {
            content_type
        };
        let snippet = bounded_body_snippet(trimmed, MAX_ERROR_SNIPPET_CHARS);
        CliError::Http(format!(
            "HTTP {status} from {method} {url} returned invalid JSON (Content-Type: '{ct_label}'): {e}. Body snippet: \"{snippet}\". Remediation: verify '--server-url' / FABUSHI_SERVER_URL points to a healthy Fabushi API endpoint."
        ))
    })
}

fn decode_error_body(content_type: &str, text: &str) -> Value {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return json!({});
    }
    serde_json::from_str::<Value>(trimmed).unwrap_or_else(|_| {
        json!({
            "raw": bounded_body_snippet(trimmed, 512),
            "content_type": content_type,
        })
    })
}

#[derive(Clone)]
pub struct ActionHttpClient {
    base_url: String,
    client: Client,
}

impl ActionHttpClient {
    pub fn new(base_url: &str) -> Result<Self, CliError> {
        let normalized = base_url.trim().trim_end_matches('/').to_string();
        if !(normalized.starts_with("http://") || normalized.starts_with("https://"))
            || normalized.len() <= "http://".len()
        {
            return Err(CliError::Validation(format!(
                "Invalid Fabushi server URL '{base_url}': expected an http:// or https:// URL (e.g. 'http://127.0.0.1:8080'). Remediation: pass '--server-url <URL>' or set FABUSHI_SERVER_URL."
            )));
        }

        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| CliError::Http(format!("Failed to initialize Fabushi HTTP client: {e}")))?;

        Ok(Self {
            base_url: normalized,
            client,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub async fn request_json(
        &self,
        method: Method,
        path_or_url: &str,
        token: Option<&str>,
        body: Option<&Value>,
        query: &[(&str, String)],
    ) -> Result<Value, CliError> {
        let url = if path_or_url.starts_with("http://") || path_or_url.starts_with("https://") {
            path_or_url.to_string()
        } else {
            format!("{}{}", self.base_url, path_or_url)
        };

        let mut req = self.client.request(method.clone(), &url);
        if !query.is_empty() {
            req = req.query(query);
        }
        if let Some(tok) = token {
            req = req.bearer_auth(tok);
        }
        if let Some(payload) = body {
            req = req.json(payload);
        }

        let resp = req.send().await.map_err(|e| {
            CliError::Http(format!(
                "{method} {url} failed: {e}. Remediation: verify Fabushi server reachability or override '--server-url' / FABUSHI_SERVER_URL."
            ))
        })?;

        let status = resp.status().as_u16();
        let content_type = extract_content_type(&resp);
        let text = resp
            .text()
            .await
            .map_err(|e| CliError::Http(format!("Failed reading response from {url}: {e}")))?;

        if (200..300).contains(&status) {
            return decode_success_json(method.as_str(), &url, status, &content_type, &text);
        }

        let parsed_body = decode_error_body(&content_type, &text);
        if status == 401 {
            let msg = parsed_body
                .get("message")
                .or_else(|| parsed_body.get("error_description"))
                .and_then(|v| v.as_str())
                .unwrap_or("Authentication required or token rejected")
                .to_string();
            return Err(CliError::Unauthorized(msg));
        }
        if status == 403 {
            let msg = parsed_body
                .get("message")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| parsed_body.to_string());
            return Err(CliError::Forbidden(msg));
        }
        if status == 404 {
            let msg = parsed_body
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Resource or endpoint not found")
                .to_string();
            return Err(CliError::ServerError {
                status,
                body: json!({
                    "error": parsed_body.get("error").cloned().unwrap_or_else(|| json!("not_found")),
                    "message": msg,
                }),
            });
        }
        Err(CliError::ServerError {
            status,
            body: parsed_body,
        })
    }

    pub async fn get_json(
        &self,
        path: &str,
        token: Option<&str>,
        query: &[(&str, String)],
    ) -> Result<Value, CliError> {
        self.request_json(Method::GET, path, token, None, query)
            .await
    }

    pub async fn post_json(
        &self,
        path: &str,
        token: Option<&str>,
        body: &Value,
    ) -> Result<Value, CliError> {
        self.request_json(Method::POST, path, token, Some(body), &[])
            .await
    }

    pub async fn put_json(
        &self,
        path: &str,
        token: Option<&str>,
        body: &Value,
    ) -> Result<Value, CliError> {
        self.request_json(Method::PUT, path, token, Some(body), &[])
            .await
    }

    pub async fn delete_json(
        &self,
        path: &str,
        token: Option<&str>,
        query: &[(&str, String)],
    ) -> Result<Value, CliError> {
        self.request_json(Method::DELETE, path, token, None, query)
            .await
    }

    pub async fn list_actions(&self) -> Result<Value, CliError> {
        self.get_json("/api/v1/actions", None, &[]).await
    }

    pub async fn get_action_schema(&self, action_name: &str) -> Result<Value, CliError> {
        let path = format!("/api/v1/actions/{action_name}/schema");
        match self.get_json(&path, None, &[]).await {
            Ok(v) => Ok(v),
            Err(CliError::ServerError { status: 404, body }) => Err(CliError::UnknownCommand(
                body.get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Action not found")
                    .to_string(),
            )),
            Err(e) => Err(e),
        }
    }

    pub async fn post_action(
        &self,
        action_name: &str,
        token: Option<&str>,
        approval_token: Option<&str>,
        input: &Value,
    ) -> Result<ActionHttpOutcome, CliError> {
        let url = format!("{}/api/v1/actions/{}", self.base_url, action_name);
        let mut req = self.client.post(&url).json(input);
        if let Some(tok) = token {
            req = req.bearer_auth(tok);
        }
        if let Some(app_tok) = approval_token {
            req = req.header("X-Approval-Token", app_tok);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| CliError::Http(format!("POST {url} failed: {e}")))?;

        let status = resp.status().as_u16();
        let content_type = extract_content_type(&resp);
        let text = resp
            .text()
            .await
            .map_err(|e| CliError::Http(format!("Failed reading action response from {url}: {e}")))?;

        if (200..300).contains(&status) {
            let body = decode_success_json("POST", &url, status, &content_type, &text)?;
            return Ok(ActionHttpOutcome::Executed(body));
        }

        let body = decode_error_body(&content_type, &text);
        if status == 401 {
            let msg = body
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Authentication required or token rejected")
                .to_string();
            return Err(CliError::Unauthorized(msg));
        }

        if status == 403 {
            if body.get("error").and_then(|v| v.as_str()) == Some("Approval required") {
                if let Some(gate_id) = body.get("gate_id").and_then(|v| v.as_str()) {
                    let expires_at_ms = body
                        .get("expires_at_ms")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let message = body
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Action requires explicit approval")
                        .to_string();
                    return Ok(ActionHttpOutcome::ApprovalRequired {
                        gate_id: gate_id.to_string(),
                        expires_at_ms,
                        message,
                    });
                }
            }
            return Err(CliError::Forbidden(body.to_string()));
        }

        Err(CliError::ServerError { status, body })
    }

    pub async fn approve_gate(
        &self,
        gate_id: &str,
        token: &str,
        decision: &str,
        reason: Option<&str>,
    ) -> Result<Value, CliError> {
        let path = format!("/api/v1/actions/approvals/{gate_id}/approve");
        let mut payload = json!({ "decision": decision });
        if let Some(r) = reason {
            payload["reason"] = Value::String(r.to_string());
        }
        self.post_json(&path, Some(token), &payload).await
    }

    pub async fn post_mcp_jsonrpc(
        &self,
        mcp_url: &str,
        token: Option<&str>,
        session_id: Option<&str>,
        rpc_req: &Value,
    ) -> Result<(Option<String>, Value), CliError> {
        let mut req = self
            .client
            .post(mcp_url)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(rpc_req);
        if let Some(tok) = token {
            req = req.bearer_auth(tok);
        }
        if let Some(sid) = session_id {
            req = req.header("Mcp-Session-Id", sid);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| CliError::Http(format!("POST {mcp_url} failed: {e}")))?;
        let status = resp.status().as_u16();
        let content_type = extract_content_type(&resp);
        let next_sid = resp
            .headers()
            .get("Mcp-Session-Id")
            .or_else(|| resp.headers().get("mcp-session-id"))
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let text = resp
            .text()
            .await
            .map_err(|e| CliError::Http(format!("Failed reading MCP response: {e}")))?;

        if status == 401 {
            return Err(CliError::Unauthorized(
                "MCP endpoint rejected Bearer token (401 Unauthorized)".into(),
            ));
        }
        if status == 403 {
            return Err(CliError::Forbidden(format!(
                "MCP endpoint denied request (403): {}",
                bounded_body_snippet(&text, 512)
            )));
        }
        if !(200..300).contains(&status) {
            let body = decode_error_body(&content_type, &text);
            return Err(CliError::ServerError { status, body });
        }

        let trimmed = text.trim();
        let is_sse = content_type
            .trim()
            .to_ascii_lowercase()
            .starts_with("text/event-stream")
            || trimmed.starts_with("data:");
        let val: Value = if is_sse {
            let data_line = text
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .map(str::trim)
                .filter(|l| !l.is_empty() && *l != "[DONE]")
                .last()
                .ok_or_else(|| {
                    CliError::Http(format!(
                        "HTTP {status} SSE response from {mcp_url} contained no JSON-RPC 'data:' payload. Body snippet: \"{}\"",
                        bounded_body_snippet(trimmed, MAX_ERROR_SNIPPET_CHARS)
                    ))
                })?;
            serde_json::from_str(data_line).map_err(|e| {
                CliError::Http(format!(
                    "HTTP {status} SSE response from {mcp_url} contained invalid JSON payload: {e}. Body snippet: \"{}\"",
                    bounded_body_snippet(data_line, MAX_ERROR_SNIPPET_CHARS)
                ))
            })?
        } else {
            decode_success_json("POST", mcp_url, status, &content_type, &text)?
        };

        Ok((next_sid, val))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_raw_http_once(raw_response: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let _ = sock.write_all(raw_response.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn test_new_rejects_invalid_server_url_fast() {
        let err = ActionHttpClient::new("not-a-url").err().unwrap();
        assert!(err.to_string().contains("FABUSHI_SERVER_URL"));
        assert!(ActionHttpClient::new("").is_err());
        assert!(ActionHttpClient::new("http://127.0.0.1:8080/").is_ok());
    }

    #[tokio::test]
    async fn test_http_200_html_and_invalid_json_fail_loudly() {
        let html_resp = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 42\r\nConnection: close\r\n\r\n<html><body>Proxy Login Page</body></html>";
        let base1 = spawn_raw_http_once(html_resp).await;
        let client1 = ActionHttpClient::new(&base1).unwrap();
        let err1 = client1.get_json("/api/v1/chats", None, &[]).await.unwrap_err();
        let msg1 = err1.to_string();
        assert!(msg1.contains("text/html"), "{msg1}");
        assert!(msg1.contains("Proxy Login Page"), "{msg1}");
        assert!(msg1.contains("FABUSHI_SERVER_URL"), "{msg1}");

        // post_action must also reject HTTP 200 HTML instead of returning Executed({"error":"invalid_response_body"})
        let base2 = spawn_raw_http_once(html_resp).await;
        let client2 = ActionHttpClient::new(&base2).unwrap();
        let err2 = client2
            .post_action("send_message", None, None, &json!({}))
            .await
            .unwrap_err();
        assert!(err2.to_string().contains("Proxy Login Page"));

        // Truncated/non-JSON with application/json Content-Type must fail fast
        let bad_json = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 14\r\nConnection: close\r\n\r\n{\"broken\": 123";
        let base3 = spawn_raw_http_once(bad_json).await;
        let client3 = ActionHttpClient::new(&base3).unwrap();
        let err3 = client3.get_json("/api/v1/status", None, &[]).await.unwrap_err();
        assert!(err3.to_string().contains("invalid JSON"), "{}", err3);

        // MCP JSON-RPC must also reject HTTP 200 HTML
        let base4 = spawn_raw_http_once(html_resp).await;
        let client4 = ActionHttpClient::new(&base4).unwrap();
        let err4 = client4
            .post_mcp_jsonrpc(&format!("{base4}/mcp"), None, None, &json!({}))
            .await
            .unwrap_err();
        assert!(err4.to_string().contains("text/html"));

        // Valid HTTP 200 JSON succeeds
        let ok_json = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
        let base5 = spawn_raw_http_once(ok_json).await;
        let client5 = ActionHttpClient::new(&base5).unwrap();
        let val = client5.get_json("/api/v1/ok", None, &[]).await.unwrap();
        assert_eq!(val["ok"], true);
    }
}
