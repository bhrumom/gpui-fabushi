//! Same-origin HTTPS reverse proxy from `gpui_telegram_server` to the local
//! `fabushi_miniapp_server` daemon (`FABUSHI_MINIAPP_UPSTREAM_URL`, default
//! `http://127.0.0.1:18090`).
//!
//! Security & reliability guarantees:
//! - Upstream target is strictly host-configured (env `FABUSHI_MINIAPP_UPSTREAM_URL`,
//!   never LLM/request-controlled) with redirects disabled (`.redirect(Policy::none())`)
//!   and system proxies bypassed (`.no_proxy()`).
//! - All upstream responses are read via bounded chunk streaming (16 MiB cap) to prevent OOM.
//! - If the local `fabushi_miniapp_server` daemon is temporarily unavailable or restarting,
//!   static flagship assets (`hosted_bundle.html`, `app.wasm`, textures/CSV/JSON, and
//!   `/.well-known/fabushi-miniapp.json`) degrade gracefully to the compiled-in flagship bundle.

use crate::server::AppState;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Json, Response};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const DEFAULT_FABUSHI_MINIAPP_UPSTREAM_URL: &str = "http://127.0.0.1:18090";
pub const MAX_PROXY_REQUEST_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_PROXY_RESPONSE_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_FLAGSHIP_HTML_BYTES: usize = 4 * 1024 * 1024;

const ALLOWED_FORWARD_REQ_HEADERS: &[&str] = &[
    "accept",
    "accept-language",
    "authorization",
    "cache-control",
    "content-type",
    "if-modified-since",
    "if-none-match",
    "origin",
    "user-agent",
    "x-fabushi-bot-token",
    "x-fabushi-display-name",
    "x-fabushi-forwarded-proto",
    "x-fabushi-init-data",
    "x-fabushi-user-id",
    "x-fabushi-username",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-requested-with",
    "x-telegram-init-data",
];

const ALLOWED_FORWARD_RESP_HEADERS: &[&str] = &[
    "access-control-allow-headers",
    "access-control-allow-methods",
    "access-control-allow-origin",
    "access-control-expose-headers",
    "cache-control",
    "content-type",
    "etag",
    "last-modified",
    "vary",
    "x-content-type-options",
];

pub fn normalize_upstream_base_url(raw: Option<&str>) -> String {
    if let Some(candidate) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(parsed) = url::Url::parse(candidate) {
            if matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some() {
                return candidate.trim_end_matches('/').to_string();
            }
        }
    }
    DEFAULT_FABUSHI_MINIAPP_UPSTREAM_URL.to_string()
}

pub fn resolve_fabushi_miniapp_upstream_url() -> String {
    let env_val = std::env::var("FABUSHI_MINIAPP_UPSTREAM_URL").ok();
    normalize_upstream_base_url(env_val.as_deref())
}

fn proxy_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build fabushi miniapp reverse proxy reqwest client")
    })
}

fn flagship_html_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build fabushi miniapp flagship html reqwest client")
    })
}

fn cached_flagship_payload() -> &'static BTreeMap<String, Vec<u8>> {
    static PAYLOAD: OnceLock<BTreeMap<String, Vec<u8>>> = OnceLock::new();
    PAYLOAD.get_or_init(fabushi_miniapp::flagship_fapp::flagship_payload_files)
}

/// Reconstructs the single-file online `hosted_bundle.html` from the compiled-in flagship `.fapp`
/// payload (`ui/web/index.html` + `ui/web/app.js`) as a zero-downtime fallback when the local
/// `fabushi_miniapp_server` daemon is unavailable.
pub fn embedded_flagship_hosted_html() -> &'static str {
    static CACHED_HTML: OnceLock<String> = OnceLock::new();
    CACHED_HTML.get_or_init(|| {
        let files = cached_flagship_payload();
        let index = files
            .get("ui/web/index.html")
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or("");
        if let Some(app_js) = files
            .get("ui/web/app.js")
            .and_then(|b| std::str::from_utf8(b).ok())
        {
            let tag = "<script src=\"/ui/web/app.js\"></script>";
            if index.contains(tag) {
                let inline = format!("<script>\n{app_js}\n</script>");
                return index.replacen(tag, &inline, 1);
            }
        }
        index.to_string()
    })
}

pub fn embedded_flagship_asset(subpath: &str) -> Option<(&'static [u8], &'static str)> {
    let trimmed = subpath.trim().trim_start_matches('/');
    let files = cached_flagship_payload();
    let (key, mime) = match trimmed {
        "app.wasm" => ("logic/plugin.wasm", "application/wasm"),
        "assets/earth_texture.jpg" => ("assets/earth_texture.jpg", "image/jpeg"),
        "assets/home_world_lightfield.webp" | "assets/images/home_world_lightfield.webp" => {
            ("assets/home_world_lightfield.webp", "image/webp")
        }
        "assets/zen_room_backdrop_2d.webp" | "assets/images/zen_room_backdrop_2d.webp" => {
            ("assets/zen_room_backdrop_2d.webp", "image/webp")
        }
        "assets/concap.csv" | "assets/data/concap.csv" => {
            ("assets/concap.csv", "text/csv; charset=utf-8")
        }
        "assets/r2-files-list.json" | "assets/data/r2-files-list.json" => {
            ("assets/r2-files-list.json", "application/json")
        }
        "assets/icon.svg" => ("assets/icon.svg", "image/svg+xml"),
        _ => return None,
    };
    files.get(key).map(|bytes| (bytes.as_slice(), mime))
}

pub fn is_safe_proxy_subpath(subpath: &str) -> bool {
    if subpath.is_empty()
        || subpath.starts_with('/')
        || subpath.contains('\\')
        || subpath.contains('\0')
        || subpath.chars().any(char::is_control)
    {
        return false;
    }
    for segment in subpath.split('/') {
        if segment == ".." || segment == "." {
            return false;
        }
    }
    true
}

fn infer_public_origin_headers(req_headers: &HeaderMap, public_base_url: &str) -> (String, Option<String>) {
    let proto = req_headers
        .get("x-fabushi-forwarded-proto")
        .or_else(|| req_headers.get("x-forwarded-proto"))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|s| s.eq_ignore_ascii_case("https") || s.eq_ignore_ascii_case("http"))
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| {
            if public_base_url.trim().to_ascii_lowercase().starts_with("https://") {
                "https".to_string()
            } else {
                "http".to_string()
            }
        });

    let host = req_headers
        .get("x-forwarded-host")
        .or_else(|| req_headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            url::Url::parse(public_base_url)
                .ok()
                .and_then(|u| match (u.host_str(), u.port()) {
                    (Some(h), Some(p)) => Some(format!("{h}:{p}")),
                    (Some(h), None) => Some(h.to_string()),
                    _ => None,
                })
        });
    (proto, host)
}

async fn read_bounded_reqwest_body(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(format!(
                "upstream response body exceeds max limit ({len} > {max_bytes} bytes)"
            ));
        }
    }
    let initial_cap = resp
        .content_length()
        .map(|n| (n as usize).min(max_bytes).min(256 * 1024))
        .unwrap_or(0);
    let mut out = Vec::with_capacity(initial_cap);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("read upstream response chunk: {e}"))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!(
                "upstream response body exceeded max limit ({max_bytes} bytes)"
            ));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Forwards an HTTP request to `upstream_base + path_and_query` with strict header allowlisting
/// and bounded response buffering.
pub async fn forward_to_upstream(
    upstream_base: &str,
    method: Method,
    path_and_query: &str,
    req_headers: &HeaderMap,
    body: Bytes,
    public_base_url: &str,
) -> Result<Response, String> {
    forward_to_upstream_with_limit(
        upstream_base,
        method,
        path_and_query,
        req_headers,
        body,
        public_base_url,
        MAX_PROXY_RESPONSE_BODY_BYTES,
    )
    .await
}

async fn forward_to_upstream_with_limit(
    upstream_base: &str,
    method: Method,
    path_and_query: &str,
    req_headers: &HeaderMap,
    body: Bytes,
    public_base_url: &str,
    max_response_bytes: usize,
) -> Result<Response, String> {
    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .map_err(|e| format!("invalid HTTP method: {e}"))?;
    let target_url = format!("{}{}", upstream_base.trim_end_matches('/'), path_and_query);
    let mut builder = proxy_http_client().request(req_method, &target_url);

    let mut has_forwarded_proto = false;
    let mut has_forwarded_host = false;
    for (name, value) in req_headers {
        let lower = name.as_str().to_ascii_lowercase();
        if !ALLOWED_FORWARD_REQ_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if lower == "x-forwarded-proto" {
            has_forwarded_proto = true;
        } else if lower == "x-forwarded-host" {
            has_forwarded_host = true;
        }
        builder = builder.header(name.as_str(), value.as_bytes());
    }
    let (inferred_proto, inferred_host) = infer_public_origin_headers(req_headers, public_base_url);
    if !has_forwarded_proto {
        builder = builder.header("x-forwarded-proto", inferred_proto.as_str());
    }
    if !has_forwarded_host {
        if let Some(host) = inferred_host {
            builder = builder.header("x-forwarded-host", host);
        }
    }
    if !body.is_empty() {
        builder = builder.body(body);
    }

    let upstream = builder
        .send()
        .await
        .map_err(|e| format!("upstream request to {target_url} failed: {e}"))?;
    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut resp_headers = HeaderMap::new();
    for (name, value) in upstream.headers() {
        let lower = name.as_str().to_ascii_lowercase();
        if !ALLOWED_FORWARD_RESP_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(name.as_str().as_bytes()),
            HeaderValue::from_bytes(value.as_bytes()),
        ) {
            resp_headers.append(hn, hv);
        }
    }
    let resp_bytes = read_bounded_reqwest_body(upstream, max_response_bytes).await?;

    let mut out = Response::builder().status(status);
    if let Some(hdrs) = out.headers_mut() {
        *hdrs = resp_headers;
    }
    out.body(Body::from(resp_bytes))
        .map_err(|e| format!("build proxy response: {e}"))
}

/// Fetches the live flagship `hosted_bundle.html` from the local `fabushi_miniapp_server`
/// daemon (`GET {upstream}/`), falling back seamlessly to the compiled-in flagship bundle HTML
/// if upstream is unreachable, slow, or returns a non-200 response.
pub async fn fetch_flagship_index_html_with_fallback(
    upstream_base: &str,
    req_headers: &HeaderMap,
    public_base_url: &str,
) -> String {
    let target_url = format!("{}/", upstream_base.trim_end_matches('/'));
    let (proto, host_opt) = infer_public_origin_headers(req_headers, public_base_url);
    let mut req = flagship_html_http_client()
        .get(&target_url)
        .header("accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8")
        .header("x-forwarded-proto", proto);
    if let Some(host) = host_opt {
        req = req.header("x-forwarded-host", host);
    }
    if let Ok(resp) = req.send().await {
        if resp.status().is_success() {
            if let Ok(bytes) = read_bounded_reqwest_body(resp, MAX_FLAGSHIP_HTML_BYTES).await {
                if let Ok(html) = String::from_utf8(bytes) {
                    let prefix_lc = html
                        .chars()
                        .take(256)
                        .collect::<String>()
                        .to_ascii_lowercase();
                    if prefix_lc.contains("<!doctype html") || prefix_lc.contains("<html") {
                        return html;
                    }
                }
            }
        }
    }
    embedded_flagship_hosted_html().to_string()
}

fn build_public_origin(req_headers: &HeaderMap, public_base_url: &str) -> String {
    let (proto, host_opt) = infer_public_origin_headers(req_headers, public_base_url);
    if let Some(host) = host_opt {
        return format!("{proto}://{host}");
    }
    public_base_url.trim_end_matches('/').to_string()
}

/// GET /.well-known/fabushi-miniapp.json
pub async fn proxy_well_known_manifest(
    State(state): State<Arc<AppState>>,
    req_headers: HeaderMap,
    uri: Uri,
) -> Response {
    let upstream = resolve_fabushi_miniapp_upstream_url();
    let public_base = state.config.normalized_public_base_url();
    let pq = match uri.query() {
        Some(q) if !q.is_empty() => format!("/.well-known/fabushi-miniapp.json?{q}"),
        _ => "/.well-known/fabushi-miniapp.json".to_string(),
    };
    if let Ok(resp) = forward_to_upstream(
        &upstream,
        Method::GET,
        &pq,
        &req_headers,
        Bytes::new(),
        public_base,
    )
    .await
    {
        return resp;
    }

    let origin = build_public_origin(&req_headers, public_base);
    let manifest = fabushi_miniapp::fabushi_miniapp_capability_manifest(Some(&origin));
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "public, max-age=300")],
        Json(manifest),
    )
        .into_response()
}

/// ANY /api/v1/fabushi-miniapp/{*path}
pub async fn proxy_api_path(
    State(state): State<Arc<AppState>>,
    method: Method,
    Path(subpath): Path<String>,
    req_headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    let clean_subpath = subpath.trim_start_matches('/');
    if !is_safe_proxy_subpath(clean_subpath) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_miniapp_proxy_path",
                "message": "Invalid /api/v1/fabushi-miniapp subpath"
            })),
        )
            .into_response();
    }
    let upstream = resolve_fabushi_miniapp_upstream_url();
    let public_base = state.config.normalized_public_base_url();
    let pq = match uri.query() {
        Some(q) if !q.is_empty() => format!("/api/v1/fabushi-miniapp/{clean_subpath}?{q}"),
        _ => format!("/api/v1/fabushi-miniapp/{clean_subpath}"),
    };

    match forward_to_upstream(
        &upstream,
        method.clone(),
        &pq,
        &req_headers,
        body,
        public_base,
    )
    .await
    {
        Ok(resp) => resp,
        Err(err) => {
            if method == Method::OPTIONS {
                return (
                    StatusCode::NO_CONTENT,
                    [
                        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
                        (
                            header::ACCESS_CONTROL_ALLOW_METHODS,
                            "GET,POST,PUT,PATCH,DELETE,HEAD,OPTIONS",
                        ),
                        (header::ACCESS_CONTROL_ALLOW_HEADERS, "*"),
                    ],
                )
                    .into_response();
            }
            if method == Method::GET || method == Method::HEAD {
                if clean_subpath == "manifest.json" {
                    let origin = build_public_origin(&req_headers, public_base);
                    let manifest =
                        fabushi_miniapp::fabushi_miniapp_capability_manifest(Some(&origin));
                    return (
                        StatusCode::OK,
                        [(header::CACHE_CONTROL, "public, max-age=300")],
                        Json(manifest),
                    )
                        .into_response();
                }
                if let Some((bytes, mime)) = embedded_flagship_asset(clean_subpath) {
                    let resp_body = if method == Method::HEAD {
                        Body::empty()
                    } else {
                        Body::from(bytes)
                    };
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, mime)
                        .header(header::CACHE_CONTROL, "public, max-age=300")
                        .body(resp_body)
                        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
                }
            }
            tracing::warn!(
                subpath = %clean_subpath,
                error = %err,
                "fabushi_miniapp reverse proxy upstream unavailable"
            );
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": "fabushi_miniapp_upstream_unavailable",
                    "message": "Local fabushi_miniapp_server upstream is currently unavailable"
                })),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::{get, post};

    #[test]
    fn embedded_flagship_html_and_assets_resolve_cleanly() {
        let html = embedded_flagship_hosted_html();
        assert!(html.contains("<!DOCTYPE html>"));
        assert!(html.contains("com.fabushi.global-dharma"));
        assert!(html.contains("/api/v1/fabushi-miniapp/app.wasm"));
        assert!(
            !html.contains("<script src=\"/ui/web/app.js\"></script>"),
            "embedded single-file fallback HTML must inline ui/web/app.js"
        );

        let (wasm, wasm_mime) = embedded_flagship_asset("app.wasm").expect("embedded app.wasm");
        assert_eq!(wasm_mime, "application/wasm");
        assert!(wasm.starts_with(b"\0asm\x01\0\0\0"));

        let (earth, earth_mime) =
            embedded_flagship_asset("assets/earth_texture.jpg").expect("earth texture");
        assert_eq!(earth_mime, "image/jpeg");
        assert!(!earth.is_empty());

        assert!(embedded_flagship_asset("assets/does-not-exist.bin").is_none());
    }

    #[test]
    fn upstream_normalization_and_subpath_validation_enforce_safety() {
        assert_eq!(
            normalize_upstream_base_url(None),
            DEFAULT_FABUSHI_MINIAPP_UPSTREAM_URL
        );
        assert_eq!(
            normalize_upstream_base_url(Some("http://127.0.0.1:19090///")),
            "http://127.0.0.1:19090"
        );
        assert_eq!(
            normalize_upstream_base_url(Some("ftp://bad.example")),
            DEFAULT_FABUSHI_MINIAPP_UPSTREAM_URL
        );

        assert!(is_safe_proxy_subpath("app.wasm"));
        assert!(is_safe_proxy_subpath("assets/earth_texture.jpg"));
        assert!(is_safe_proxy_subpath("practice/record/42"));
        assert!(!is_safe_proxy_subpath(""));
        assert!(!is_safe_proxy_subpath("../secret"));
        assert!(!is_safe_proxy_subpath("assets/../../etc/passwd"));
        assert!(!is_safe_proxy_subpath("assets\\evil.jpg"));
        assert!(!is_safe_proxy_subpath("bad\0path"));
    }

    #[tokio::test]
    async fn forward_to_upstream_proxies_query_headers_body_and_enforces_response_bound() {
        let mock_router = Router::new()
            .route(
                "/api/v1/fabushi-miniapp/bootstrap",
                get(|headers: HeaderMap, uri: Uri| async move {
                    let init_hdr = headers
                        .get("x-telegram-init-data")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let fwd_proto = headers
                        .get("x-forwarded-proto")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    Json(json!({
                        "ok": true,
                        "query": uri.query().unwrap_or(""),
                        "init_data": init_hdr,
                        "proto": fwd_proto,
                    }))
                }),
            )
            .route(
                "/api/v1/fabushi-miniapp/transfer",
                post(|body: Bytes| async move {
                    let val: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                    (StatusCode::CREATED, Json(json!({ "echo": val })))
                }),
            )
            .route(
                "/api/v1/fabushi-miniapp/oversized",
                get(|| async move { vec![b'x'; 2048] }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock upstream");
        let addr = listener.local_addr().expect("local addr");
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_router).await;
        });
        let upstream_base = format!("http://{addr}");

        let mut req_headers = HeaderMap::new();
        req_headers.insert("x-telegram-init-data", HeaderValue::from_static("auth_date=1"));
        req_headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        let get_resp = forward_to_upstream(
            &upstream_base,
            Method::GET,
            "/api/v1/fabushi-miniapp/bootstrap?tab=zen",
            &req_headers,
            Bytes::new(),
            "https://connect.ombhrum.com",
        )
        .await
        .expect("GET proxy succeeds");
        assert_eq!(get_resp.status(), StatusCode::OK);
        let get_bytes = axum::body::to_bytes(get_resp.into_body(), 1024 * 1024)
            .await
            .expect("read get body");
        let get_json: serde_json::Value = serde_json::from_slice(&get_bytes).expect("parse json");
        assert_eq!(get_json["query"], "tab=zen");
        assert_eq!(get_json["init_data"], "auth_date=1");
        assert_eq!(get_json["proto"], "https");

        let mut post_headers = HeaderMap::new();
        post_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let post_resp = forward_to_upstream(
            &upstream_base,
            Method::POST,
            "/api/v1/fabushi-miniapp/transfer",
            &post_headers,
            Bytes::from_static(r#"{"sutra":"心经"}"#.as_bytes()),
            "https://connect.ombhrum.com",
        )
        .await
        .expect("POST proxy succeeds");
        assert_eq!(post_resp.status(), StatusCode::CREATED);
        let post_bytes = axum::body::to_bytes(post_resp.into_body(), 1024 * 1024)
            .await
            .expect("read post body");
        let post_json: serde_json::Value = serde_json::from_slice(&post_bytes).expect("parse json");
        assert_eq!(post_json["echo"]["sutra"], "心经");

        let too_large = forward_to_upstream_with_limit(
            &upstream_base,
            Method::GET,
            "/api/v1/fabushi-miniapp/oversized",
            &HeaderMap::new(),
            Bytes::new(),
            "https://connect.ombhrum.com",
            512,
        )
        .await;
        assert!(too_large.is_err(), "bounded reader must reject oversized responses");

        server_task.abort();
    }

    #[tokio::test]
    async fn forward_to_upstream_forwards_fabushi_agent_action_auth_headers() {
        let mock_router = Router::new().route(
            "/api/v1/fabushi-miniapp/agent-action",
            post(|headers: HeaderMap, body: Bytes| async move {
                let get_hdr = |name: &str| {
                    headers
                        .get(name)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string()
                };
                let parsed: serde_json::Value =
                    serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                Json(json!({
                    "ok": true,
                    "bot_token": get_hdr("x-fabushi-bot-token"),
                    "user_id": get_hdr("x-fabushi-user-id"),
                    "username": get_hdr("x-fabushi-username"),
                    "display_name": get_hdr("x-fabushi-display-name"),
                    "disallowed": get_hdr("x-disallowed-secret"),
                    "tool_name": parsed["tool_name"],
                }))
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock agent-action upstream");
        let addr = listener.local_addr().expect("local addr");
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_router).await;
        });
        let upstream_base = format!("http://{addr}");

        let mut req_headers = HeaderMap::new();
        req_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        req_headers.insert(
            "x-fabushi-bot-token",
            HeaderValue::from_static("bot_secret_token_42"),
        );
        req_headers.insert("x-fabushi-user-id", HeaderValue::from_static("9001"));
        req_headers.insert(
            "x-fabushi-username",
            HeaderValue::from_static("dharma_practitioner"),
        );
        req_headers.insert(
            "x-fabushi-display-name",
            HeaderValue::from_static("Fabushi Tester"),
        );
        req_headers.insert(
            "x-disallowed-secret",
            HeaderValue::from_static("must-not-forward"),
        );

        let resp = forward_to_upstream(
            &upstream_base,
            Method::POST,
            "/api/v1/fabushi-miniapp/agent-action",
            &req_headers,
            Bytes::from_static(br#"{"tool_name":"fabushi_send_dharma","arguments":{}}"#),
            "https://connect.ombhrum.com",
        )
        .await
        .expect("agent-action proxy succeeds");
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .expect("read response body");
        let body_json: serde_json::Value = serde_json::from_slice(&bytes).expect("parse json");
        assert_eq!(body_json["ok"], true);
        assert_eq!(body_json["bot_token"], "bot_secret_token_42");
        assert_eq!(body_json["user_id"], "9001");
        assert_eq!(body_json["username"], "dharma_practitioner");
        assert_eq!(body_json["display_name"], "Fabushi Tester");
        assert_eq!(body_json["disallowed"], "");
        assert_eq!(body_json["tool_name"], "fabushi_send_dharma");

        server_task.abort();
    }
}
