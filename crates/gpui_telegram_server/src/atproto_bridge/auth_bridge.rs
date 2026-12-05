//! Three-layer `/xrpc/*` middleware stack for `gpui_telegram_server`:
//! 1. `atproto_proxy_and_ssrf_middleware` — protected-method blocking, header validation,
//!    zero-hop local short-circuit, and strict SSRF-guarded external pipethrough.
//! 2. `atproto_legacy_auth_bridge_middleware` — bridges legacy human sessions, owner-verified
//!    `X-Community-Actor-Id` bot acting, and `Authorization: Bot <token>` into real PDS `at+jwt`.
//! 3. `xrpc_json_error_normalizer_and_post_write_sync_middleware` — synchronous post-write
//!    PDS -> Relay -> AppView/FeedGen/Ozone/AutoMod flush & ATProto JSON error normalization.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use atproto_core::syntax::{Did, DidDocument, Nsid, RecordKey};
use atproto_pds::jwt::{SCOPE_ACCESS, SCOPE_APP_PASS, extract_bearer_token, issue_access_jwt};
use atproto_pds::proxy::{
    LocalRepoRecord, ProxyViewerContext, ResolvedProxyTarget, is_protected_method,
    parse_atproto_proxy_header, pipethrough_request, validate_outbound_url,
    validate_resolved_host_ssrf,
};
use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Response};
use chrono::Utc;
use gpui_telegram_core::types::UserId;
use parking_lot::RwLock;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::identity::{ensure_bot_atproto_identity, ensure_human_atproto_identity};
use crate::auth::session_manager::SessionManager;
use crate::auth::session_store::{PersistentSessionStore, TokenVerifyOutcome};
use crate::routes::community::auth::HEADER_COMMUNITY_ACTOR_ID;
use crate::server::AppState;

const LOCAL_PROXY_SERVICES: [&str; 5] = [
    "bsky_appview",
    "bsky_notif",
    "bsky_fg",
    "atproto_labeler",
    "atproto_pds",
];

const PDS_WRITE_PATHS: [&str; 12] = [
    "/xrpc/com.atproto.repo.createRecord",
    "/xrpc/com.atproto.repo.putRecord",
    "/xrpc/com.atproto.repo.deleteRecord",
    "/xrpc/com.atproto.repo.applyWrites",
    "/xrpc/com.atproto.repo.importRepo",
    "/xrpc/com.atproto.server.createAccount",
    "/xrpc/com.atproto.server.activateAccount",
    "/xrpc/com.atproto.server.deactivateAccount",
    "/xrpc/com.atproto.server.deleteAccount",
    "/xrpc/com.atproto.admin.updateSubjectStatus",
    "/xrpc/com.atproto.admin.deleteAccount",
    "/xrpc/com.atproto.identity.updateHandle",
];

const MAX_NORMALIZED_ERR_BODY: usize = 64 * 1024;
const MAX_AUTH_CACHE_ENTRIES: usize = 4096;
const AUTH_CACHE_REFRESH_MARGIN_SECS: i64 = 300;

#[derive(Clone)]
struct CachedMintedJwt {
    token: String,
    jti: String,
    exp: i64,
}

/// Bounded in-memory cache mapping `(token_hash, target_did, scope)` -> minted PDS `at+jwt`.
#[derive(Default)]
pub struct AuthBridgeCache {
    entries: RwLock<HashMap<(String, String, String), CachedMintedJwt>>,
}

impl AuthBridgeCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn get_valid(
        &self,
        key: &(String, String, String),
        pds: &atproto_pds::PdsService,
        now_secs: i64,
    ) -> Option<String> {
        let cached = self.entries.read().get(key).cloned()?;
        if cached.exp <= now_secs + AUTH_CACHE_REFRESH_MARGIN_SECS {
            return None;
        }
        if let Ok(Some(sess)) = pds.store().get_session(&cached.jti)
            && !sess.revoked
            && sess.expires_at > now_secs + AUTH_CACHE_REFRESH_MARGIN_SECS
        {
            return Some(cached.token);
        }
        None
    }

    fn insert(&self, key: (String, String, String), entry: CachedMintedJwt, now_secs: i64) {
        let mut guard = self.entries.write();
        if guard.len() >= MAX_AUTH_CACHE_ENTRIES {
            guard.retain(|_, v| v.exp > now_secs);
            if guard.len() >= MAX_AUTH_CACHE_ENTRIES {
                guard.clear();
            }
        }
        guard.insert(key, entry);
    }
}

fn xrpc_err(status: StatusCode, error: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({
            "error": error,
            "message": message.into(),
        })),
    )
        .into_response()
}

/// Verifies a legacy human session token against `PersistentSessionStore` / `SessionManager`.
pub fn verify_legacy_human_session(
    session_store: &PersistentSessionStore,
    session_manager: &SessionManager,
    token: &str,
) -> Option<UserId> {
    match session_store.verify_token_with_status(token) {
        Ok(TokenVerifyOutcome::Valid(rec)) => Some(UserId(rec.user_id)),
        Ok(TokenVerifyOutcome::Rejected) | Err(_) => None,
        Ok(TokenVerifyOutcome::NotFound) => {
            session_manager.verify_token(token).map(|sess| sess.user_id)
        }
    }
}

fn hash_token_hex(raw: &str) -> String {
    let digest = Sha256::digest(raw.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Middleware 1 (outermost on `/xrpc/*`): enforces protected-method blocking, `atproto-proxy`
/// syntax, local zero-hop short-circuit, and strict SSRF-guarded external pipethrough.
pub async fn atproto_proxy_and_ssrf_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let Some(proxy_raw) = req
        .headers()
        .get("atproto-proxy")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
    else {
        return next.run(req).await;
    };

    let nsid = req
        .uri()
        .path()
        .strip_prefix("/xrpc/")
        .unwrap_or_default()
        .to_owned();

    let norm = match Nsid::parse(&nsid) {
        Ok(parsed) => parsed.normalize(),
        Err(_) => {
            return xrpc_err(
                StatusCode::BAD_REQUEST,
                "InvalidRequest",
                format!("invalid XRPC NSID '{nsid}'"),
            );
        }
    };
    let norm_nsid = norm.as_str();

    if is_protected_method(norm_nsid) {
        return xrpc_err(
            StatusCode::UNAUTHORIZED,
            "InvalidToken",
            format!("cannot proxy protected method '{nsid}'"),
        );
    }

    let (target_did, service_id) = match parse_atproto_proxy_header(&proxy_raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            return xrpc_err(StatusCode::BAD_REQUEST, "InvalidRequest", err.to_string());
        }
    };

    if target_did == state.atproto.service_did
        && LOCAL_PROXY_SERVICES.contains(&service_id.as_str())
    {
        return next.run(req).await;
    }

    execute_external_proxy(&state, req, norm_nsid, &target_did, &service_id).await
}

fn check_strict_did_web_ssrf(target_did: &Did) -> Result<(), String> {
    if !target_did.is_web() {
        return Ok(());
    }
    let did_url = target_did
        .web_resolution_url(false)
        .map_err(|e| format!("blocked proxy target '{target_did}': {e}"))?;
    let parsed = validate_outbound_url(&did_url, false)
        .map_err(|e| format!("blocked proxy target '{target_did}': {e}"))?;
    if let Some(host) = parsed.host_str()
        && host.parse::<IpAddr>().is_ok()
    {
        return Err(format!(
            "blocked proxy target '{target_did}': bare IP literal host not allowed"
        ));
    }
    Ok(())
}

async fn execute_external_proxy(
    state: &AppState,
    req: Request,
    nsid: &str,
    target_did: &Did,
    service_id: &str,
) -> Response {
    let norm = match Nsid::parse(nsid) {
        Ok(parsed) => parsed.normalize(),
        Err(_) => {
            return xrpc_err(
                StatusCode::BAD_REQUEST,
                "InvalidRequest",
                format!("invalid XRPC NSID '{nsid}'"),
            );
        }
    };
    let norm_nsid = norm.as_str();
    if is_protected_method(norm_nsid) {
        return xrpc_err(
            StatusCode::UNAUTHORIZED,
            "InvalidToken",
            format!("cannot proxy protected method '{nsid}'"),
        );
    }
    let pds = &state.atproto.pds;
    let key = format!("{target_did}#{service_id}");
    let whitelisted = pds.config().local_service_endpoints.get(&key).cloned();

    let endpoint_url = if let Some(override_url) = whitelisted {
        match validate_outbound_url(&override_url, pds.config().dev_mode) {
            Ok(u) => u,
            Err(err) => {
                return xrpc_err(StatusCode::BAD_REQUEST, "InvalidRequest", err.to_string());
            }
        }
    } else {
        if let Err(msg) = check_strict_did_web_ssrf(target_did) {
            return xrpc_err(StatusCode::BAD_REQUEST, "InvalidRequest", msg);
        }

        let endpoint_str = if let Ok(Some(doc)) = pds.get_did_document(target_did) {
            match doc.service_endpoint(service_id, None) {
                Some(ep) => ep.to_owned(),
                None => {
                    return xrpc_err(
                        StatusCode::BAD_REQUEST,
                        "InvalidRequest",
                        format!("service '#{service_id}' not found in DID document '{target_did}'"),
                    );
                }
            }
        } else if target_did.is_web() {
            let did_url = match target_did.web_resolution_url(false) {
                Ok(u) => u,
                Err(e) => {
                    return xrpc_err(
                        StatusCode::BAD_REQUEST,
                        "InvalidRequest",
                        format!("blocked proxy target: {e}"),
                    );
                }
            };
            let validated_did_url = match validate_outbound_url(&did_url, false) {
                Ok(u) => u,
                Err(e) => {
                    return xrpc_err(
                        StatusCode::BAD_REQUEST,
                        "InvalidRequest",
                        format!("blocked proxy target: {e}"),
                    );
                }
            };
            if let Err(e) = validate_resolved_host_ssrf(&validated_did_url, false).await {
                return xrpc_err(
                    StatusCode::BAD_REQUEST,
                    "InvalidRequest",
                    format!("blocked proxy target: {e}"),
                );
            }
            let resp = match pds
                .http_client()
                .get(validated_did_url)
                .timeout(Duration::from_secs(10))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    return xrpc_err(
                        StatusCode::BAD_GATEWAY,
                        "UpstreamFailure",
                        format!("did:web resolution returned HTTP {}", r.status()),
                    );
                }
                Err(e) => {
                    return xrpc_err(
                        StatusCode::BAD_GATEWAY,
                        "UpstreamFailure",
                        format!("did:web resolution failed: {e}"),
                    );
                }
            };
            let doc: DidDocument = match resp.json().await {
                Ok(d) => d,
                Err(e) => {
                    return xrpc_err(
                        StatusCode::BAD_GATEWAY,
                        "UpstreamFailure",
                        format!("invalid did:web DID document: {e}"),
                    );
                }
            };
            if let Err(e) = doc.validate_id(target_did) {
                return xrpc_err(StatusCode::BAD_REQUEST, "InvalidRequest", e.to_string());
            }
            match doc.service_endpoint(service_id, None) {
                Some(ep) => ep.to_owned(),
                None => {
                    return xrpc_err(
                        StatusCode::BAD_REQUEST,
                        "InvalidRequest",
                        format!("service '#{service_id}' missing from resolved DID doc"),
                    );
                }
            }
        } else {
            return xrpc_err(
                StatusCode::BAD_REQUEST,
                "InvalidRequest",
                format!("blocked or unresolvable proxy target '{key}'"),
            );
        };

        let validated_ep = match validate_outbound_url(&endpoint_str, false) {
            Ok(u) => u,
            Err(e) => {
                return xrpc_err(
                    StatusCode::BAD_REQUEST,
                    "InvalidRequest",
                    format!("blocked proxy target: {e}"),
                );
            }
        };
        if let Err(e) = validate_resolved_host_ssrf(&validated_ep, false).await {
            return xrpc_err(
                StatusCode::BAD_REQUEST,
                "InvalidRequest",
                format!("blocked proxy target: {e}"),
            );
        }
        validated_ep
    };

    let (parts, body) = req.into_parts();
    let max_body = state.config.max_upload_bytes.max(1024 * 1024);
    let body_bytes = match to_bytes(body, max_body).await {
        Ok(b) => b,
        Err(e) => {
            return xrpc_err(
                StatusCode::BAD_REQUEST,
                "InvalidRequest",
                format!("failed reading proxy request body: {e}"),
            );
        }
    };

    let viewer =
        build_viewer_context_if_authed(pds, &parts.headers, target_did.as_str(), norm_nsid);
    let target = ResolvedProxyTarget {
        service_did: target_did.clone(),
        service_id: service_id.to_owned(),
        endpoint_url,
    };

    match pipethrough_request(
        pds.http_client(),
        &target,
        norm_nsid,
        parts.method,
        parts.uri.query(),
        &parts.headers,
        body_bytes,
        viewer,
    )
    .await
    {
        Ok(resp) => resp,
        Err(err) => err.into_response(),
    }
}

fn build_viewer_context_if_authed(
    pds: &atproto_pds::PdsService,
    headers: &axum::http::HeaderMap,
    target_aud: &str,
    nsid: &str,
) -> Option<ProxyViewerContext> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let tok = extract_bearer_token(Some(raw)).ok()?;
    let auth = pds.authenticate_access_token(tok).ok()?;
    let service_auth = pds
        .get_service_auth(&auth, target_aud, None, Some(nsid))
        .ok()?;
    let acct = pds.store().get_account_by_did(&auth.did).ok().flatten()?;
    let local_rev = pds
        .store()
        .get_repo_root(&auth.did)
        .ok()
        .flatten()
        .map(|r| r.rev);
    let profile_col = Nsid::parse("app.bsky.actor.profile").ok()?;
    let self_rkey = RecordKey::parse("self").ok()?;
    let local_profile = pds
        .store()
        .get_record(&auth.did, &profile_col, &self_rkey)
        .ok()
        .flatten()
        .map(|r| r.record_json);
    let local_records = pds
        .store()
        .list_all_records_for_did(&auth.did)
        .ok()
        .unwrap_or_default()
        .into_iter()
        .map(|r| LocalRepoRecord {
            uri: format!("at://{}/{}/{}", r.did, r.collection, r.rkey),
            collection: r.collection,
            rkey: r.rkey,
            cid: r.cid,
            value: r.record_json,
            indexed_at: r.indexed_at.as_str().to_owned(),
        })
        .collect();
    Some(ProxyViewerContext {
        did: acct.did,
        handle: acct.handle,
        service_auth_jwt: service_auth.token,
        local_rev,
        local_profile,
        local_records,
    })
}

/// Middleware 2 (middle on `/xrpc/*`): preserves native 3-segment JWTs and Basic auth untouched,
/// while bridging `Authorization: Bot <bot_token>` (`SCOPE_APP_PASS`) and legacy human session
/// `Authorization: Bearer <token>` + optional owner-verified `X-Community-Actor-Id` (`SCOPE_ACCESS`)
/// into cached PDS HS256 `at+jwt` tokens.
pub async fn atproto_legacy_auth_bridge_middleware(
    State(state): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(auth_raw) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    else {
        return next.run(req).await;
    };

    if auth_raw.len() >= 6 && auth_raw[..6].eq_ignore_ascii_case("basic ") {
        return next.run(req).await;
    }

    let act_as = req
        .headers()
        .get(HEADER_COMMUNITY_ACTOR_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // Mode 3: `Authorization: Bot <bot_token>`
    if auth_raw.len() >= 4 && auth_raw[..4].eq_ignore_ascii_case("bot ") {
        let bot_token = auth_raw[4..].trim();
        if bot_token.is_empty() {
            return xrpc_err(
                StatusCode::UNAUTHORIZED,
                "AuthenticationRequired",
                "missing bot authorization token",
            );
        }
        let bot = match state.db.get_bot_by_token(bot_token) {
            Ok(Some(b)) => b,
            Ok(None) => {
                return xrpc_err(
                    StatusCode::UNAUTHORIZED,
                    "AuthenticationRequired",
                    "invalid bot authorization token",
                );
            }
            Err(err) => {
                return xrpc_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "InternalServerError",
                    format!("failed verifying bot token: {err}"),
                );
            }
        };

        let expected_actor_id = format!("b:{}", bot.bot_user_id);
        if let Some(ref requested) = act_as
            && requested != &expected_actor_id
        {
            return xrpc_err(
                StatusCode::FORBIDDEN,
                "Forbidden",
                "bot token cannot impersonate a different X-Community-Actor-Id",
            );
        }

        let bot_did = match ensure_bot_atproto_identity(&state, bot.bot_user_id).await {
            Ok(link) => match Did::parse(&link.did) {
                Ok(did) => did,
                Err(err) => {
                    return xrpc_err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "InternalServerError",
                        format!("invalid provisioned bot DID: {err}"),
                    );
                }
            },
            Err(msg) => {
                return xrpc_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "InternalServerError",
                    msg,
                );
            }
        };

        let minted = match mint_or_get_cached_pds_jwt(&state, bot_token, &bot_did, SCOPE_APP_PASS) {
            Ok(jwt) => jwt,
            Err(msg) => {
                return xrpc_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "InternalServerError",
                    msg,
                );
            }
        };
        if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {minted}")) {
            req.headers_mut().insert(header::AUTHORIZATION, hv);
        }
        return next.run(req).await;
    }

    // Mode 1 & Mode 2: `Authorization: Bearer <token>`
    let bearer_tok = match auth_raw
        .strip_prefix("Bearer ")
        .or_else(|| auth_raw.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(tok) => tok,
        None => return next.run(req).await,
    };

    // Native ATProto JWTs (PDS at+jwt / refresh+jwt / ES256K service auth) always have 3 segments;
    // legacy gpui_telegram session tokens have 2 segments (`sess_<hex>.<secret>`).
    if bearer_tok.split('.').count() == 3 {
        return next.run(req).await;
    }

    let Some(user_id) =
        verify_legacy_human_session(&state.session_store, &state.session_manager, bearer_tok)
    else {
        return next.run(req).await;
    };

    let target_link = match act_as.as_deref() {
        Some(requested) => {
            let human_actor_id = format!("u:{}", user_id.0);
            if requested == human_actor_id {
                match ensure_human_atproto_identity(&state, user_id.0 as i64).await {
                    Ok(link) => link,
                    Err(msg) => {
                        return xrpc_err(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "InternalServerError",
                            msg,
                        );
                    }
                }
            } else if let Some(bot_id_str) = requested.strip_prefix("b:")
                && let Ok(bot_uid) = bot_id_str.parse::<i64>()
            {
                let bot = match state.db.get_bot_by_user_id(bot_uid) {
                    Ok(Some(b)) if b.owner_user_id == user_id.0 as i64 => b,
                    Ok(_) => {
                        return xrpc_err(
                            StatusCode::FORBIDDEN,
                            "Forbidden",
                            "caller does not own requested X-Community-Actor-Id",
                        );
                    }
                    Err(err) => {
                        return xrpc_err(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "InternalServerError",
                            format!("failed checking bot ownership: {err}"),
                        );
                    }
                };
                match ensure_bot_atproto_identity(&state, bot.bot_user_id).await {
                    Ok(link) => link,
                    Err(msg) => {
                        return xrpc_err(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "InternalServerError",
                            msg,
                        );
                    }
                }
            } else {
                return xrpc_err(
                    StatusCode::FORBIDDEN,
                    "Forbidden",
                    "caller is not permitted to act as requested X-Community-Actor-Id",
                );
            }
        }
        None => match ensure_human_atproto_identity(&state, user_id.0 as i64).await {
            Ok(link) => link,
            Err(msg) => {
                return xrpc_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "InternalServerError",
                    msg,
                );
            }
        },
    };

    let target_did = match Did::parse(&target_link.did) {
        Ok(did) => did,
        Err(err) => {
            return xrpc_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalServerError",
                format!("invalid actor link DID: {err}"),
            );
        }
    };

    let minted = match mint_or_get_cached_pds_jwt(&state, bearer_tok, &target_did, SCOPE_ACCESS) {
        Ok(jwt) => jwt,
        Err(msg) => {
            return xrpc_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalServerError",
                msg,
            );
        }
    };
    if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {minted}")) {
        req.headers_mut().insert(header::AUTHORIZATION, hv);
    }

    next.run(req).await
}

/// Middleware 3 (innermost on `/xrpc/*`): flushes PDS -> Relay -> AppView/FeedGen/Ozone/AutoMod
/// synchronously after any successful PDS write, and normalizes non-JSON Axum `400/405/415/422`
/// rejections into strict ATProto JSON error envelopes.
pub async fn xrpc_json_error_normalizer_and_post_write_sync_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let is_pds_write = PDS_WRITE_PATHS.contains(&req.uri().path());
    let resp = next.run(req).await;

    if resp.status().is_success() && is_pds_write {
        let _ = state.atproto.flush_pds_events().await;
        return resp;
    }

    let status = resp.status();
    let needs_normalize = matches!(
        status,
        StatusCode::BAD_REQUEST
            | StatusCode::METHOD_NOT_ALLOWED
            | StatusCode::UNSUPPORTED_MEDIA_TYPE
            | StatusCode::UNPROCESSABLE_ENTITY
    );
    if !needs_normalize {
        return resp;
    }

    let is_json = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));
    if is_json {
        return resp;
    }

    let (_parts, body) = resp.into_parts();
    let msg = match to_bytes(body, MAX_NORMALIZED_ERR_BODY).await {
        Ok(bytes) if !bytes.is_empty() => String::from_utf8_lossy(&bytes).trim().to_owned(),
        _ => status
            .canonical_reason()
            .unwrap_or("invalid request")
            .to_owned(),
    };

    if status == StatusCode::METHOD_NOT_ALLOWED {
        xrpc_err(StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed", msg)
    } else {
        xrpc_err(StatusCode::BAD_REQUEST, "InvalidRequest", msg)
    }
}

fn mint_or_get_cached_pds_jwt(
    state: &AppState,
    raw_token: &str,
    target_did: &Did,
    scope: &str,
) -> Result<String, String> {
    let now_secs = Utc::now().timestamp();
    let key = (
        hash_token_hex(raw_token),
        target_did.as_str().to_owned(),
        scope.to_owned(),
    );
    let pds = &state.atproto.pds;
    if let Some(cached) = state
        .atproto
        .auth_bridge_cache
        .get_valid(&key, pds, now_secs)
    {
        return Ok(cached);
    }

    let (token, jti, exp) = issue_access_jwt(
        target_did,
        &pds.config().service_did,
        scope,
        &pds.config().jwt_secret,
    )
    .map_err(|e| format!("failed minting bridged PDS JWT: {e}"))?;
    pds.store()
        .insert_session(&jti, target_did, None, scope, exp)
        .map_err(|e| format!("failed persisting bridged PDS session: {e}"))?;
    state.atproto.auth_bridge_cache.insert(
        key,
        CachedMintedJwt {
            token: token.clone(),
            jti,
            exp,
        },
        now_secs,
    );
    Ok(token)
}
