//! Service proxy (`pipethrough`), SSRF outbound URL guard, protected method blocking,
//! and Read-After-Write (RAW) local overlay (`Atproto-Repo-Rev`).

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};
use url::{Host, Url};

use atproto_core::cid::CidV1;
use atproto_core::syntax::{Did, DidDocument, Handle, Nsid, RecordKey, Tid};

use crate::config::PdsConfig;
use crate::error::{PdsError, PdsResult};

/// The 16 upstream ATProto PDS protected XRPC methods that MUST NEVER be proxied or granted via service auth.
pub const PROTECTED_METHODS: [&str; 16] = [
    "com.atproto.admin.sendEmail",
    "com.atproto.identity.requestPlcOperationSignature",
    "com.atproto.identity.signPlcOperation",
    "com.atproto.identity.updateHandle",
    "com.atproto.server.activateAccount",
    "com.atproto.server.confirmEmail",
    "com.atproto.server.createAppPassword",
    "com.atproto.server.deactivateAccount",
    "com.atproto.server.deleteAccount",
    "com.atproto.server.getAccountInviteCodes",
    "com.atproto.server.getServiceAuth",
    "com.atproto.server.listAppPasswords",
    "com.atproto.server.requestAccountDelete",
    "com.atproto.server.requestEmailConfirmation",
    "com.atproto.server.requestEmailUpdate",
    "com.atproto.server.revokeAppPassword",
];

/// Returns `true` if `nsid` (after canonical authority lowercasing) is one of the 16 protected PDS methods.
pub fn is_protected_method(nsid: &str) -> bool {
    if let Ok(parsed) = Nsid::parse(nsid) {
        let norm = parsed.normalize();
        PROTECTED_METHODS.contains(&norm.as_str())
    } else {
        PROTECTED_METHODS.contains(&nsid)
    }
}

/// Returns `true` if `ip` is a globally routable public unicast IP address (SSRF guard).
pub fn is_public_unicast_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_unicast_v4(v4),
        IpAddr::V6(v6) => is_public_unicast_v6(v6),
    }
}

fn is_public_unicast_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    let is_this_network = octets[0] == 0;
    let is_benchmark = octets[0] == 198 && (octets[1] == 18 || octets[1] == 19);
    let is_reserved = octets[0] >= 240;
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_documentation()
        || is_cgnat
        || is_this_network
        || is_benchmark
        || is_reserved)
}

fn is_public_unicast_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_unicast_v4(v4);
    }
    let segs = ip.segments();
    let is_ula = (segs[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
    let is_documentation = segs[0] == 0x2001 && segs[1] == 0x0db8;
    !(ip.is_loopback()
        || ip.is_multicast()
        || ip.is_unspecified()
        || is_ula
        || is_link_local
        || is_documentation)
}

/// Validates an outbound URL against ATProto PDS SSRF policies.
///
/// When `allow_dev_http == false`, strictly requires `https://`, rejects local/internal hostnames,
/// and rejects any non-public-unicast IP address literals.
pub fn validate_outbound_url(raw: &str, allow_dev_http: bool) -> Result<Url, PdsError> {
    let parsed = Url::parse(raw)
        .map_err(|e| PdsError::InvalidRequest(format!("invalid outbound URL '{raw}': {e}")))?;
    let scheme = parsed.scheme();
    if allow_dev_http {
        if scheme != "http" && scheme != "https" {
            return Err(PdsError::InvalidRequest(format!(
                "unsupported outbound URL scheme '{scheme}'"
            )));
        }
    } else if scheme != "https" {
        return Err(PdsError::InvalidRequest(format!(
            "outbound URL must use https in production (got '{scheme}')"
        )));
    }

    let host = parsed
        .host()
        .ok_or_else(|| PdsError::InvalidRequest("outbound URL missing host".to_owned()))?;

    if !allow_dev_http {
        match host {
            Host::Ipv4(v4) => {
                if !is_public_unicast_v4(v4) {
                    return Err(PdsError::InvalidRequest(format!(
                        "SSRF blocked non-unicast IPv4 target '{v4}'"
                    )));
                }
            }
            Host::Ipv6(v6) => {
                if !is_public_unicast_v6(v6) {
                    return Err(PdsError::InvalidRequest(format!(
                        "SSRF blocked non-unicast IPv6 target '{v6}'"
                    )));
                }
            }
            Host::Domain(domain) => {
                let lower = domain.trim_end_matches('.').to_ascii_lowercase();
                if lower.is_empty()
                    || lower == "localhost"
                    || lower.ends_with(".localhost")
                    || lower.ends_with(".local")
                    || lower.ends_with(".internal")
                    || lower.ends_with(".arpa")
                    || lower.ends_with(".onion")
                {
                    return Err(PdsError::InvalidRequest(format!(
                        "SSRF blocked local/internal hostname '{domain}'"
                    )));
                }
            }
        }
    }

    Ok(parsed)
}

/// Validates DNS-resolved socket addresses for `url` against SSRF rules when `!allow_dev_http`.
pub async fn validate_resolved_host_ssrf(url: &Url, allow_dev_http: bool) -> PdsResult<()> {
    if allow_dev_http {
        return Ok(());
    }
    let Some(host) = url.host_str() else {
        return Err(PdsError::InvalidRequest("URL missing host".to_owned()));
    };
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs = tokio::net::lookup_host((host, port)).await.map_err(|e| {
        PdsError::UpstreamError(format!("DNS resolution failed for '{host}': {e}"))
    })?;
    let mut saw_any = false;
    for addr in addrs {
        saw_any = true;
        if !is_public_unicast_ip(addr.ip()) {
            return Err(PdsError::InvalidRequest(format!(
                "SSRF blocked resolved non-unicast IP '{}' for '{host}'",
                addr.ip()
            )));
        }
    }
    if !saw_any {
        return Err(PdsError::UpstreamError(format!(
            "no DNS addresses returned for '{host}'"
        )));
    }
    Ok(())
}

/// Parses an `atproto-proxy` header value (`<did>#<serviceId>`).
pub fn parse_atproto_proxy_header(raw: &str) -> PdsResult<(Did, String)> {
    let trimmed = raw.trim();
    let Some((did_part, svc_part)) = trimmed.split_once('#') else {
        return Err(PdsError::InvalidRequest(format!(
            "invalid atproto-proxy header '{raw}': expected <did>#<serviceId>"
        )));
    };
    if svc_part.is_empty() || svc_part.contains('#') {
        return Err(PdsError::InvalidRequest(format!(
            "invalid atproto-proxy service fragment '{svc_part}'"
        )));
    }
    let did = Did::parse(did_part)?;
    Ok((did, svc_part.to_owned()))
}

/// Lightweight record view passed into [`apply_read_after_write_overlay`].
#[derive(Clone, Debug)]
pub struct LocalRepoRecord {
    pub uri: String,
    pub collection: Nsid,
    pub rkey: RecordKey,
    pub cid: CidV1,
    pub value: Value,
    pub indexed_at: String,
}

/// Applies Read-After-Write (RAW) local repository overlays when the upstream AppView response
/// reports an `Atproto-Repo-Rev` older than the user's local PDS commit revision.
///
/// Supports `getProfile`, `getProfiles`, `getTimeline`, `getAuthorFeed`, `getFeed`,
/// `getPostThread`, and `getActorLikes`. Returns `true` if `upstream_body` was modified.
pub fn apply_read_after_write_overlay(
    nsid: &str,
    viewer_did: &Did,
    viewer_handle: &Handle,
    local_profile: Option<&Value>,
    local_records: &[LocalRepoRecord],
    upstream_body: &mut Value,
) -> bool {
    match nsid {
        "app.bsky.actor.getProfile" => {
            if let Some(profile) = local_profile {
                overlay_profile_object(upstream_body, viewer_did, profile)
            } else {
                false
            }
        }
        "app.bsky.actor.getProfiles" => {
            let Some(profile) = local_profile else {
                return false;
            };
            let mut changed = false;
            if let Some(arr) = upstream_body
                .get_mut("profiles")
                .and_then(Value::as_array_mut)
            {
                for item in arr {
                    if overlay_profile_object(item, viewer_did, profile) {
                        changed = true;
                    }
                }
            }
            changed
        }
        "app.bsky.feed.getTimeline"
        | "app.bsky.feed.getAuthorFeed"
        | "app.bsky.feed.getFeed" => {
            overlay_feed_response(viewer_did, viewer_handle, local_profile, local_records, upstream_body)
        }
        "app.bsky.feed.getPostThread" => {
            overlay_post_thread(viewer_did, viewer_handle, local_profile, local_records, upstream_body)
        }
        "app.bsky.feed.getActorLikes" => {
            overlay_actor_likes(viewer_did, viewer_handle, local_profile, local_records, upstream_body)
        }
        _ => false,
    }
}

fn overlay_profile_object(target: &mut Value, viewer_did: &Did, local_profile: &Value) -> bool {
    let Some(obj) = target.as_object_mut() else {
        return false;
    };
    if obj.get("did").and_then(Value::as_str) != Some(viewer_did.as_str()) {
        return false;
    }
    let mut changed = false;
    for field in ["displayName", "description", "pronouns", "website"] {
        if let Some(v) = local_profile.get(field) {
            obj.insert(field.to_owned(), v.clone());
            changed = true;
        }
    }
    changed
}

fn build_local_author_view(
    did: &Did,
    handle: &Handle,
    local_profile: Option<&Value>,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("did".to_owned(), Value::String(did.as_str().to_owned()));
    obj.insert(
        "handle".to_owned(),
        Value::String(handle.normalized_str()),
    );
    if let Some(prof) = local_profile
        && let Some(dn) = prof.get("displayName").and_then(Value::as_str)
    {
        obj.insert("displayName".to_owned(), Value::String(dn.to_owned()));
    }
    Value::Object(obj)
}

fn build_local_post_view(
    rec: &LocalRepoRecord,
    author: &Value,
    like_uri: Option<&str>,
) -> Value {
    let mut viewer = serde_json::Map::new();
    if let Some(lu) = like_uri {
        viewer.insert("like".to_owned(), Value::String(lu.to_owned()));
    }
    json!({
        "uri": rec.uri,
        "cid": rec.cid.to_string(),
        "author": author,
        "record": rec.value,
        "replyCount": 0,
        "repostCount": 0,
        "likeCount": if like_uri.is_some() { 1 } else { 0 },
        "indexedAt": rec.indexed_at,
        "viewer": Value::Object(viewer),
    })
}

fn local_likes_by_subject(records: &[LocalRepoRecord]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for rec in records {
        if rec.collection.as_str() == "app.bsky.feed.like"
            && let Some(subj_uri) = rec
                .value
                .get("subject")
                .and_then(|s| s.get("uri"))
                .and_then(Value::as_str)
        {
            map.insert(subj_uri.to_owned(), rec.uri.clone());
        }
    }
    map
}

fn overlay_like_on_post_view(post_val: &mut Value, likes: &BTreeMap<String, String>) -> bool {
    let Some(uri) = post_val.get("uri").and_then(Value::as_str).map(ToOwned::to_owned) else {
        return false;
    };
    let Some(like_uri) = likes.get(&uri) else {
        return false;
    };
    let Some(obj) = post_val.as_object_mut() else {
        return false;
    };
    let already_liked = obj
        .get("viewer")
        .and_then(|v| v.get("like"))
        .and_then(Value::as_str)
        .is_some();
    let viewer = obj
        .entry("viewer".to_owned())
        .or_insert_with(|| json!({}));
    if let Some(v_obj) = viewer.as_object_mut() {
        v_obj.insert("like".to_owned(), Value::String(like_uri.clone()));
    }
    if !already_liked {
        let cur = obj.get("likeCount").and_then(Value::as_u64).unwrap_or(0);
        obj.insert("likeCount".to_owned(), Value::from(cur + 1));
    }
    true
}

fn overlay_feed_response(
    viewer_did: &Did,
    viewer_handle: &Handle,
    local_profile: Option<&Value>,
    local_records: &[LocalRepoRecord],
    upstream_body: &mut Value,
) -> bool {
    let Some(feed) = upstream_body.get_mut("feed").and_then(Value::as_array_mut) else {
        return false;
    };
    let likes = local_likes_by_subject(local_records);
    let mut changed = false;
    let mut existing_uris = std::collections::HashSet::new();

    for item in feed.iter_mut() {
        if let Some(post) = item.get_mut("post") {
            if let Some(u) = post.get("uri").and_then(Value::as_str) {
                existing_uris.insert(u.to_owned());
            }
            if overlay_like_on_post_view(post, &likes) {
                changed = true;
            }
        }
    }

    let author = build_local_author_view(viewer_did, viewer_handle, local_profile);
    let mut to_prepend = Vec::new();
    for rec in local_records {
        if rec.collection.as_str() == "app.bsky.feed.post"
            && !existing_uris.contains(&rec.uri)
            && rec.value.get("reply").is_none()
        {
            let like_uri = likes.get(&rec.uri).map(String::as_str);
            to_prepend.push(json!({
                "post": build_local_post_view(rec, &author, like_uri)
            }));
        }
    }
    if !to_prepend.is_empty() {
        to_prepend.append(feed);
        *feed = to_prepend;
        changed = true;
    }
    changed
}

fn overlay_post_thread(
    viewer_did: &Did,
    viewer_handle: &Handle,
    local_profile: Option<&Value>,
    local_records: &[LocalRepoRecord],
    upstream_body: &mut Value,
) -> bool {
    let Some(thread) = upstream_body.get_mut("thread") else {
        return false;
    };
    let likes = local_likes_by_subject(local_records);
    let mut changed = false;

    let root_uri = thread
        .get("post")
        .and_then(|p| p.get("uri"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    if let Some(post) = thread.get_mut("post")
        && overlay_like_on_post_view(post, &likes)
    {
        changed = true;
    }

    let Some(target_uri) = root_uri else {
        return changed;
    };

    let author = build_local_author_view(viewer_did, viewer_handle, local_profile);
    let replies = thread
        .as_object_mut()
        .map(|o| o.entry("replies".to_owned()).or_insert_with(|| json!([])));

    if let Some(Value::Array(arr)) = replies {
        let mut seen: std::collections::HashSet<String> = arr
            .iter()
            .filter_map(|r| r.get("post").and_then(|p| p.get("uri")).and_then(Value::as_str))
            .map(ToOwned::to_owned)
            .collect();
        for rec in local_records {
            if rec.collection.as_str() != "app.bsky.feed.post" || seen.contains(&rec.uri) {
                continue;
            }
            let parent_match = rec
                .value
                .get("reply")
                .and_then(|r| r.get("parent"))
                .and_then(|p| p.get("uri"))
                .and_then(Value::as_str)
                == Some(target_uri.as_str());
            if parent_match {
                let like_uri = likes.get(&rec.uri).map(String::as_str);
                arr.push(json!({
                    "$type": "app.bsky.feed.defs#threadViewPost",
                    "post": build_local_post_view(rec, &author, like_uri),
                    "replies": []
                }));
                seen.insert(rec.uri.clone());
                changed = true;
            }
        }
    }
    changed
}

fn overlay_actor_likes(
    viewer_did: &Did,
    viewer_handle: &Handle,
    local_profile: Option<&Value>,
    local_records: &[LocalRepoRecord],
    upstream_body: &mut Value,
) -> bool {
    let Some(feed) = upstream_body.get_mut("feed").and_then(Value::as_array_mut) else {
        return false;
    };
    let likes = local_likes_by_subject(local_records);
    let mut existing = std::collections::HashSet::new();
    let mut changed = false;
    for item in feed.iter_mut() {
        if let Some(post) = item.get_mut("post") {
            if let Some(u) = post.get("uri").and_then(Value::as_str) {
                existing.insert(u.to_owned());
            }
            if overlay_like_on_post_view(post, &likes) {
                changed = true;
            }
        }
    }
    let author = build_local_author_view(viewer_did, viewer_handle, local_profile);
    let mut to_prepend = Vec::new();
    for rec in local_records {
        if rec.collection.as_str() == "app.bsky.feed.post"
            && let Some(like_uri) = likes.get(&rec.uri)
            && !existing.contains(&rec.uri)
        {
            to_prepend.push(json!({
                "post": build_local_post_view(rec, &author, Some(like_uri.as_str()))
            }));
        }
    }
    if !to_prepend.is_empty() {
        to_prepend.append(feed);
        *feed = to_prepend;
        changed = true;
    }
    changed
}

/// Resolved service proxy target `(target_did, service_id, endpoint_base_url)`.
#[derive(Clone, Debug)]
pub struct ResolvedProxyTarget {
    pub service_did: Did,
    pub service_id: String,
    pub endpoint_url: Url,
}

/// Resolves the destination service DID and base URL for a proxied XRPC call.
pub async fn resolve_proxy_target(
    config: &PdsConfig,
    http_client: &reqwest::Client,
    nsid: &str,
    proxy_header: Option<&str>,
    local_did_doc_lookup: impl Fn(&Did) -> PdsResult<Option<DidDocument>>,
) -> PdsResult<ResolvedProxyTarget> {
    let (target_did, service_id, fallback_url) = if let Some(raw_header) = proxy_header {
        let (did, svc_id) = parse_atproto_proxy_header(raw_header)?;
        (did, svc_id, None)
    } else if nsid.starts_with("app.bsky.") {
        match (&config.bsky_app_view_did, &config.bsky_app_view_url) {
            (Some(did), Some(url)) => (did.clone(), "bsky_appview".to_owned(), Some(url.clone())),
            _ => {
                return Err(PdsError::NotFound(format!(
                    "no AppView configured to proxy '{nsid}'"
                )));
            }
        }
    } else if nsid.starts_with("tools.ozone.") {
        match (&config.report_service_did, &config.report_service_url) {
            (Some(did), Some(url)) => {
                (did.clone(), "atproto_labeler".to_owned(), Some(url.clone()))
            }
            _ => {
                return Err(PdsError::NotFound(format!(
                    "no report/moderation service configured to proxy '{nsid}'"
                )));
            }
        }
    } else {
        return Err(PdsError::NotFound(format!(
            "unrecognized XRPC method '{nsid}' without atproto-proxy header"
        )));
    };

    let key = format!("{target_did}#{service_id}");
    let endpoint_str = if let Some(override_url) = config.local_service_endpoints.get(&key) {
        override_url.clone()
    } else if Some(&target_did) == config.bsky_app_view_did.as_ref()
        && let Some(url) = &config.bsky_app_view_url
    {
        url.clone()
    } else if Some(&target_did) == config.report_service_did.as_ref()
        && let Some(url) = &config.report_service_url
    {
        url.clone()
    } else if let Some(url) = fallback_url {
        url
    } else if let Some(doc) = local_did_doc_lookup(&target_did)? {
        doc.service_endpoint(&service_id, None)
            .ok_or_else(|| {
                PdsError::NotFound(format!(
                    "service '#{service_id}' not found in local DID document for '{target_did}'"
                ))
            })?
            .to_owned()
    } else if target_did.is_web() {
        let did_url = target_did.web_resolution_url(config.dev_mode)?;
        let validated_did_url = validate_outbound_url(&did_url, config.dev_mode)?;
        validate_resolved_host_ssrf(&validated_did_url, config.dev_mode).await?;
        let resp = http_client
            .get(validated_did_url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| PdsError::UpstreamError(format!("did:web resolution failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(PdsError::UpstreamError(format!(
                "did:web resolution returned HTTP {}",
                resp.status()
            )));
        }
        let doc: DidDocument = resp.json().await.map_err(|e| {
            PdsError::UpstreamError(format!("invalid did:web DID document JSON: {e}"))
        })?;
        doc.validate_id(&target_did)?;
        doc.service_endpoint(&service_id, None)
            .ok_or_else(|| {
                PdsError::NotFound(format!(
                    "service '#{service_id}' not found in resolved DID document for '{target_did}'"
                ))
            })?
            .to_owned()
    } else {
        return Err(PdsError::NotFound(format!(
            "unable to resolve service endpoint for '{key}'"
        )));
    };

    let endpoint_url = validate_outbound_url(&endpoint_str, config.dev_mode)?;
    validate_resolved_host_ssrf(&endpoint_url, config.dev_mode).await?;

    Ok(ResolvedProxyTarget {
        service_did: target_did,
        service_id,
        endpoint_url,
    })
}

/// Optional authenticated viewer context for service auth minting and Read-After-Write overlay.
pub struct ProxyViewerContext {
    pub did: Did,
    pub handle: Handle,
    pub service_auth_jwt: String,
    pub local_rev: Option<Tid>,
    pub local_profile: Option<Value>,
    pub local_records: Vec<LocalRepoRecord>,
}

/// Executes an XRPC `pipethrough` proxy request, minting service auth, forwarding labeler headers,
/// and applying Read-After-Write (RAW) overlays when `Atproto-Repo-Rev` lags behind local repo state.
#[allow(clippy::too_many_arguments)]
pub async fn pipethrough_request(
    http_client: &reqwest::Client,
    target: &ResolvedProxyTarget,
    nsid: &str,
    method: Method,
    query: Option<&str>,
    incoming_headers: &HeaderMap,
    body_bytes: bytes::Bytes,
    viewer: Option<ProxyViewerContext>,
) -> PdsResult<Response> {
    let norm = Nsid::parse(nsid)
        .map_err(|_| PdsError::InvalidRequest(format!("invalid XRPC NSID '{nsid}'")))?
        .normalize();
    let norm_nsid = norm.as_str();
    if is_protected_method(norm_nsid) {
        return Err(PdsError::InvalidToken(format!(
            "method '{nsid}' is protected and cannot be proxied"
        )));
    }
    let base = target.endpoint_url.as_str().trim_end_matches('/');
    let full_url = match query {
        Some(q) if !q.is_empty() => format!("{base}/xrpc/{norm_nsid}?{q}"),
        _ => format!("{base}/xrpc/{norm_nsid}"),
    };

    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .map_err(|_| PdsError::MethodNotAllowed(format!("unsupported method {method}")))?;
    let mut builder = http_client
        .request(req_method, &full_url)
        .timeout(Duration::from_secs(30));

    if let Some(ct) = incoming_headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    {
        builder = builder.header("content-type", ct);
    }
    if let Some(accept) = incoming_headers
        .get(axum::http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
    {
        builder = builder.header("accept", accept);
    }
    if let Some(labelers) = incoming_headers
        .get("atproto-accept-labelers")
        .and_then(|v| v.to_str().ok())
    {
        builder = builder.header("atproto-accept-labelers", labelers);
    }
    if let Some(v) = &viewer {
        builder = builder.header("authorization", format!("Bearer {}", v.service_auth_jwt));
    }
    if !body_bytes.is_empty() {
        builder = builder.body(body_bytes);
    }

    let upstream_resp = builder
        .send()
        .await
        .map_err(|e| PdsError::UpstreamError(format!("proxy request to '{full_url}' failed: {e}")))?;

    let status = StatusCode::from_u16(upstream_resp.status().as_u16())
        .unwrap_or(StatusCode::BAD_GATEWAY);
    if status.is_redirection() {
        return Err(PdsError::UpstreamError(format!(
            "proxy upstream returned disallowed redirect status {status}"
        )));
    }
    let upstream_headers = upstream_resp.headers().clone();
    let mut resp_bytes = upstream_resp
        .bytes()
        .await
        .map_err(|e| PdsError::UpstreamError(format!("failed reading upstream body: {e}")))?
        .to_vec();

    // Check Read-After-Write trigger: upstream `Atproto-Repo-Rev` strictly older than local rev.
    let mut raw_applied = false;
    if status.is_success()
        && let Some(v) = &viewer
        && let Some(local_rev) = &v.local_rev
        && let Some(upstream_rev_str) = upstream_headers
            .get("atproto-repo-rev")
            .and_then(|h| h.to_str().ok())
        && let Ok(upstream_rev) = Tid::parse(upstream_rev_str.trim())
        && local_rev.as_str() > upstream_rev.as_str()
        && let Ok(mut json_body) = serde_json::from_slice::<Value>(&resp_bytes)
        && apply_read_after_write_overlay(
            norm_nsid,
            &v.did,
            &v.handle,
            v.local_profile.as_ref(),
            &v.local_records,
            &mut json_body,
        )
    {
        resp_bytes = serde_json::to_vec(&json_body)?;
        raw_applied = true;
    }

    let mut response = Response::builder().status(status);
    for name in [
        "content-type",
        "atproto-content-labelers",
        "atproto-repo-rev",
        "cache-control",
    ] {
        if name == "atproto-repo-rev" && raw_applied {
            if let Some(v) = &viewer
                && let Some(local_rev) = &v.local_rev
                && let Ok(hv) = HeaderValue::from_str(local_rev.as_str())
            {
                response = response.header(HeaderName::from_static("atproto-repo-rev"), hv);
            }
            continue;
        }
        if let Some(val) = upstream_headers.get(name)
            && let Ok(hv) = HeaderValue::from_bytes(val.as_bytes())
        {
            response = response.header(HeaderName::from_static(name), hv);
        }
    }

    response
        .body(Body::from(resp_bytes))
        .map_err(|e| PdsError::Internal(format!("failed constructing proxy response: {e}")))
}
