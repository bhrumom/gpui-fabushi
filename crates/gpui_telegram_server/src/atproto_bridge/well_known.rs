//! Unified ATProto discovery, well-known, `/tls-check`, `/robots.txt`, and `/xrpc/_health` handlers.

use std::net::IpAddr;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use bsky_ozone::OzoneMetadata;
use serde::Deserialize;
use serde_json::json;

use crate::routes::mcp_oauth::resolve_public_base_url;
use crate::server::AppState;

/// `GET /.well-known/did.json` — single fused W3C DID Document exposing `#atproto`,
/// `#atproto_label`, and all 5 Bluesky/ATProto services (`#atproto_pds`, `#bsky_appview`,
/// `#bsky_notif`, `#bsky_fg`, `#atproto_labeler`).
pub async fn did_json(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let public_base = resolve_public_base_url(&headers, &state);
    let doc = state.atproto.did_document(&public_base);
    (StatusCode::OK, Json(doc)).into_response()
}

/// `GET /.well-known/ozone-metadata.json` — labeler discovery metadata matching `#atproto_label`.
pub async fn ozone_metadata(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let public_base = resolve_public_base_url(&headers, &state);
    let public_key = state
        .atproto
        .ozone
        .config()
        .label_signing_key
        .verifying_key()
        .to_multikey();
    let meta = OzoneMetadata {
        did: state.atproto.service_did.clone(),
        url: public_base.trim_end_matches('/').to_owned(),
        public_key,
    };
    (StatusCode::OK, Json(meta)).into_response()
}

fn strip_host_port(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(bracketed) = trimmed.strip_prefix('[') {
        if let Some((ip, _)) = bracketed.split_once(']') {
            return ip;
        }
        return trimmed;
    }
    if let Some((host, port)) = trimmed.rsplit_once(':')
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
    {
        return host;
    }
    trimmed
}

fn is_raw_origin_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    lower == "133.77.46.34.bc.googleusercontent.com"
        || lower == "34.46.77.133"
        || lower.parse::<IpAddr>().is_ok()
}

/// `GET /.well-known/atproto-did` — resolves account DID from `Host` (falling back to
/// `X-Forwarded-Host` when proxied behind Cloudflare Worker / GCP origin rDNS).
pub async fn atproto_did(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let host_candidate = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(strip_host_port)
        .filter(|s| !s.is_empty());

    let forwarded_candidate = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(strip_host_port)
        .filter(|s| !s.is_empty());

    if let Some(host) = host_candidate
        && !is_raw_origin_host(host)
        && let Ok(Some(acct)) = state.atproto.pds.get_account_by_handle(host)
    {
        return (
            StatusCode::OK,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )],
            acct.did.as_str().to_owned(),
        )
            .into_response();
    }

    if let Some(fwd) = forwarded_candidate
        && let Ok(Some(acct)) = state.atproto.pds.get_account_by_handle(fwd)
    {
        return (
            StatusCode::OK,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )],
            acct.did.as_str().to_owned(),
        )
            .into_response();
    }

    if let Some(host) = host_candidate
        && let Ok(Some(acct)) = state.atproto.pds.get_account_by_handle(host)
    {
        return (
            StatusCode::OK,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )],
            acct.did.as_str().to_owned(),
        )
            .into_response();
    }

    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": "NotFound",
            "message": "no hosted ATProto account matches requested Host"
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct TlsCheckQuery {
    pub domain: Option<String>,
}

/// `GET /tls-check?domain=<d>` — Caddy `on_demand_tls` admission check accepting only the
/// server's configured DNS hostname and hosted PDS handles, rejecting bare IPs and foreign domains.
pub async fn tls_check(
    State(state): State<Arc<AppState>>,
    Query(query): Query<TlsCheckQuery>,
) -> Response {
    let Some(raw) = query
        .domain
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "InvalidRequest",
                "message": "missing 'domain' query parameter"
            })),
        )
            .into_response();
    };

    let normalized = raw.trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty()
        || normalized.contains('/')
        || normalized.contains(':')
        || normalized.parse::<IpAddr>().is_ok()
    {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "NotFound",
                "message": format!("domain '{normalized}' is not eligible for TLS issuance")
            })),
        )
            .into_response();
    }

    let owned_host = state
        .atproto
        .pds
        .config()
        .hostname
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let is_hosted_owned_subdomain = state
        .atproto
        .pds
        .is_domain_in_available_user_domains(&normalized)
        && state
            .atproto
            .pds
            .get_account_by_handle(&normalized)
            .ok()
            .flatten()
            .is_some();

    if normalized == owned_host || is_hosted_owned_subdomain {
        return (StatusCode::OK, Json(json!({ "success": true }))).into_response();
    }

    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": "NotFound",
            "message": format!("domain '{normalized}' is not hosted on this server")
        })),
    )
        .into_response()
}

/// `GET /xrpc/_health` and `GET /_health` — unified ATProto stack health probe.
pub async fn xrpc_health(State(state): State<Arc<AppState>>) -> Response {
    let pds_ok = state.atproto.pds.store().health_check().is_ok();
    let relay_ok = state.atproto.relay.store().health_check().is_ok();
    let appview_ok = state.atproto.appview.store().get_actor("").is_ok();
    let feedgen_ok = state.atproto.feedgen.store().list_custom_feeds().is_ok();
    let ozone_ok = state.atproto.ozone.store().list_members(1, None).is_ok();

    if pds_ok && relay_ok && appview_ok && feedgen_ok && ozone_ok {
        (
            StatusCode::OK,
            Json(json!({
                "version": env!("CARGO_PKG_VERSION")
            })),
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "ServiceUnavailable",
                "message": "one or more ATProto subsystems failed health probe",
                "checks": {
                    "pds": pds_ok,
                    "relay": relay_ok,
                    "appview": appview_ok,
                    "feedgen": feedgen_ok,
                    "ozone": ozone_ok,
                }
            })),
        )
            .into_response()
    }
}

/// `GET /robots.txt` — standard crawler directives.
pub async fn robots_txt() -> Response {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        )],
        "User-agent: *\nAllow: /\n",
    )
        .into_response()
}
