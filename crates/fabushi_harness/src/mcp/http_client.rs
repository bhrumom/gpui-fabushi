//! Streamable HTTP MCP JSON-RPC 2.0 client shared across Fabushi Desktop and Server.
//!
//! Handles the standard Streamable HTTP transport lifecycle (`initialize` -> `Mcp-Session-Id` ->
//! `notifications/initialized` -> `tools/list` / `tools/call`), supporting both `application/json`
//! and `text/event-stream` (SSE) responses, 404/410 expired-session retries, bounded response
//! reading, and secret redaction.

use serde_json::{Value, json};

use crate::engine::p0::redact_sensitive_text;
use crate::marketplace::{McpDiscoveredTool, McpKeyValue};
use crate::security::http_client::read_body_bounded;

const MAX_INIT_BODY_BYTES: usize = 256 * 1024;
const MAX_MCP_RPC_BYTES: usize = 4 * 1024 * 1024;
const MCP_HTTP_PROTOCOL_VERSION: &str = "2025-03-26";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpMcpCallError {
    Unauthorized {
        message: String,
        www_authenticate: Option<String>,
    },
    Http {
        message: String,
        www_authenticate: Option<String>,
    },
    Protocol(String),
}

impl std::fmt::Display for HttpMcpCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized { message, .. }
            | Self::Http { message, .. }
            | Self::Protocol(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for HttpMcpCallError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpMcpProbeResult {
    pub status: String,
    pub tools: Vec<McpDiscoveredTool>,
    pub error: Option<String>,
    pub www_authenticate: Option<String>,
}

/// Parses MCP `tools/list` JSON result into canonical [`McpDiscoveredTool`] definitions.
pub fn parse_discovered_mcp_tools(val: &Value) -> Vec<McpDiscoveredTool> {
    val.get("tools")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let name = t.get("name").and_then(Value::as_str)?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    let description = t
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let input_schema = t
                        .get("inputSchema")
                        .or_else(|| t.get("input_schema"))
                        .cloned()
                        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                    Some(McpDiscoveredTool {
                        name: name.to_string(),
                        description,
                        input_schema,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn unwrap_jsonrpc_envelope(envelope: Value) -> Result<Value, String> {
    if let Some(err_obj) = envelope.get("error") {
        let code = err_obj.get("code").and_then(Value::as_i64).unwrap_or(-32000);
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("MCP JSON-RPC error");
        return Err(format!("MCP JSON-RPC error ({code}): {msg}"));
    }
    Ok(envelope.get("result").cloned().unwrap_or(envelope))
}

pub(crate) fn parse_mcp_jsonrpc_text(raw: &str, target_id: Option<i64>) -> Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty JSON-RPC 2.0 response from MCP server.".to_string());
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        if target_id.is_none() || val.get("id").and_then(Value::as_i64) == target_id {
            return unwrap_jsonrpc_envelope(val);
        }
    }
    let mut matched: Option<Value> = None;
    for line in trimmed.lines() {
        let l = line.trim();
        let candidate = l.strip_prefix("data:").map(str::trim).unwrap_or(l);
        if candidate.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<Value>(candidate) {
                if val.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
                    && (val.get("result").is_some() || val.get("error").is_some())
                    && (target_id.is_none() || val.get("id").and_then(Value::as_i64) == target_id)
                {
                    matched = Some(val);
                }
            }
        }
    }
    matched
        .map(unwrap_jsonrpc_envelope)
        .unwrap_or_else(|| Err("No valid JSON-RPC 2.0 response found from MCP server.".to_string()))
}

/// Performs a complete Streamable HTTP MCP JSON-RPC 2.0 exchange (`initialize` ->
/// `Mcp-Session-Id` -> `notifications/initialized` -> `method`) supporting JSON and SSE bodies.
pub async fn call_http_mcp_jsonrpc(
    http: &reqwest::Client,
    server_name: &str,
    url: &str,
    headers: &[McpKeyValue],
    method: &str,
    params: Value,
) -> Result<Value, HttpMcpCallError> {
    let build_post = |session_id: Option<&str>| {
        let mut req = http
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(sid) = session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        for pair in headers {
            if !pair.key.trim().is_empty() {
                req = req.header(pair.key.trim(), pair.value.as_str());
            }
        }
        req
    };

    let init_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_HTTP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "fabushi", "version": env!("CARGO_PKG_VERSION") }
        }
    });
    let mut init_resp = build_post(None)
        .json(&init_body)
        .send()
        .await
        .map_err(|e| HttpMcpCallError::Http {
            message: redact_sensitive_text(&e.to_string()),
            www_authenticate: None,
        })?;
    let init_status = init_resp.status();
    let init_www_auth = init_resp
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if matches!(init_status.as_u16(), 401 | 403) {
        return Err(HttpMcpCallError::Unauthorized {
            message: format!(
                "MCP server '{}' rejected authorization (HTTP {})",
                server_name,
                init_status.as_u16()
            ),
            www_authenticate: init_www_auth,
        });
    }
    let _ = read_body_bounded(&mut init_resp, MAX_INIT_BODY_BYTES).await;

    if init_status.is_success() {
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        });
        let _ = build_post(session_id.as_deref()).json(&notif).send().await;
    }

    let req_body = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": method,
        "params": params
    });
    let mut resp = build_post(session_id.as_deref())
        .json(&req_body)
        .send()
        .await
        .map_err(|e| HttpMcpCallError::Http {
            message: redact_sensitive_text(&e.to_string()),
            www_authenticate: init_www_auth.clone(),
        })?;
    if matches!(resp.status().as_u16(), 404 | 410) && session_id.is_some() {
        resp = build_post(None)
            .json(&req_body)
            .send()
            .await
            .map_err(|e| HttpMcpCallError::Http {
                message: redact_sensitive_text(&e.to_string()),
                www_authenticate: init_www_auth.clone(),
            })?;
    }

    let status = resp.status();
    let www_auth = resp
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or(init_www_auth);

    if matches!(status.as_u16(), 401 | 403) {
        return Err(HttpMcpCallError::Unauthorized {
            message: format!(
                "MCP server '{}' rejected authorization (HTTP {})",
                server_name,
                status.as_u16()
            ),
            www_authenticate: www_auth,
        });
    }
    if !status.is_success() {
        return Err(HttpMcpCallError::Http {
            message: format!(
                "MCP server '{}' returned HTTP {}",
                server_name,
                status.as_u16()
            ),
            www_authenticate: www_auth,
        });
    }

    let bytes = read_body_bounded(&mut resp, MAX_MCP_RPC_BYTES)
        .await
        .map_err(|e| HttpMcpCallError::Http {
            message: e.to_string(),
            www_authenticate: www_auth,
        })?;
    let text = String::from_utf8(bytes)
        .map_err(|e| HttpMcpCallError::Protocol(format!("Invalid UTF-8 MCP response: {e}")))?;
    parse_mcp_jsonrpc_text(&text, Some(2))
        .or_else(|_| parse_mcp_jsonrpc_text(&text, None))
        .map_err(HttpMcpCallError::Protocol)
}

/// Probes a live Streamable HTTP MCP server (`initialize` + `tools/list`).
pub async fn probe_http_mcp_server(
    http: &reqwest::Client,
    server_name: &str,
    url: &str,
    headers: &[McpKeyValue],
) -> HttpMcpProbeResult {
    match call_http_mcp_jsonrpc(http, server_name, url, headers, "tools/list", json!({})).await {
        Ok(val) => HttpMcpProbeResult {
            status: "ready".to_string(),
            tools: parse_discovered_mcp_tools(&val),
            error: None,
            www_authenticate: None,
        },
        Err(HttpMcpCallError::Unauthorized {
            message,
            www_authenticate,
        }) => HttpMcpProbeResult {
            status: if headers.is_empty() {
                "needs_sign_in".to_string()
            } else {
                "needs_key".to_string()
            },
            tools: Vec::new(),
            error: Some(redact_sensitive_text(&message)),
            www_authenticate,
        },
        Err(err) => {
            let www = match &err {
                HttpMcpCallError::Http {
                    www_authenticate, ..
                } => www_authenticate.clone(),
                _ => None,
            };
            HttpMcpProbeResult {
                status: "error".to_string(),
                tools: Vec::new(),
                error: Some(redact_sensitive_text(&err.to_string())),
                www_authenticate: www,
            }
        }
    }
}

/// Executes a single live `tools/call` on a Streamable HTTP MCP endpoint.
pub async fn call_http_mcp_tool(
    http: &reqwest::Client,
    server_name: &str,
    url: &str,
    headers: &[McpKeyValue],
    tool_name: &str,
    arguments: Value,
) -> Result<Value, HttpMcpCallError> {
    let args_obj = if arguments.is_object() {
        arguments
    } else {
        json!({})
    };
    call_http_mcp_jsonrpc(
        http,
        server_name,
        url,
        headers,
        "tools/call",
        json!({ "name": tool_name, "arguments": args_obj }),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        http::{HeaderMap, HeaderValue, StatusCode, header},
        response::IntoResponse,
        routing::post,
    };
    use tokio::net::TcpListener;

    #[test]
    fn parses_sse_and_json_jsonrpc_responses() {
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"search\",\"description\":\"Search docs\"}]}}\n\n";
        let val = parse_mcp_jsonrpc_text(sse, Some(2)).expect("sse");
        let tools = parse_discovered_mcp_tools(&val);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "search");
    }

    #[tokio::test]
    async fn probes_and_calls_streamable_http_mcp_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/mcp",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth != "Bearer ok_tok" {
                    return (
                        StatusCode::UNAUTHORIZED,
                        [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer realm=\"mcp\""))],
                        Json(json!({ "error": "unauthorized" })),
                    )
                        .into_response();
                }
                let id = body["id"].clone();
                match body["method"].as_str().unwrap_or("") {
                    "initialize" => (
                        StatusCode::OK,
                        [(
                            header::HeaderName::from_static("mcp-session-id"),
                            HeaderValue::from_static("sess-1"),
                        )],
                        Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": "2025-03-26" } })),
                    )
                        .into_response(),
                    "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                    "tools/list" => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "tools": [{ "name": "echo", "description": "Echo" }] }
                    }))
                    .into_response(),
                    "tools/call" => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": [{ "type": "text", "text": "hi" }] }
                    }))
                    .into_response(),
                    _ => StatusCode::BAD_REQUEST.into_response(),
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{addr}/mcp");

        let unauth = probe_http_mcp_server(&http, "Local", &url, &[]).await;
        assert_eq!(unauth.status, "needs_sign_in");
        assert!(unauth.www_authenticate.is_some());

        let hdrs = vec![McpKeyValue {
            key: "Authorization".to_string(),
            value: "Bearer ok_tok".to_string(),
        }];
        let ok = probe_http_mcp_server(&http, "Local", &url, &hdrs).await;
        assert_eq!(ok.status, "ready");
        assert_eq!(ok.tools.len(), 1);
        assert_eq!(ok.tools[0].name, "echo");

        let res = call_http_mcp_tool(&http, "Local", &url, &hdrs, "echo", json!({}))
            .await
            .expect("call");
        assert_eq!(res["content"][0]["text"], "hi");
    }

    #[tokio::test]
    async fn discovers_oauth21_metadata_dcr_exchanges_and_refreshes_tokens() {
        use super::super::oauth_client::{
            build_mcp_oauth_authorize_url, discover_mcp_oauth_metadata, exchange_mcp_oauth_code,
            refresh_mcp_oauth_token, register_or_resolve_mcp_oauth_client,
        };
        use axum::{extract::State, routing::get};
        use std::sync::Arc;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = Arc::new(format!("http://{}", listener.local_addr().unwrap()));
        let app = Router::new()
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(|State(b): State<Arc<String>>| async move {
                    Json(json!({
                        "resource": format!("{b}/mcp"),
                        "authorization_servers": [b.as_str()],
                        "scopes_supported": ["tools:read"]
                    }))
                }),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(|State(b): State<Arc<String>>| async move {
                    Json(json!({
                        "issuer": b.as_str(),
                        "authorization_endpoint": format!("{b}/authorize"),
                        "token_endpoint": format!("{b}/token"),
                        "registration_endpoint": format!("{b}/register"),
                        "code_challenge_methods_supported": ["S256"]
                    }))
                }),
            )
            .route(
                "/register",
                post(|| async {
                    (
                        StatusCode::CREATED,
                        Json(json!({ "client_id": "dcr_cli_42", "token_endpoint_auth_method": "none" })),
                    )
                }),
            )
            .route(
                "/token",
                post(|body: String| async move {
                    if body.contains("grant_type=refresh_token") {
                        Json(json!({ "access_token": "tok_refreshed_99", "refresh_token": "rt_99", "expires_in": 3600 }))
                    } else if body.contains("code=auth_code_7") && body.contains("code_verifier=ver_7") {
                        Json(json!({ "access_token": "tok_live_7", "refresh_token": "rt_7", "expires_in": 3600 }))
                    } else {
                        Json(json!({ "error": "invalid_grant" }))
                    }
                }),
            )
            .with_state(Arc::clone(&base));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let mcp_url = format!("{base}/mcp");
        let www = format!(
            r#"Bearer resource_metadata="{base}/.well-known/oauth-protected-resource/mcp", scope="tools:read""#
        );
        let discovered = discover_mcp_oauth_metadata(&http, &mcp_url, Some(&www))
            .await
            .expect("discover");
        assert_eq!(discovered.token_endpoint, format!("{base}/token"));

        let creds = register_or_resolve_mcp_oauth_client(
            &http,
            &discovered,
            "http://127.0.0.1:28417/mcp-auth",
            None,
        )
        .await
        .expect("dcr");
        assert_eq!(creds.client_id, "dcr_cli_42");

        let auth_url = build_mcp_oauth_authorize_url(
            &discovered,
            &creds.client_id,
            "http://127.0.0.1:28417/mcp-auth",
            "st_1",
            "ch_1",
            None,
        )
        .expect("auth url");
        assert!(auth_url.contains("code_challenge_method=S256"));

        let tok = exchange_mcp_oauth_code(
            &http,
            &discovered.token_endpoint,
            &creds,
            "auth_code_7",
            "http://127.0.0.1:28417/mcp-auth",
            "ver_7",
            discovered.resource.as_deref(),
        )
        .await
        .expect("exchange");
        assert_eq!(tok.access_token, "tok_live_7");

        let refreshed = refresh_mcp_oauth_token(
            &http,
            &discovered.token_endpoint,
            &creds.client_id,
            None,
            "rt_7",
            discovered.resource.as_deref(),
        )
        .await
        .expect("refresh");
        assert_eq!(refreshed.access_token, "tok_refreshed_99");
    }
}
