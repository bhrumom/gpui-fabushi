//! Unified MCP OAuth 2.1 (RFC 9728 + RFC 8414 / OIDC + RFC 7591 DCR / CIMD + PKCE S256)
//! and Streamable HTTP JSON-RPC 2.0 client shared across Fabushi Desktop and Server.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::engine::p0::redact_sensitive_text;
use crate::security::http_client::read_body_bounded;

pub use super::http_client::{
    HttpMcpCallError, HttpMcpProbeResult, call_http_mcp_jsonrpc, call_http_mcp_tool,
    parse_discovered_mcp_tools, probe_http_mcp_server,
};

/// Preferred local loopback port matching server `/oauth/mcp-client.json` CIMD & `/oauth/mcp-callback`.
pub const MCP_OAUTH_PREFERRED_PORT: u16 = 28_417;
/// Canonical loopback callback path for desktop MCP OAuth 2.1 flows.
pub const MCP_OAUTH_REDIRECT_PATH: &str = "/mcp-auth";

const MAX_OAUTH_META_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOAuthDiscoveredConfig {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_endpoint: Option<String>,
    #[serde(default)]
    pub client_id_metadata_document_supported: bool,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOAuthClientCredentials {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    pub token_endpoint_auth_method: String,
    pub used_cimd: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOAuthTokenResponse {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// Parses RFC 6750 / RFC 9728 `WWW-Authenticate` key/value parameters (lowercased keys).
pub fn parse_www_authenticate_params(header: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let trimmed = header.trim();
    if trimmed.is_empty() {
        return out;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len()
            && !matches!(bytes[i], b'=' | b' ' | b'\t' | b',' | b'"')
        {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key = trimmed[key_start..i].trim();
        // Skip scheme token like "Bearer" when followed by whitespace instead of '='.
        if bytes[i] != b'=' {
            continue;
        }
        i += 1; // skip '='
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let val = if bytes[i] == b'"' {
            i += 1;
            let mut s = String::new();
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    s.push(bytes[i + 1] as char);
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    s.push(bytes[i] as char);
                    i += 1;
                }
            }
            s
        } else {
            let v_start = i;
            while i < bytes.len() && bytes[i] != b',' && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            trimmed[v_start..i].to_string()
        };
        if !key.is_empty() {
            out.insert(key.to_ascii_lowercase(), val);
        }
    }
    out
}

fn validate_oauth_endpoint_url(raw: &str, allow_http_loopback: bool) -> Result<Url, String> {
    let parsed = Url::parse(raw.trim()).map_err(|e| format!("Invalid OAuth URL `{raw}`: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("OAuth URL must not contain embedded credentials".to_string());
    }
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if allow_http_loopback && is_loopback_url(&parsed) => Ok(parsed),
        other => Err(format!(
            "OAuth endpoint scheme `{other}` rejected (HTTPS required)"
        )),
    }
}

/// Returns `true` if `url` targets loopback (`127.0.0.1`, `localhost`, or `[::1]`).
pub fn is_loopback_url(url: &Url) -> bool {
    matches!(
        url.host_str().map(str::to_ascii_lowercase).as_deref(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    )
}

/// Returns `true` if raw URL string targets a local loopback host (`127.0.0.1` / `localhost` / `[::1]`).
pub fn is_loopback_url_str(raw: &str) -> bool {
    Url::parse(raw.trim()).is_ok_and(|u| is_loopback_url(&u))
}

fn url_origin(parsed: &Url) -> Option<String> {
    let host = parsed.host_str()?;
    Some(match parsed.port() {
        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
        None => format!("{}://{host}", parsed.scheme()),
    })
}

async fn fetch_json_bounded(http: &reqwest::Client, url: &str) -> Result<Value, String> {
    let mut resp = http
        .get(url)
        .header("Accept", "application/json")
        .header("User-Agent", "Fabushi-MCP-OAuth/1.0")
        .send()
        .await
        .map_err(|e| redact_sensitive_text(&e.to_string()))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let bytes = read_body_bounded(&mut resp, MAX_OAUTH_META_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::from_slice::<Value>(&bytes).map_err(|e| format!("Invalid JSON: {e}"))
}

fn build_prm_candidates(mcp_parsed: &Url, www_auth_header: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let allow_local = is_loopback_url(mcp_parsed);
    if let Some(hdr) = www_auth_header {
        let params = parse_www_authenticate_params(hdr);
        if let Some(rm) = params.get("resource_metadata").map(String::as_str) {
            if validate_oauth_endpoint_url(rm, allow_local).is_ok() {
                out.push(rm.trim().to_string());
            }
        }
    }
    if let Some(origin) = url_origin(mcp_parsed) {
        let path = mcp_parsed.path().trim_end_matches('/');
        if !path.is_empty() && path != "/" {
            let path_prm = format!("{origin}/.well-known/oauth-protected-resource{path}");
            if !out.contains(&path_prm) {
                out.push(path_prm);
            }
        }
        let root_prm = format!("{origin}/.well-known/oauth-protected-resource");
        if !out.contains(&root_prm) {
            out.push(root_prm);
        }
    }
    out
}

fn build_asm_candidates(issuer_url: &Url) -> Vec<String> {
    let mut out = Vec::new();
    let Some(origin) = url_origin(issuer_url) else {
        return out;
    };
    let path = issuer_url.path().trim_end_matches('/');
    if !path.is_empty() && path != "/" {
        out.push(format!("{origin}/.well-known/oauth-authorization-server{path}"));
        out.push(format!("{origin}/.well-known/openid-configuration{path}"));
        out.push(format!("{origin}{path}/.well-known/openid-configuration"));
        out.push(format!(
            "{origin}{path}/.well-known/oauth-authorization-server"
        ));
    } else {
        out.push(format!("{origin}/.well-known/oauth-authorization-server"));
        out.push(format!("{origin}/.well-known/openid-configuration"));
    }
    out
}

/// Discovers OAuth 2.1 authorization server metadata for an MCP endpoint following
/// RFC 9728 (Protected Resource Metadata) and RFC 8414 / OpenID Connect Discovery.
pub async fn discover_mcp_oauth_metadata(
    http: &reqwest::Client,
    mcp_url: &str,
    www_authenticate: Option<&str>,
) -> Result<McpOAuthDiscoveredConfig, String> {
    let mcp_parsed = validate_oauth_endpoint_url(mcp_url, true)?;
    let allow_local = is_loopback_url(&mcp_parsed);
    let challenge_params = www_authenticate
        .map(parse_www_authenticate_params)
        .unwrap_or_default();

    let mut auth_server_candidates: Vec<String> = Vec::new();
    let mut resource_id: Option<String> = None;
    let mut prm_scopes: Vec<String> = Vec::new();

    for prm_url in build_prm_candidates(&mcp_parsed, www_authenticate) {
        if let Ok(doc) = fetch_json_bounded(http, &prm_url).await {
            if let Some(r) = doc
                .get("resource")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                resource_id = Some(r.to_string());
            }
            if let Some(arr) = doc.get("scopes_supported").and_then(Value::as_array) {
                prm_scopes = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            if let Some(servers) = doc.get("authorization_servers").and_then(Value::as_array) {
                for srv in servers.iter().filter_map(Value::as_str) {
                    let clean = srv.trim();
                    if !clean.is_empty() && !auth_server_candidates.iter().any(|s| s == clean) {
                        auth_server_candidates.push(clean.to_string());
                    }
                }
            }
            if !auth_server_candidates.is_empty() {
                break;
            }
        }
    }

    if auth_server_candidates.is_empty() {
        if let Some(origin) = url_origin(&mcp_parsed) {
            auth_server_candidates.push(origin);
        }
    }

    let mut last_err = String::from("No OAuth 2.1 authorization server metadata discovered");
    for issuer_raw in &auth_server_candidates {
        let Ok(issuer_parsed) = validate_oauth_endpoint_url(issuer_raw, allow_local) else {
            continue;
        };
        for asm_url in build_asm_candidates(&issuer_parsed) {
            match fetch_json_bounded(http, &asm_url).await {
                Ok(meta) => {
                    let auth_ep = meta
                        .get("authorization_endpoint")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    let tok_ep = meta
                        .get("token_endpoint")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    if auth_ep.is_empty() || tok_ep.is_empty() {
                        continue;
                    }
                    let auth_valid = validate_oauth_endpoint_url(auth_ep, allow_local)?;
                    let tok_valid = validate_oauth_endpoint_url(tok_ep, allow_local)?;
                    let reg_ep = meta
                        .get("registration_endpoint")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .and_then(|s| validate_oauth_endpoint_url(s, allow_local).ok())
                        .map(|u| u.to_string());
                    let cimd_supported = meta
                        .get("client_id_metadata_document_supported")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let asm_scopes: Vec<String> = meta
                        .get("scopes_supported")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let scopes_supported = if !prm_scopes.is_empty() {
                        prm_scopes
                    } else {
                        asm_scopes
                    };
                    let suggested_scope = challenge_params
                        .get("scope")
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            (!scopes_supported.is_empty()).then(|| scopes_supported.join(" "))
                        });
                    let issuer = meta
                        .get("issuer")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(issuer_raw)
                        .to_string();
                    return Ok(McpOAuthDiscoveredConfig {
                        issuer,
                        authorization_endpoint: auth_valid.to_string(),
                        token_endpoint: tok_valid.to_string(),
                        registration_endpoint: reg_ep,
                        client_id_metadata_document_supported: cimd_supported,
                        scopes_supported,
                        resource: resource_id.or_else(|| Some(mcp_url.trim().to_string())),
                        suggested_scope,
                    });
                }
                Err(e) => {
                    last_err = format!("{asm_url}: {e}");
                }
            }
        }
    }

    Err(format!(
        "Failed to discover OAuth 2.1 metadata for `{mcp_url}` ({last_err}). Use the Bearer Token fallback if this server does not expose OAuth discovery."
    ))
}

async fn attempt_dcr(
    http: &reqwest::Client,
    registration_endpoint: &str,
    redirect_uri: &str,
    auth_method: &str,
) -> Result<McpOAuthClientCredentials, String> {
    let payload = json!({
        "client_name": "Fabushi",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": auth_method,
    });
    let mut resp = http
        .post(registration_endpoint)
        .header("Accept", "application/json")
        .header("User-Agent", "Fabushi-MCP-OAuth/1.0")
        .json(&payload)
        .send()
        .await
        .map_err(|e| redact_sensitive_text(&e.to_string()))?;
    let status = resp.status();
    let bytes = read_body_bounded(&mut resp, MAX_OAUTH_META_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    let val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !status.is_success() {
        let desc = val
            .get("error_description")
            .or_else(|| val.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("registration rejected");
        return Err(format!("DCR HTTP {}: {desc}", status.as_u16()));
    }
    let client_id = val
        .get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "DCR response missing client_id".to_string())?
        .to_string();
    let client_secret = val
        .get("client_secret")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let effective_method = val
        .get("token_endpoint_auth_method")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if client_secret.is_some() {
            "client_secret_post"
        } else {
            auth_method
        })
        .to_string();
    Ok(McpOAuthClientCredentials {
        client_id,
        client_secret,
        token_endpoint_auth_method: effective_method,
        used_cimd: false,
    })
}

/// Registers an OAuth 2.1 client via RFC 7591 Dynamic Client Registration or falls back to
/// Client ID Metadata Document (CIMD) when supported by the authorization server.
pub async fn register_or_resolve_mcp_oauth_client(
    http: &reqwest::Client,
    discovered: &McpOAuthDiscoveredConfig,
    redirect_uri: &str,
    cimd_url: Option<&str>,
) -> Result<McpOAuthClientCredentials, String> {
    let mut dcr_err: Option<String> = None;
    if let Some(ref reg_ep) = discovered.registration_endpoint {
        match attempt_dcr(http, reg_ep, redirect_uri, "none").await {
            Ok(creds) => return Ok(creds),
            Err(first_err) => {
                match attempt_dcr(http, reg_ep, redirect_uri, "client_secret_post").await {
                    Ok(creds) => return Ok(creds),
                    Err(second_err) => {
                        dcr_err = Some(format!("{first_err}; retry: {second_err}"));
                    }
                }
            }
        }
    }

    if discovered.client_id_metadata_document_supported {
        if let Some(cimd) = cimd_url
            .map(str::trim)
            .filter(|s| s.starts_with("https://"))
        {
            return Ok(McpOAuthClientCredentials {
                client_id: cimd.to_string(),
                client_secret: None,
                token_endpoint_auth_method: "none".to_string(),
                used_cimd: true,
            });
        }
    }

    Err(match dcr_err {
        Some(err) => format!(
            "OAuth dynamic client registration failed ({err}) and CIMD is unavailable. Paste a Bearer token below to connect."
        ),
        None => "Authorization server does not advertise RFC 7591 registration or CIMD. Paste a Bearer token below to connect.".to_string(),
    })
}

/// Builds the browser OAuth 2.1 authorization URL with PKCE S256, state, optional scope & resource.
pub fn build_mcp_oauth_authorize_url(
    discovered: &McpOAuthDiscoveredConfig,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    pkce_challenge: &str,
    scope: Option<&str>,
) -> Result<String, String> {
    let mut url = Url::parse(&discovered.authorization_endpoint)
        .map_err(|e| format!("Invalid authorization_endpoint: {e}"))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", client_id.trim());
        q.append_pair("redirect_uri", redirect_uri.trim());
        q.append_pair("state", state.trim());
        q.append_pair("code_challenge", pkce_challenge.trim());
        q.append_pair("code_challenge_method", "S256");
        if let Some(sc) = scope
            .or(discovered.suggested_scope.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            q.append_pair("scope", sc);
        }
        if let Some(res) = discovered
            .resource
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            q.append_pair("resource", res);
        }
    }
    Ok(url.to_string())
}

fn parse_oauth_token_body(status: reqwest::StatusCode, bytes: &[u8]) -> Result<McpOAuthTokenResponse, String> {
    let text = String::from_utf8_lossy(bytes);
    let val: Value = serde_json::from_slice(bytes).unwrap_or_else(|_| {
        let mut map = serde_json::Map::new();
        for (k, v) in url::form_urlencoded::parse(text.as_bytes()) {
            map.insert(k.into_owned(), Value::String(v.into_owned()));
        }
        Value::Object(map)
    });

    if let Some(err_code) = val.get("error").and_then(Value::as_str) {
        let desc = val
            .get("error_description")
            .and_then(Value::as_str)
            .unwrap_or(err_code);
        return Err(redact_sensitive_text(&format!(
            "OAuth token error ({err_code}): {desc}"
        )));
    }
    if !status.is_success() {
        return Err(format!("OAuth token endpoint returned HTTP {}", status.as_u16()));
    }
    let access_token = val
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "OAuth token response missing access_token".to_string())?
        .to_string();
    let expires_in = val.get("expires_in").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
    });
    Ok(McpOAuthTokenResponse {
        access_token,
        refresh_token: val
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        expires_in,
        token_type: val
            .get("token_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        scope: val
            .get("scope")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// Exchanges an OAuth 2.1 authorization `code` + PKCE `code_verifier` for an access token.
pub async fn exchange_mcp_oauth_code(
    http: &reqwest::Client,
    token_endpoint: &str,
    client_creds: &McpOAuthClientCredentials,
    code: &str,
    redirect_uri: &str,
    pkce_verifier: &str,
    resource: Option<&str>,
) -> Result<McpOAuthTokenResponse, String> {
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("code", code.trim()),
        ("redirect_uri", redirect_uri.trim()),
        ("code_verifier", pkce_verifier.trim()),
    ];
    let use_basic = client_creds.token_endpoint_auth_method == "client_secret_basic"
        && client_creds.client_secret.is_some();
    if !use_basic {
        form.push(("client_id", client_creds.client_id.trim()));
        if let Some(ref sec) = client_creds.client_secret {
            form.push(("client_secret", sec.trim()));
        }
    }
    if let Some(res) = resource.map(str::trim).filter(|s| !s.is_empty()) {
        form.push(("resource", res));
    }

    let mut req = http
        .post(token_endpoint)
        .header("Accept", "application/json")
        .header("User-Agent", "Fabushi-MCP-OAuth/1.0")
        .form(&form);
    if use_basic {
        req = req.basic_auth(
            client_creds.client_id.trim(),
            client_creds.client_secret.as_deref(),
        );
    }

    let mut resp = req
        .send()
        .await
        .map_err(|e| redact_sensitive_text(&format!("Token exchange request failed: {e}")))?;
    let status = resp.status();
    let bytes = read_body_bounded(&mut resp, MAX_OAUTH_META_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    parse_oauth_token_body(status, &bytes)
}

/// Refreshes an expired MCP OAuth 2.1 access token using a stored `refresh_token`.
pub async fn refresh_mcp_oauth_token(
    http: &reqwest::Client,
    token_endpoint: &str,
    client_id: &str,
    client_secret: Option<&str>,
    refresh_token: &str,
    resource: Option<&str>,
) -> Result<McpOAuthTokenResponse, String> {
    let cid = client_id.trim();
    let sec = client_secret.map(str::trim).filter(|s| !s.is_empty());
    let res = resource.map(str::trim).filter(|s| !s.is_empty());
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token.trim()),
        ("client_id", cid),
    ];
    if let Some(s) = sec {
        form.push(("client_secret", s));
    }
    if let Some(r) = res {
        form.push(("resource", r));
    }
    let mut resp = http
        .post(token_endpoint)
        .header("Accept", "application/json")
        .header("User-Agent", "Fabushi-MCP-OAuth/1.0")
        .form(&form)
        .send()
        .await
        .map_err(|e| redact_sensitive_text(&format!("Token refresh request failed: {e}")))?;
    let mut status = resp.status();
    if matches!(status.as_u16(), 400 | 401) && sec.is_some() {
        let mut basic_form = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.trim()),
        ];
        if let Some(r) = res {
            basic_form.push(("resource", r));
        }
        if let Ok(retry_resp) = http
            .post(token_endpoint)
            .header("Accept", "application/json")
            .header("User-Agent", "Fabushi-MCP-OAuth/1.0")
            .basic_auth(cid, sec)
            .form(&basic_form)
            .send()
            .await
        {
            resp = retry_resp;
            status = resp.status();
        }
    }
    let bytes = read_body_bounded(&mut resp, MAX_OAUTH_META_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    parse_oauth_token_body(status, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc9728_www_authenticate_parameters() {
        let hdr = r#"Bearer realm="linear", resource_metadata="https://mcp.linear.app/.well-known/oauth-protected-resource", scope="read write""#;
        let parsed = parse_www_authenticate_params(hdr);
        assert_eq!(parsed.get("realm").map(String::as_str), Some("linear"));
        assert_eq!(
            parsed.get("resource_metadata").map(String::as_str),
            Some("https://mcp.linear.app/.well-known/oauth-protected-resource")
        );
        assert_eq!(parsed.get("scope").map(String::as_str), Some("read write"));
    }

    #[test]
    fn rejects_non_https_remote_oauth_endpoints_but_allows_loopback() {
        assert!(validate_oauth_endpoint_url("https://auth.example.com/token", false).is_ok());
        assert!(validate_oauth_endpoint_url("http://auth.example.com/token", true).is_err());
        assert!(validate_oauth_endpoint_url("http://127.0.0.1:8080/token", true).is_ok());
        assert!(validate_oauth_endpoint_url("https://u:p@auth.example.com/token", false).is_err());
    }
}
