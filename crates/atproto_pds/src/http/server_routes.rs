//! Axum XRPC handlers for `com.atproto.server.*`, `com.atproto.moderation.*`, and `com.atproto.admin.*`.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use serde::Deserialize;

use atproto_core::lexicon::com_atproto::admin::{
    AccountView, DeleteAccountInput as AdminDeleteAccountInput, DisableAccountInvitesInput,
    UpdateSubjectStatusInput, UpdateSubjectStatusOutput,
};
use atproto_core::lexicon::com_atproto::moderation::{CreateReportInput, CreateReportOutput};
use atproto_core::lexicon::com_atproto::server::{
    AppPassword, CheckAccountStatusOutput, CreateAccountInput, CreateAccountOutput,
    CreateAppPasswordInput, CreateInviteCodeInput, CreateInviteCodeOutput, CreateSessionInput,
    CreateSessionOutput, DescribeServerOutput, GetServiceAuthOutput, GetSessionOutput,
    ListAppPasswordsOutput, RefreshSessionOutput, RevokeAppPasswordInput,
};
use atproto_core::syntax::Did;

use crate::error::PdsResult;
use crate::http::{
    extract_refresh_bearer, reject_proxy_on_protected, require_access_auth, require_admin_auth,
};
use crate::service::{
    CreateInviteCodesInput, CreateInviteCodesOutput, GetAccountInviteCodesOutput, PdsService,
    ReserveSigningKeyInput, ReserveSigningKeyOutput, ServerDeleteAccountInput,
};

pub async fn describe_server(State(pds): State<PdsService>) -> Json<DescribeServerOutput> {
    Json(pds.describe_server())
}

pub async fn create_account(
    State(pds): State<PdsService>,
    Json(input): Json<CreateAccountInput>,
) -> PdsResult<Json<CreateAccountOutput>> {
    Ok(Json(pds.create_account(input)?))
}

pub async fn create_session(
    State(pds): State<PdsService>,
    Json(input): Json<CreateSessionInput>,
) -> PdsResult<Json<CreateSessionOutput>> {
    Ok(Json(pds.create_session(input)?))
}

pub async fn refresh_session(
    State(pds): State<PdsService>,
    headers: HeaderMap,
) -> PdsResult<Json<RefreshSessionOutput>> {
    let token = extract_refresh_bearer(&headers)?;
    Ok(Json(pds.refresh_session(token)?))
}

pub async fn get_session(
    State(pds): State<PdsService>,
    headers: HeaderMap,
) -> PdsResult<Json<GetSessionOutput>> {
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(pds.get_session(&auth)?))
}

pub async fn delete_session(
    State(pds): State<PdsService>,
    headers: HeaderMap,
) -> PdsResult<StatusCode> {
    let token = extract_refresh_bearer(&headers)?;
    pds.delete_session(token)?;
    Ok(StatusCode::OK)
}

pub async fn create_app_password(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<CreateAppPasswordInput>,
) -> PdsResult<Json<AppPassword>> {
    reject_proxy_on_protected(&headers, "com.atproto.server.createAppPassword")?;
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(pds.create_app_password(&auth, input)?))
}

pub async fn list_app_passwords(
    State(pds): State<PdsService>,
    headers: HeaderMap,
) -> PdsResult<Json<ListAppPasswordsOutput>> {
    reject_proxy_on_protected(&headers, "com.atproto.server.listAppPasswords")?;
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(pds.list_app_passwords(&auth)?))
}

pub async fn revoke_app_password(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<RevokeAppPasswordInput>,
) -> PdsResult<StatusCode> {
    reject_proxy_on_protected(&headers, "com.atproto.server.revokeAppPassword")?;
    let auth = require_access_auth(&pds, &headers)?;
    pds.revoke_app_password(&auth, input)?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
pub struct ServiceAuthQuery {
    aud: String,
    exp: Option<i64>,
    lxm: Option<String>,
}

pub async fn get_service_auth(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Query(query): Query<ServiceAuthQuery>,
) -> PdsResult<Json<GetServiceAuthOutput>> {
    reject_proxy_on_protected(&headers, "com.atproto.server.getServiceAuth")?;
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(pds.get_service_auth(
        &auth,
        &query.aud,
        query.exp,
        query.lxm.as_deref(),
    )?))
}

pub async fn check_account_status(
    State(pds): State<PdsService>,
    headers: HeaderMap,
) -> PdsResult<Json<CheckAccountStatusOutput>> {
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(pds.check_account_status(&auth)?))
}

pub async fn activate_account(
    State(pds): State<PdsService>,
    headers: HeaderMap,
) -> PdsResult<StatusCode> {
    reject_proxy_on_protected(&headers, "com.atproto.server.activateAccount")?;
    let auth = require_access_auth(&pds, &headers)?;
    pds.activate_account(&auth)?;
    Ok(StatusCode::OK)
}

pub async fn deactivate_account(
    State(pds): State<PdsService>,
    headers: HeaderMap,
) -> PdsResult<StatusCode> {
    reject_proxy_on_protected(&headers, "com.atproto.server.deactivateAccount")?;
    let auth = require_access_auth(&pds, &headers)?;
    pds.deactivate_account(&auth)?;
    Ok(StatusCode::OK)
}

pub async fn delete_account(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<ServerDeleteAccountInput>,
) -> PdsResult<StatusCode> {
    reject_proxy_on_protected(&headers, "com.atproto.server.deleteAccount")?;
    let is_admin = require_admin_auth(&pds, &headers).is_ok();
    if !is_admin
        && let Some(raw_auth) = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
        && raw_auth
            .as_bytes()
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"bearer "))
    {
        let auth = require_access_auth(&pds, &headers)?;
        if auth.scope != crate::jwt::SCOPE_ACCESS {
            return Err(crate::error::PdsError::Forbidden(
                "app passwords cannot delete account".to_owned(),
            ));
        }
    }
    pds.delete_account_with_password(input, is_admin)?;
    Ok(StatusCode::OK)
}

pub async fn create_invite_code(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<CreateInviteCodeInput>,
) -> PdsResult<Json<CreateInviteCodeOutput>> {
    require_admin_auth(&pds, &headers)?;
    Ok(Json(pds.create_invite_code(input)?))
}

pub async fn create_invite_codes(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<CreateInviteCodesInput>,
) -> PdsResult<Json<CreateInviteCodesOutput>> {
    require_admin_auth(&pds, &headers)?;
    Ok(Json(pds.create_invite_codes(input)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAccountInviteCodesQuery {
    include_used: Option<bool>,
}

pub async fn get_account_invite_codes(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Query(query): Query<GetAccountInviteCodesQuery>,
) -> PdsResult<Json<GetAccountInviteCodesOutput>> {
    reject_proxy_on_protected(&headers, "com.atproto.server.getAccountInviteCodes")?;
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(
        pds.get_account_invite_codes(&auth, query.include_used.unwrap_or(true))?,
    ))
}

pub async fn reserve_signing_key(
    State(pds): State<PdsService>,
    body: Option<Json<ReserveSigningKeyInput>>,
) -> PdsResult<Json<ReserveSigningKeyOutput>> {
    let _ = body;
    Ok(Json(pds.reserve_signing_key()?))
}

pub async fn create_report(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<CreateReportInput>,
) -> PdsResult<Json<CreateReportOutput>> {
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(pds.create_report(&auth, input)?))
}

#[derive(Deserialize)]
pub struct AdminDidQuery {
    did: Did,
}

pub async fn admin_get_account_info(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Query(query): Query<AdminDidQuery>,
) -> PdsResult<Json<AccountView>> {
    require_admin_auth(&pds, &headers)?;
    Ok(Json(pds.admin_get_account_info(&query.did)?))
}

pub async fn admin_update_subject_status(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<UpdateSubjectStatusInput>,
) -> PdsResult<Json<UpdateSubjectStatusOutput>> {
    require_admin_auth(&pds, &headers)?;
    Ok(Json(pds.admin_update_subject_status(input)?))
}

pub async fn admin_disable_account_invites(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<DisableAccountInvitesInput>,
) -> PdsResult<StatusCode> {
    require_admin_auth(&pds, &headers)?;
    pds.admin_disable_account_invites(input)?;
    Ok(StatusCode::OK)
}

pub async fn admin_delete_account(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<AdminDeleteAccountInput>,
) -> PdsResult<StatusCode> {
    require_admin_auth(&pds, &headers)?;
    pds.admin_delete_account(input)?;
    Ok(StatusCode::OK)
}
