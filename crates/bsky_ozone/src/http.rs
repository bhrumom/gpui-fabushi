//! Axum 0.8 HTTP and WebSocket XRPC routes for `bsky_ozone`.

use std::str::FromStr;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, RawQuery, Request, State};
use axum::http::{HeaderMap, Method, header};
use axum::response::Response;
use axum::routing::{any, get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use atproto_core::cid::CidV1;
use atproto_core::lexicon::com_atproto::label::QueryLabelsOutput;
use atproto_core::lexicon::com_atproto::moderation::{CreateReportInput, CreateReportOutput};
use atproto_core::lexicon::tools_ozone::moderation::{
    EmitEventInput, ModEventView, ModEventViewDetail, QueryEventsOutput, QueryStatusesOutput,
};
use atproto_core::lexicon::tools_ozone::server::GetCapabilitiesOutput;
use atproto_core::lexicon::tools_ozone::team::{
    AddMemberInput, DeleteMemberInput, ListMembersOutput, TeamMember, UpdateMemberInput,
};
use atproto_core::syntax::{AtUri, Did, DidDocument};

use crate::auth::{OzoneCaller, require_team_member};
use crate::config::OzoneMetadata;
use crate::error::{OzoneError, OzoneResult};
use crate::sequencer::{LabelOutbox, LabelOutboxFrame};
use crate::service::OzoneService;
use crate::types::{
    QueryEventsFilter, QueryStatusesFilter, RecordViewDetail, RepoViewDetail, SearchReposOutput,
    parse_review_state,
};

/// Constructs the Axum 0.8 router serving all Ozone & ATProto Labeler endpoints.
pub fn build_router(svc: OzoneService) -> Router {
    Router::new()
        .route("/.well-known/did.json", get(well_known_did))
        .route("/.well-known/ozone-metadata.json", get(well_known_metadata))
        .route("/xrpc/_health", get(health))
        .route(
            "/xrpc/tools.ozone.server.getCapabilities",
            get(get_capabilities),
        )
        .route("/xrpc/tools.ozone.server.getConfig", get(get_config))
        .route("/xrpc/com.atproto.label.queryLabels", get(query_labels))
        .route(
            "/xrpc/com.atproto.label.subscribeLabels",
            any(subscribe_labels),
        )
        .route(
            "/xrpc/com.atproto.moderation.createReport",
            post(create_report),
        )
        .route("/xrpc/tools.ozone.team.addMember", post(add_member))
        .route("/xrpc/tools.ozone.team.updateMember", post(update_member))
        .route("/xrpc/tools.ozone.team.deleteMember", post(delete_member))
        .route("/xrpc/tools.ozone.team.listMembers", get(list_members))
        .route("/xrpc/tools.ozone.moderation.emitEvent", post(emit_event))
        .route("/xrpc/tools.ozone.moderation.queryEvents", get(query_events))
        .route(
            "/xrpc/tools.ozone.moderation.queryStatuses",
            get(query_statuses),
        )
        .route("/xrpc/tools.ozone.moderation.getEvent", get(get_event))
        .route("/xrpc/tools.ozone.moderation.getRecord", get(get_record))
        .route("/xrpc/tools.ozone.moderation.getRepo", get(get_repo))
        .route("/xrpc/tools.ozone.moderation.searchRepos", get(search_repos))
        .with_state(svc)
}

fn auth_header(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
}

fn parse_json_body<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> OzoneResult<T> {
    serde_json::from_slice(bytes)
        .map_err(|e| OzoneError::InvalidRequest(format!("invalid JSON body: {e}")))
}

fn parse_query_pairs(raw: Option<&str>) -> Vec<(String, String)> {
    raw.map(|q| {
        url::form_urlencoded::parse(q.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    })
    .unwrap_or_default()
}

fn first_param<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn parse_bool_param(val: &str, name: &str) -> OzoneResult<bool> {
    match val {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        other => Err(OzoneError::InvalidRequest(format!(
            "invalid boolean parameter '{name}={other}'"
        ))),
    }
}

fn parse_usize_param(val: &str, name: &str) -> OzoneResult<usize> {
    val.parse::<usize>().map_err(|_| {
        OzoneError::InvalidRequest(format!("invalid integer parameter '{name}={val}'"))
    })
}

fn parse_i64_param(val: &str, name: &str) -> OzoneResult<i64> {
    val.parse::<i64>().map_err(|_| {
        OzoneError::InvalidRequest(format!("invalid integer parameter '{name}={val}'"))
    })
}

async fn well_known_did(State(svc): State<OzoneService>) -> Json<DidDocument> {
    Json(svc.did_document())
}

async fn well_known_metadata(State(svc): State<OzoneService>) -> Json<OzoneMetadata> {
    Json(svc.metadata())
}

async fn health() -> Json<Value> {
    Json(json!({ "version": env!("CARGO_PKG_VERSION") }))
}

async fn get_capabilities(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
) -> OzoneResult<Json<GetCapabilitiesOutput>> {
    let caller = match auth_header(&headers) {
        Some(h) => Some(svc.authenticate_header(Some(h), Some("tools.ozone.server.getCapabilities"))?),
        None => None,
    };
    Ok(Json(svc.get_capabilities(caller.as_ref())))
}

async fn get_config(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
) -> OzoneResult<Json<GetCapabilitiesOutput>> {
    let caller = svc.authenticate_header(auth_header(&headers), Some("tools.ozone.server.getConfig"))?;
    require_team_member(&caller)?;
    Ok(Json(svc.get_capabilities(Some(&caller))))
}

async fn query_labels(
    State(svc): State<OzoneService>,
    RawQuery(raw_q): RawQuery,
) -> OzoneResult<Json<QueryLabelsOutput>> {
    let pairs = parse_query_pairs(raw_q.as_deref());
    let mut uri_patterns = Vec::new();
    let mut sources = Vec::new();
    let mut limit: usize = 50;
    let mut cursor: Option<String> = None;

    for (k, v) in pairs {
        match k.as_str() {
            "uriPatterns" | "uriPatterns[]" => {
                if !v.is_empty() {
                    uri_patterns.push(v);
                }
            }
            "sources" | "sources[]" => {
                if !v.is_empty() {
                    sources.push(Did::parse(&v)?);
                }
            }
            "limit" => limit = parse_usize_param(&v, "limit")?,
            "cursor" if !v.is_empty() => cursor = Some(v),
            _ => {}
        }
    }

    let out = svc.query_labels(&uri_patterns, &sources, limit, cursor.as_deref())?;
    Ok(Json(out))
}

async fn subscribe_labels(State(svc): State<OzoneService>, req: Request) -> OzoneResult<Response> {
    if req.method() != Method::GET {
        return Err(OzoneError::MethodNotAllowed(
            "com.atproto.label.subscribeLabels requires GET".to_owned(),
        ));
    }
    let pairs = parse_query_pairs(req.uri().query());
    let cursor = match first_param(&pairs, "cursor") {
        Some(raw) if !raw.trim().is_empty() => Some(parse_i64_param(raw.trim(), "cursor")?),
        _ => None,
    };
    let (mut parts, _) = req.into_parts();
    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &svc)
        .await
        .map_err(|_| {
            OzoneError::UpgradeRequired(
                "WebSocket upgrade required for com.atproto.label.subscribeLabels".to_owned(),
            )
        })?;
    let outbox = svc.open_label_outbox(cursor)?;
    Ok(ws.on_upgrade(move |socket| drive_labels_socket(socket, outbox)))
}

async fn drive_labels_socket(mut socket: WebSocket, mut outbox: LabelOutbox) {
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
                    Ok(Some(LabelOutboxFrame::Data(frame))) => {
                        if socket.send(Message::Binary(frame.into())).await.is_err() {
                            break;
                        }
                    }
                    Ok(Some(LabelOutboxFrame::TerminalError(frame))) => {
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

async fn create_report(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> OzoneResult<Json<CreateReportOutput>> {
    let caller = svc.authenticate_header(
        auth_header(&headers),
        Some("com.atproto.moderation.createReport"),
    )?;
    let input: CreateReportInput = parse_json_body(&body)?;
    Ok(Json(svc.create_report(&caller.did, &input)?))
}

async fn add_member(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> OzoneResult<Json<TeamMember>> {
    let caller =
        svc.authenticate_header(auth_header(&headers), Some("tools.ozone.team.addMember"))?;
    let input: AddMemberInput = parse_json_body(&body)?;
    Ok(Json(svc.add_member(&caller, &input)?))
}

async fn update_member(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> OzoneResult<Json<TeamMember>> {
    let caller = svc.authenticate_header(
        auth_header(&headers),
        Some("tools.ozone.team.updateMember"),
    )?;
    let input: UpdateMemberInput = parse_json_body(&body)?;
    Ok(Json(svc.update_member(&caller, &input)?))
}

async fn delete_member(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> OzoneResult<Json<Value>> {
    let caller = svc.authenticate_header(
        auth_header(&headers),
        Some("tools.ozone.team.deleteMember"),
    )?;
    let input: DeleteMemberInput = parse_json_body(&body)?;
    svc.delete_member(&caller, &input)?;
    Ok(Json(json!({})))
}

async fn list_members(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
    RawQuery(raw_q): RawQuery,
) -> OzoneResult<Json<ListMembersOutput>> {
    let caller = svc.authenticate_header(
        auth_header(&headers),
        Some("tools.ozone.team.listMembers"),
    )?;
    require_team_member(&caller)?;
    let pairs = parse_query_pairs(raw_q.as_deref());
    let limit = match first_param(&pairs, "limit") {
        Some(raw) => parse_usize_param(raw, "limit")?,
        None => 50,
    };
    let cursor = first_param(&pairs, "cursor");
    Ok(Json(svc.list_members(limit, cursor)?))
}

fn normalize_emit_event_payload(mut val: Value, caller: &OzoneCaller) -> Value {
    if let Some(obj) = val.as_object_mut() {
        if !obj.contains_key("createdBy") {
            obj.insert("createdBy".to_owned(), Value::String(caller.did.as_str().to_owned()));
        }
        if let Some(ev) = obj.get_mut("event").and_then(Value::as_object_mut) {
            let ev_type = ev.get("$type").and_then(Value::as_str).unwrap_or("");
            if ev_type == "tools.ozone.moderation.defs#modEventLabel" {
                ev.entry("createLabelVals").or_insert_with(|| json!([]));
                ev.entry("negateLabelVals").or_insert_with(|| json!([]));
            } else if ev_type == "tools.ozone.moderation.defs#modEventTag" {
                ev.entry("add").or_insert_with(|| json!([]));
                ev.entry("remove").or_insert_with(|| json!([]));
            }
        }
    }
    val
}

async fn emit_event(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> OzoneResult<Json<ModEventView>> {
    let caller = svc.authenticate_header(
        auth_header(&headers),
        Some("tools.ozone.moderation.emitEvent"),
    )?;
    let raw_val: Value = parse_json_body(&body)?;
    let normalized = normalize_emit_event_payload(raw_val, &caller);
    let input: EmitEventInput = serde_json::from_value(normalized)
        .map_err(|e| OzoneError::InvalidRequest(format!("invalid emitEvent input: {e}")))?;
    Ok(Json(svc.emit_event(&caller, &input)?))
}

async fn query_events(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
    RawQuery(raw_q): RawQuery,
) -> OzoneResult<Json<QueryEventsOutput>> {
    let caller = svc.authenticate_header(
        auth_header(&headers),
        Some("tools.ozone.moderation.queryEvents"),
    )?;
    require_team_member(&caller)?;
    let pairs = parse_query_pairs(raw_q.as_deref());
    let mut filter = QueryEventsFilter {
        limit: 50,
        ..Default::default()
    };
    for (k, v) in pairs {
        if v.is_empty() {
            continue;
        }
        match k.as_str() {
            "subject" => filter.subject = Some(v),
            "types" | "types[]" => filter.types.push(v),
            "createdBy" => filter.created_by = Some(Did::parse(&v)?),
            "sortDirection" => filter.sort_asc = v.eq_ignore_ascii_case("asc"),
            "hasComment" => filter.has_comment = Some(parse_bool_param(&v, "hasComment")?),
            "limit" => filter.limit = parse_usize_param(&v, "limit")?,
            "cursor" => filter.cursor = Some(parse_i64_param(&v, "cursor")?),
            _ => {}
        }
    }
    Ok(Json(svc.query_events(&filter)?))
}

async fn query_statuses(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
    RawQuery(raw_q): RawQuery,
) -> OzoneResult<Json<QueryStatusesOutput>> {
    let caller = svc.authenticate_header(
        auth_header(&headers),
        Some("tools.ozone.moderation.queryStatuses"),
    )?;
    require_team_member(&caller)?;
    let pairs = parse_query_pairs(raw_q.as_deref());
    let mut filter = QueryStatusesFilter {
        limit: 50,
        ..Default::default()
    };
    for (k, v) in pairs {
        if v.is_empty() {
            continue;
        }
        match k.as_str() {
            "subject" => filter.subject = Some(v),
            "reviewState" => {
                filter.review_state = Some(parse_review_state(&v).ok_or_else(|| {
                    OzoneError::InvalidRequest(format!("invalid reviewState '{v}'"))
                })?);
            }
            "takendown" => filter.takendown = Some(parse_bool_param(&v, "takendown")?),
            "appealed" => filter.appealed = Some(parse_bool_param(&v, "appealed")?),
            "tags" | "tags[]" => filter.tags.push(v),
            "excludeTags" | "excludeTags[]" => filter.exclude_tags.push(v),
            "minPriorityScore" => {
                filter.min_priority_score = Some(parse_usize_param(&v, "minPriorityScore")? as u32);
            }
            "onlyMuted" => filter.only_muted = Some(parse_bool_param(&v, "onlyMuted")?),
            "limit" => filter.limit = parse_usize_param(&v, "limit")?,
            "cursor" => filter.cursor = Some(parse_i64_param(&v, "cursor")?),
            _ => {}
        }
    }
    Ok(Json(svc.query_statuses(&filter)?))
}

async fn get_event(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
    RawQuery(raw_q): RawQuery,
) -> OzoneResult<Json<ModEventViewDetail>> {
    let caller = svc.authenticate_header(
        auth_header(&headers),
        Some("tools.ozone.moderation.getEvent"),
    )?;
    require_team_member(&caller)?;
    let pairs = parse_query_pairs(raw_q.as_deref());
    let raw_id = first_param(&pairs, "id")
        .ok_or_else(|| OzoneError::InvalidRequest("missing required query param 'id'".to_owned()))?;
    let id = parse_i64_param(raw_id, "id")?;
    Ok(Json(svc.get_event(id)?))
}

async fn get_record(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
    RawQuery(raw_q): RawQuery,
) -> OzoneResult<Json<RecordViewDetail>> {
    let caller = svc.authenticate_header(
        auth_header(&headers),
        Some("tools.ozone.moderation.getRecord"),
    )?;
    require_team_member(&caller)?;
    let pairs = parse_query_pairs(raw_q.as_deref());
    let raw_uri = first_param(&pairs, "uri")
        .ok_or_else(|| OzoneError::InvalidRequest("missing required query param 'uri'".to_owned()))?;
    let uri = AtUri::parse(raw_uri)?;
    let cid = match first_param(&pairs, "cid") {
        Some(c) if !c.is_empty() => Some(CidV1::from_str(c)?),
        _ => None,
    };
    Ok(Json(svc.get_record(&uri, cid)?))
}

async fn get_repo(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
    RawQuery(raw_q): RawQuery,
) -> OzoneResult<Json<RepoViewDetail>> {
    let caller = svc.authenticate_header(
        auth_header(&headers),
        Some("tools.ozone.moderation.getRepo"),
    )?;
    require_team_member(&caller)?;
    let pairs = parse_query_pairs(raw_q.as_deref());
    let raw_did = first_param(&pairs, "did")
        .ok_or_else(|| OzoneError::InvalidRequest("missing required query param 'did'".to_owned()))?;
    let did = Did::parse(raw_did)?;
    Ok(Json(svc.get_repo(&did)?))
}

async fn search_repos(
    State(svc): State<OzoneService>,
    headers: HeaderMap,
    RawQuery(raw_q): RawQuery,
) -> OzoneResult<Json<SearchReposOutput>> {
    let caller = svc.authenticate_header(
        auth_header(&headers),
        Some("tools.ozone.moderation.searchRepos"),
    )?;
    require_team_member(&caller)?;
    let pairs = parse_query_pairs(raw_q.as_deref());
    let q = first_param(&pairs, "q").or_else(|| first_param(&pairs, "term"));
    let limit = match first_param(&pairs, "limit") {
        Some(raw) => parse_usize_param(raw, "limit")?,
        None => 50,
    };
    let cursor = first_param(&pairs, "cursor");
    Ok(Json(svc.search_repos(q, limit, cursor)?))
}
