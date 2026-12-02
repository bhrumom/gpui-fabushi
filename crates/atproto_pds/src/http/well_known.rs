//! Operational endpoints (`/xrpc/_health`, `/.well-known/*`, `/tls-check`, `/robots.txt`)
//! and catchall `/xrpc/{nsid}` service proxy (`pipethrough`).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde::Deserialize;
use serde_json::json;

use crate::crypto_store::build_service_did_document;
use crate::error::{PdsError, PdsResult};
use crate::jwt::extract_bearer_token;
use crate::proxy::{is_protected_method, pipethrough_request, resolve_proxy_target};
use crate::service::PdsService;

/// `GET /xrpc/_health` — executes `SELECT 1` on SQLite and returns `{"version": "..."}` or `503`.
pub async fn health(State(pds): State<PdsService>) -> PdsResult<Json<serde_json::Value>> {
    pds.store().health_check()?;
    Ok(Json(json!({
        "version": env!("CARGO_PKG_VERSION")
    })))
}

/// `GET /.well-known/atproto-did` — resolves request `Host` header to hosted account DID (`text/plain`).
pub async fn atproto_did(State(pds): State<PdsService>, headers: HeaderMap) -> PdsResult<Response> {
    let host_raw = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| PdsError::NotFound("missing Host header".to_owned()))?;
    let host = strip_port(host_raw);
    let Some(acct) = pds.get_account_by_handle(host)? else {
        return Err(PdsError::NotFound(format!("unknown handle '{host}'")));
    };
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"))],
        acct.did.as_str().to_owned(),
    )
        .into_response())
}

/// `GET /.well-known/did.json` — serves the PDS service's W3C DID Document.
pub async fn did_json(State(pds): State<PdsService>) -> Json<atproto_core::syntax::DidDocument> {
    Json(build_service_did_document(pds.config()))
}

/// `GET /.well-known/oauth-protected-resource` — RFC 9728 protected resource metadata with CORS `*`.
pub async fn oauth_protected_resource(State(pds): State<PdsService>) -> Response {
    let resource = pds.config().public_url.trim_end_matches('/');
    let body = json!({
        "resource": resource,
        "authorization_servers": [resource],
        "scopes_supported": ["atproto", "transition:generic", "transition:chat.bsky"],
        "bearer_methods_supported": ["header"],
        "resource_documentation": "https://atproto.com"
    });
    let mut resp = Json(body).into_response();
    resp.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    resp
}

#[derive(Deserialize)]
pub struct TlsCheckQuery {
    domain: Option<String>,
}

/// `GET /tls-check?domain=<host>` — Caddy `on_demand_tls` admission oracle.
pub async fn tls_check(
    State(pds): State<PdsService>,
    Query(query): Query<TlsCheckQuery>,
) -> PdsResult<Json<serde_json::Value>> {
    let domain = query
        .domain
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PdsError::InvalidRequest("missing 'domain' query parameter".to_owned()))?;
    let normalized = domain.trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty()
        || normalized.contains('/')
        || normalized.contains(':')
        || normalized.parse::<std::net::IpAddr>().is_ok()
    {
        return Err(PdsError::NotFound(format!(
            "domain '{normalized}' is not eligible for TLS issuance"
        )));
    }
    let owned_host = pds
        .config()
        .hostname
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let is_owned_subdomain_handle = pds.is_domain_in_available_user_domains(&normalized)
        && pds.get_account_by_handle(&normalized)?.is_some();
    if normalized == owned_host || is_owned_subdomain_handle {
        return Ok(Json(json!({ "success": true })));
    }
    Err(PdsError::NotFound(format!(
        "domain '{normalized}' is not hosted on this PDS"
    )))
}

/// `GET /robots.txt` — standard crawler directives for the PDS root.
pub async fn robots_txt() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"))],
        "User-agent: *\nAllow: /\n",
    )
        .into_response()
}

/// Catchall `ANY /xrpc/{nsid}` — Service Proxy (`pipethrough`) with protected-method blocking,
/// SSRF validation, ES256K service JWT minting, labeler forwarding, and Read-After-Write overlay.
pub async fn proxy_catchall(
    State(pds): State<PdsService>,
    Path(nsid): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> PdsResult<Response> {
    let norm = atproto_core::syntax::Nsid::parse(&nsid)
        .map_err(|_| PdsError::InvalidRequest(format!("invalid XRPC NSID '{nsid}'")))?
        .normalize();
    let norm_nsid = norm.as_str();
    if is_protected_method(norm_nsid) {
        return Err(PdsError::InvalidToken(format!(
            "method '{nsid}' is protected and cannot be proxied"
        )));
    }

    let proxy_header = headers
        .get("atproto-proxy")
        .and_then(|v| v.to_str().ok());

    let target = resolve_proxy_target(
        pds.config(),
        pds.http_client(),
        norm_nsid,
        proxy_header,
        |did| pds.get_did_document(did),
    )
    .await?;

    let viewer = if let Some(auth_raw) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let token = extract_bearer_token(Some(auth_raw))?;
        let auth = pds.authenticate_access_token(token)?;
        let aud = target.service_did.as_str();
        Some(pds.build_proxy_viewer_context(&auth, aud, norm_nsid)?)
    } else {
        None
    };

    pipethrough_request(
        pds.http_client(),
        &target,
        norm_nsid,
        method,
        uri.query(),
        &headers,
        body,
        viewer,
    )
    .await
}

fn strip_port(host: &str) -> &str {
    let trimmed = host.trim();
    if trimmed.starts_with('[') {
        trimmed
    } else if let Some((h, _)) = trimmed.rsplit_once(':') {
        h
    } else {
        trimmed
    }
}
