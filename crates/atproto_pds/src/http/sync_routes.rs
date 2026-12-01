//! Axum XRPC & WebSocket handlers for `com.atproto.sync.*` including binary DRISL-CBOR `subscribeRepos`.

use std::str::FromStr;

use axum::Json;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Query, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use atproto_core::cid::CidV1;
use atproto_core::lexicon::com_atproto::sync::{
    GetLatestCommitOutput, GetRepoStatusOutput, ListBlobsOutput, ListReposOutput,
};
use atproto_core::syntax::{Did, Nsid, RecordKey, Tid};

use crate::error::{PdsError, PdsResult};
use crate::sequencer::{FirehoseOutbox, OutboxFrame};
use crate::service::PdsService;

const CONTENT_TYPE_CAR: &str = "application/vnd.ipld.car";

#[derive(Deserialize)]
pub struct GetRepoQuery {
    did: Did,
    since: Option<Tid>,
}

pub async fn get_repo(
    State(pds): State<PdsService>,
    Query(query): Query<GetRepoQuery>,
) -> PdsResult<Response> {
    let car = pds.sync_get_repo(&query.did, query.since.as_ref())?;
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static(CONTENT_TYPE_CAR))],
        car,
    )
        .into_response())
}

pub async fn get_blocks(State(pds): State<PdsService>, uri: Uri) -> PdsResult<Response> {
    let mut did_raw: Option<String> = None;
    let mut cids_raw: Vec<String> = Vec::new();
    for (k, v) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if k == "did" {
            did_raw = Some(v.into_owned());
        } else if k == "cids" {
            for part in v.split(',') {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    cids_raw.push(trimmed.to_owned());
                }
            }
        }
    }
    let did = Did::parse(
        did_raw
            .as_deref()
            .ok_or_else(|| PdsError::InvalidRequest("missing 'did' query parameter".to_owned()))?,
    )?;
    let cids: Vec<CidV1> = cids_raw
        .into_iter()
        .map(|s| CidV1::from_str(&s).map_err(Into::into))
        .collect::<PdsResult<Vec<_>>>()?;

    let car = pds.sync_get_blocks(&did, &cids)?;
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static(CONTENT_TYPE_CAR))],
        car,
    )
        .into_response())
}

#[derive(Deserialize)]
pub struct SyncGetRecordQuery {
    did: Did,
    collection: Nsid,
    rkey: RecordKey,
}

pub async fn get_record(
    State(pds): State<PdsService>,
    Query(query): Query<SyncGetRecordQuery>,
) -> PdsResult<Response> {
    let car = pds.sync_get_record(&query.did, &query.collection, &query.rkey)?;
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static(CONTENT_TYPE_CAR))],
        car,
    )
        .into_response())
}

#[derive(Deserialize)]
pub struct GetBlobQuery {
    did: Did,
    cid: String,
}

/// `GET /xrpc/com.atproto.sync.getBlob` — strictly enforces sandboxed CSP & `nosniff`.
pub async fn get_blob(
    State(pds): State<PdsService>,
    Query(query): Query<GetBlobQuery>,
) -> PdsResult<Response> {
    let cid = CidV1::from_str(&query.cid)?;
    let (mime_type, bytes) = pds.sync_get_blob(&query.did, &cid)?;
    let ct = HeaderValue::from_str(&mime_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, ct),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'; sandbox"),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize)]
pub struct ListBlobsQuery {
    did: Did,
    since: Option<Tid>,
    limit: Option<usize>,
    cursor: Option<String>,
}

pub async fn list_blobs(
    State(pds): State<PdsService>,
    Query(query): Query<ListBlobsQuery>,
) -> PdsResult<Json<ListBlobsOutput>> {
    Ok(Json(pds.sync_list_blobs(
        &query.did,
        query.since.as_ref(),
        query.limit,
        query.cursor.as_deref(),
    )?))
}

#[derive(Deserialize)]
pub struct ListReposQuery {
    limit: Option<usize>,
    cursor: Option<String>,
}

pub async fn list_repos(
    State(pds): State<PdsService>,
    Query(query): Query<ListReposQuery>,
) -> PdsResult<Json<ListReposOutput>> {
    Ok(Json(pds.sync_list_repos(query.limit, query.cursor.as_deref())?))
}

#[derive(Deserialize)]
pub struct SyncDidQuery {
    did: Did,
}

pub async fn get_latest_commit(
    State(pds): State<PdsService>,
    Query(query): Query<SyncDidQuery>,
) -> PdsResult<Json<GetLatestCommitOutput>> {
    Ok(Json(pds.sync_get_latest_commit(&query.did)?))
}

pub async fn get_repo_status(
    State(pds): State<PdsService>,
    Query(query): Query<SyncDidQuery>,
) -> PdsResult<Json<GetRepoStatusOutput>> {
    Ok(Json(pds.sync_get_repo_status(&query.did)?))
}

/// `ANY /xrpc/com.atproto.sync.subscribeRepos` — enforces `405` on non-GET, `426` on non-WS,
/// and streams strict 2-item concatenated DRISL-CBOR binary WebSocket frames via 3-phase `Outbox`.
pub async fn subscribe_repos(State(pds): State<PdsService>, req: Request) -> PdsResult<Response> {
    if req.method() != Method::GET {
        return Err(PdsError::MethodNotAllowed(
            "com.atproto.sync.subscribeRepos requires GET".to_owned(),
        ));
    }

    let cursor = parse_cursor_param(req.uri().query())?;
    let (mut parts, _) = req.into_parts();
    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &pds)
        .await
        .map_err(|_| {
            PdsError::UpgradeRequired(
                "WebSocket upgrade required for com.atproto.sync.subscribeRepos".to_owned(),
            )
        })?;

    let outbox = pds.sequencer().open_outbox(cursor)?;
    Ok(ws.on_upgrade(move |socket| drive_firehose_socket(socket, outbox)))
}

fn parse_cursor_param(query: Option<&str>) -> PdsResult<Option<i64>> {
    let Some(q) = query else {
        return Ok(None);
    };
    for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
        if k == "cursor" {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let parsed = trimmed.parse::<i64>().map_err(|_| {
                PdsError::InvalidRequest(format!("invalid cursor '{trimmed}': expected integer"))
            })?;
            return Ok(Some(parsed));
        }
    }
    Ok(None)
}

async fn drive_firehose_socket(mut socket: WebSocket, mut outbox: FirehoseOutbox) {
    loop {
        tokio::select! {
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
            next = outbox.next_frame() => {
                match next {
                    Ok(Some(OutboxFrame::Data(frame))) => {
                        if socket.send(Message::Binary(frame.into())).await.is_err() {
                            break;
                        }
                    }
                    Ok(Some(OutboxFrame::TerminalError(frame))) => {
                        let _ = socket.send(Message::Binary(frame.into())).await;
                        let _ = socket.send(Message::Close(None)).await;
                        break;
                    }
                    Ok(None) | Err(_) => {
                        let _ = socket.send(Message::Close(None)).await;
                        break;
                    }
                }
            }
        }
    }
}
