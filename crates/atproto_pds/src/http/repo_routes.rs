//! Axum XRPC handlers for `com.atproto.repo.*`, `com.atproto.identity.*`, and `app.bsky.actor.*Preferences`.

use std::str::FromStr;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use bytes::Bytes;
use serde::Deserialize;

use atproto_core::cid::CidV1;
use atproto_core::lexicon::app_bsky::actor::{GetPreferencesOutput, PutPreferencesInput};
use atproto_core::lexicon::com_atproto::identity::{
    GetRecommendedDidCredentialsOutput, ResolveHandleOutput, UpdateHandleInput,
};
use atproto_core::lexicon::com_atproto::repo::{
    ApplyWritesInput, ApplyWritesOutput, CreateRecordInput, CreateRecordOutput, DeleteRecordInput,
    DeleteRecordOutput, DescribeRepoOutput, GetRecordOutput, ListMissingBlobsOutput,
    ListRecordsOutput, PutRecordInput, PutRecordOutput, UploadBlobOutput,
};
use atproto_core::syntax::{AtIdentifier, Nsid, RecordKey};

use crate::error::{PdsError, PdsResult};
use crate::http::{reject_proxy_on_protected, require_access_auth};
use crate::service::PdsService;

#[derive(Deserialize)]
pub struct DescribeRepoQuery {
    repo: AtIdentifier,
}

pub async fn describe_repo(
    State(pds): State<PdsService>,
    Query(query): Query<DescribeRepoQuery>,
) -> PdsResult<Json<DescribeRepoOutput>> {
    Ok(Json(pds.describe_repo(&query.repo)?))
}

pub async fn create_record(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<CreateRecordInput>,
) -> PdsResult<Json<CreateRecordOutput>> {
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(pds.create_record(&auth, input)?))
}

pub async fn put_record(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<PutRecordInput>,
) -> PdsResult<Json<PutRecordOutput>> {
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(pds.put_record(&auth, input)?))
}

pub async fn delete_record(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<DeleteRecordInput>,
) -> PdsResult<Json<DeleteRecordOutput>> {
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(pds.delete_record(&auth, input)?))
}

pub async fn apply_writes(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<ApplyWritesInput>,
) -> PdsResult<Json<ApplyWritesOutput>> {
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(pds.apply_writes(&auth, input)?))
}

#[derive(Deserialize)]
pub struct GetRecordQuery {
    repo: AtIdentifier,
    collection: Nsid,
    rkey: RecordKey,
    cid: Option<String>,
}

pub async fn get_record(
    State(pds): State<PdsService>,
    Query(query): Query<GetRecordQuery>,
) -> PdsResult<Json<GetRecordOutput>> {
    let cid = match query.cid {
        Some(raw) => Some(CidV1::from_str(&raw)?),
        None => None,
    };
    Ok(Json(pds.get_record(
        &query.repo,
        &query.collection,
        &query.rkey,
        cid,
    )?))
}

#[derive(Deserialize)]
pub struct ListRecordsQuery {
    repo: AtIdentifier,
    collection: Nsid,
    limit: Option<usize>,
    cursor: Option<String>,
    reverse: Option<bool>,
}

pub async fn list_records(
    State(pds): State<PdsService>,
    Query(query): Query<ListRecordsQuery>,
) -> PdsResult<Json<ListRecordsOutput>> {
    Ok(Json(pds.list_records(
        &query.repo,
        &query.collection,
        query.limit,
        query.cursor.as_deref(),
        query.reverse.unwrap_or(false),
    )?))
}

pub async fn import_repo(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    body: Bytes,
) -> PdsResult<StatusCode> {
    let auth = require_access_auth(&pds, &headers)?;
    pds.import_repo(&auth, &body)?;
    Ok(StatusCode::OK)
}

pub async fn upload_blob(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    body: Bytes,
) -> PdsResult<Json<UploadBlobOutput>> {
    let auth = require_access_auth(&pds, &headers)?;
    if let Some(cl_val) = headers.get(header::CONTENT_LENGTH) {
        let cl_str = cl_val
            .to_str()
            .map_err(|_| PdsError::InvalidRequest("invalid Content-Length header".to_owned()))?;
        let declared = cl_str
            .trim()
            .parse::<u64>()
            .map_err(|_| PdsError::InvalidRequest("non-numeric Content-Length".to_owned()))?;
        if declared > pds.config().blob_upload_limit {
            return Err(PdsError::PayloadTooLarge(format!(
                "Content-Length {declared} exceeds blob limit {}",
                pds.config().blob_upload_limit
            )));
        }
        if declared != body.len() as u64 {
            return Err(PdsError::InvalidRequest(format!(
                "Content-Length {declared} does not match uploaded body size {}",
                body.len()
            )));
        }
    }
    let mime = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream");
    Ok(Json(pds.upload_blob(&auth, mime, &body)?))
}

#[derive(Deserialize)]
pub struct ListMissingBlobsQuery {
    limit: Option<usize>,
    cursor: Option<String>,
}

pub async fn list_missing_blobs(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Query(query): Query<ListMissingBlobsQuery>,
) -> PdsResult<Json<ListMissingBlobsOutput>> {
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(pds.list_missing_blobs(
        &auth,
        query.limit,
        query.cursor.as_deref(),
    )?))
}

#[derive(Deserialize)]
pub struct ResolveHandleQuery {
    handle: String,
}

pub async fn resolve_handle(
    State(pds): State<PdsService>,
    Query(query): Query<ResolveHandleQuery>,
) -> PdsResult<Json<ResolveHandleOutput>> {
    let did = pds.resolve_handle(&query.handle)?;
    Ok(Json(ResolveHandleOutput { did }))
}

pub async fn update_handle(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<UpdateHandleInput>,
) -> PdsResult<StatusCode> {
    reject_proxy_on_protected(&headers, "com.atproto.identity.updateHandle")?;
    let auth = require_access_auth(&pds, &headers)?;
    pds.update_handle(&auth, input.handle)?;
    Ok(StatusCode::OK)
}

pub async fn get_recommended_did_credentials(
    State(pds): State<PdsService>,
    headers: HeaderMap,
) -> PdsResult<Json<GetRecommendedDidCredentialsOutput>> {
    let auth = require_access_auth(&pds, &headers)?;
    Ok(Json(pds.get_recommended_did_credentials(&auth)?))
}

pub async fn get_preferences(
    State(pds): State<PdsService>,
    headers: HeaderMap,
) -> PdsResult<Json<GetPreferencesOutput>> {
    let auth = require_access_auth(&pds, &headers)?;
    let preferences = pds.get_preferences(&auth)?;
    Ok(Json(GetPreferencesOutput { preferences }))
}

pub async fn put_preferences(
    State(pds): State<PdsService>,
    headers: HeaderMap,
    Json(input): Json<PutPreferencesInput>,
) -> PdsResult<StatusCode> {
    let auth = require_access_auth(&pds, &headers)?;
    pds.put_preferences(&auth, &input.preferences)?;
    Ok(StatusCode::OK)
}
