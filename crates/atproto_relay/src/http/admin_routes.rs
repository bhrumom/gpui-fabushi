//! Basic-auth protected `/admin/*` management endpoints for `atproto_relay`.

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json};

use atproto_core::lexicon::com_atproto::sync::RequestCrawlInput;
use atproto_core::syntax::Did;

use crate::error::RelayResult;
use crate::http::require_admin_auth;
use crate::service::RelayService;

#[derive(Deserialize)]
pub struct HostInput {
    #[serde(alias = "host")]
    pub hostname: String,
}

#[derive(Deserialize)]
pub struct RepoDidInput {
    pub did: Did,
}

#[derive(Deserialize)]
pub struct BanDomainInput {
    pub domain: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Deserialize)]
pub struct UnbanDomainInput {
    pub domain: String,
}

/// `GET /admin/pds/list`.
pub async fn pds_list(
    State(relay): State<RelayService>,
    headers: HeaderMap,
) -> RelayResult<Json<Value>> {
    require_admin_auth(&relay, &headers)?;
    let hosts = relay.admin_list_pds()?;
    Ok(Json(json!({ "hosts": hosts })))
}

/// `POST /admin/pds/requestCrawl`.
pub async fn pds_request_crawl(
    State(relay): State<RelayService>,
    headers: HeaderMap,
    Json(input): Json<RequestCrawlInput>,
) -> RelayResult<Json<Value>> {
    require_admin_auth(&relay, &headers)?;
    let host = relay.request_crawl_admin(&input.hostname)?;
    Ok(Json(json!({ "host": host })))
}

/// `POST /admin/pds/block`.
pub async fn pds_block(
    State(relay): State<RelayService>,
    headers: HeaderMap,
    Json(input): Json<HostInput>,
) -> RelayResult<Json<Value>> {
    require_admin_auth(&relay, &headers)?;
    let host = relay.admin_block_pds(&input.hostname)?;
    Ok(Json(json!({ "host": host })))
}

/// `POST /admin/pds/unblock`.
pub async fn pds_unblock(
    State(relay): State<RelayService>,
    headers: HeaderMap,
    Json(input): Json<HostInput>,
) -> RelayResult<Json<Value>> {
    require_admin_auth(&relay, &headers)?;
    let host = relay.admin_unblock_pds(&input.hostname)?;
    Ok(Json(json!({ "host": host })))
}

/// `POST /admin/repo/takeDown`.
pub async fn repo_takedown(
    State(relay): State<RelayService>,
    headers: HeaderMap,
    Json(input): Json<RepoDidInput>,
) -> RelayResult<Json<Value>> {
    require_admin_auth(&relay, &headers)?;
    let status = relay.admin_takedown_repo(&input.did)?;
    Ok(Json(json!({ "repo": status })))
}

/// `POST /admin/repo/reverseTakedown`.
pub async fn repo_reverse_takedown(
    State(relay): State<RelayService>,
    headers: HeaderMap,
    Json(input): Json<RepoDidInput>,
) -> RelayResult<Json<Value>> {
    require_admin_auth(&relay, &headers)?;
    let status = relay.admin_reverse_takedown_repo(&input.did)?;
    Ok(Json(json!({ "repo": status })))
}

/// `GET /admin/subs/listDomainBans`.
pub async fn list_domain_bans(
    State(relay): State<RelayService>,
    headers: HeaderMap,
) -> RelayResult<Json<Value>> {
    require_admin_auth(&relay, &headers)?;
    let domains = relay.admin_list_domain_bans()?;
    Ok(Json(json!({ "domains": domains })))
}

/// `POST /admin/subs/banDomain`.
pub async fn ban_domain(
    State(relay): State<RelayService>,
    headers: HeaderMap,
    Json(input): Json<BanDomainInput>,
) -> RelayResult<Json<Value>> {
    require_admin_auth(&relay, &headers)?;
    let ban = relay.admin_ban_domain(&input.domain, input.reason.as_deref())?;
    Ok(Json(json!({ "ban": ban })))
}

/// `POST /admin/subs/unblockDomain` and `POST /admin/subs/unbanDomain`.
pub async fn unblock_domain(
    State(relay): State<RelayService>,
    headers: HeaderMap,
    Json(input): Json<UnbanDomainInput>,
) -> RelayResult<Json<Value>> {
    require_admin_auth(&relay, &headers)?;
    let removed = relay.admin_unban_domain(&input.domain)?;
    Ok(Json(json!({ "domain": input.domain, "removed": removed })))
}

/// `GET /admin/consumers/list`.
pub async fn consumers_list(
    State(relay): State<RelayService>,
    headers: HeaderMap,
) -> RelayResult<Json<Value>> {
    require_admin_auth(&relay, &headers)?;
    let consumers = relay.admin_list_consumers();
    Ok(Json(json!({ "consumers": consumers })))
}
