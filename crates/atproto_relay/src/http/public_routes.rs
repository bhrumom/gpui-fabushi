//! Public XRPC, global firehose WS, Jetstream WS `/subscribe`, health, and Prometheus `/metrics` handlers.

use axum::Json;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Query, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use atproto_core::lexicon::com_atproto::sync::{
    GetLatestCommitOutput, GetRepoStatusOutput, HostInfo, ListHostsOutput, ListReposOutput,
    RequestCrawlInput,
};
use atproto_core::syntax::{Did, Tid};

use crate::error::{RelayError, RelayResult};
use crate::jetstream::{drive_jetstream_socket, parse_jetstream_query};
use crate::metrics::{ConsumerGuard, ConsumerKind};
use crate::sequencer::{OutboxFrame, RelayFirehoseOutbox};
use crate::service::RelayService;

/// `GET /xrpc/_health` and `GET /_health`.
pub async fn health(State(relay): State<RelayService>) -> RelayResult<Json<serde_json::Value>> {
    relay.store().health_check()?;
    Ok(Json(json!({
        "version": env!("CARGO_PKG_VERSION")
    })))
}

/// `GET /metrics` — Prometheus text exposition format.
pub async fn metrics(State(relay): State<RelayService>) -> RelayResult<Response> {
    let hosts_total = relay.store().count_hosts()?;
    let repos_total = relay.store().count_repos()?;
    let body = relay.metrics().render_prometheus(hosts_total, repos_total);
    Ok((
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        )],
        body,
    )
        .into_response())
}

/// `POST /xrpc/com.atproto.sync.requestCrawl`.
pub async fn request_crawl(
    State(relay): State<RelayService>,
    Json(input): Json<RequestCrawlInput>,
) -> RelayResult<StatusCode> {
    let _ = relay.request_crawl_public(&input.hostname).await?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
pub struct PageQuery {
    limit: Option<usize>,
    cursor: Option<String>,
}

/// `GET /xrpc/com.atproto.sync.listHosts`.
pub async fn list_hosts(
    State(relay): State<RelayService>,
    Query(query): Query<PageQuery>,
) -> RelayResult<Json<ListHostsOutput>> {
    Ok(Json(relay.list_hosts(query.limit, query.cursor.as_deref())?))
}

#[derive(Deserialize)]
pub struct HostStatusQuery {
    hostname: String,
}

/// `GET /xrpc/com.atproto.sync.getHostStatus?hostname=...`.
pub async fn get_host_status(
    State(relay): State<RelayService>,
    Query(query): Query<HostStatusQuery>,
) -> RelayResult<Json<HostInfo>> {
    Ok(Json(relay.get_host_status(&query.hostname)?))
}

/// `GET /xrpc/com.atproto.sync.listRepos`.
pub async fn list_repos(
    State(relay): State<RelayService>,
    Query(query): Query<PageQuery>,
) -> RelayResult<Json<ListReposOutput>> {
    Ok(Json(relay.list_repos(query.limit, query.cursor.as_deref())?))
}

#[derive(Deserialize)]
pub struct GetRepoQuery {
    did: Did,
    since: Option<Tid>,
}

/// `GET /xrpc/com.atproto.sync.getRepo?did=...&since=...` — `302 Found` redirect to upstream PDS.
pub async fn get_repo(
    State(relay): State<RelayService>,
    Query(query): Query<GetRepoQuery>,
) -> RelayResult<Response> {
    let location = relay.get_repo_redirect_url(&query.did, query.since.as_ref())?;
    let loc_header = HeaderValue::from_str(&location)
        .map_err(|e| RelayError::Internal(format!("invalid redirect Location '{location}': {e}")))?;
    Ok((StatusCode::FOUND, [(header::LOCATION, loc_header)]).into_response())
}

#[derive(Deserialize)]
pub struct DidQuery {
    did: Did,
}

/// `GET /xrpc/com.atproto.sync.getRepoStatus?did=...`.
pub async fn get_repo_status(
    State(relay): State<RelayService>,
    Query(query): Query<DidQuery>,
) -> RelayResult<Json<GetRepoStatusOutput>> {
    Ok(Json(relay.get_repo_status(&query.did)?))
}

/// `GET /xrpc/com.atproto.sync.getLatestCommit?did=...`.
pub async fn get_latest_commit(
    State(relay): State<RelayService>,
    Query(query): Query<DidQuery>,
) -> RelayResult<Json<GetLatestCommitOutput>> {
    Ok(Json(relay.get_latest_commit(&query.did)?))
}

/// `ANY /xrpc/com.atproto.sync.subscribeRepos` — global monotonic DRISL-CBOR firehose WS.
pub async fn subscribe_repos(
    State(relay): State<RelayService>,
    req: Request,
) -> RelayResult<Response> {
    if req.method() != Method::GET {
        return Err(RelayError::MethodNotAllowed(
            "com.atproto.sync.subscribeRepos requires GET".to_owned(),
        ));
    }

    let cursor = parse_cursor_param(req.uri().query())?;
    let remote_addr = extract_remote_hint(req.headers());
    let (mut parts, _) = req.into_parts();
    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &relay)
        .await
        .map_err(|_| {
            RelayError::UpgradeRequired(
                "WebSocket upgrade required for com.atproto.sync.subscribeRepos".to_owned(),
            )
        })?;

    let outbox = relay.sequencer().open_outbox(cursor)?;
    let guard = relay
        .metrics()
        .register_consumer(ConsumerKind::Firehose, remote_addr, cursor);
    Ok(ws.on_upgrade(move |socket| drive_firehose_socket(socket, outbox, guard)))
}

/// `ANY /subscribe` — Jetstream JSON/zstd WebSocket stream.
pub async fn jetstream_subscribe(
    State(relay): State<RelayService>,
    req: Request,
) -> RelayResult<Response> {
    if req.method() != Method::GET {
        return Err(RelayError::MethodNotAllowed(
            "Jetstream /subscribe requires GET".to_owned(),
        ));
    }

    let params = parse_jetstream_query(req.uri().query(), req.headers())?;
    let remote_addr = extract_remote_hint(req.headers());
    let (mut parts, _) = req.into_parts();
    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &relay)
        .await
        .map_err(|_| {
            RelayError::UpgradeRequired("WebSocket upgrade required for Jetstream /subscribe".to_owned())
        })?;

    let guard = relay
        .metrics()
        .register_consumer(ConsumerKind::Jetstream, remote_addr, params.cursor);
    let store = relay.store().clone();
    let sequencer = relay.sequencer().clone();
    let live_rx = sequencer.subscribe_jetstream_internal();
    let initial_last_id = store.latest_jetstream_id().unwrap_or(0);
    let zstd_dict = relay.config().zstd_dictionary.clone();

    Ok(ws.on_upgrade(move |socket| {
        drive_jetstream_socket(
            socket,
            store,
            sequencer,
            live_rx,
            initial_last_id,
            params,
            zstd_dict,
            guard,
        )
    }))
}

fn parse_cursor_param(query: Option<&str>) -> RelayResult<Option<i64>> {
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
                RelayError::InvalidRequest(format!("invalid cursor '{trimmed}': expected integer"))
            })?;
            return Ok(Some(parsed));
        }
    }
    Ok(None)
}

fn extract_remote_hint(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get("x-forwarded-for")
        .or_else(|| headers.get(header::USER_AGENT))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

async fn drive_firehose_socket(
    mut socket: WebSocket,
    mut outbox: RelayFirehoseOutbox,
    guard: ConsumerGuard,
) {
    loop {
        tokio::select! {
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                }
            }
            next = outbox.next_frame() => {
                match next {
                    Ok(Some(OutboxFrame::Data(frame))) => {
                        if socket.send(Message::Binary(frame.into())).await.is_err() {
                            break;
                        }
                        guard.record_event_sent();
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
