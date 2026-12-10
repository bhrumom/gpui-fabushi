//! Community feed, algorithm preferences, and engagement signal endpoints.

use crate::atproto_bridge::projector::{enrich_feed_response_value, sync_report_to_ozone};
use crate::routes::community::{
    ActorAuth, ensure_post_publicly_interactable_conn, map_community_err,
    sanitize_post_embedded_refs_conn,
};
use crate::server::AppState;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use chrono::Utc;
use gpui_telegram_community::store::ops;
use gpui_telegram_proto::community_contracts::{
    AlgoPreferencesDto, EngagementSignalKind, FeedQueryParams, RecordSignalRequest,
};
use std::sync::Arc;

pub async fn get_feed(
    auth: ActorAuth,
    State(state): State<Arc<AppState>>,
    Query(mut query): Query<FeedQueryParams>,
) -> Response {
    if let Some(ref raw_actor) = query.actor {
        query.actor = Some(crate::routes::community::hermes_bridge::resolve_did_to_actor_id(
            &state.db, raw_actor,
        ));
    }
    let req = query.into_feed_request();
    let now_ms = Utc::now().timestamp_millis();
    match state.db.pool().with_reader(|conn| {
        let mut resp = ops::get_feed_conn(conn, &auth.actor_id, &req, now_ms)?;
        for item in &mut resp.items {
            sanitize_post_embedded_refs_conn(conn, &mut item.post);
        }
        Ok(resp)
    }) {
        Ok(resp) => {
            let mut val = serde_json::to_value(resp).unwrap_or_default();
            enrich_feed_response_value(&state.db, &mut val);
            (StatusCode::OK, Json(val)).into_response()
        }
        Err(e) => map_community_err(e),
    }
}

pub async fn get_algo_prefs(auth: ActorAuth, State(state): State<Arc<AppState>>) -> Response {
    match state
        .db
        .pool()
        .with_reader(|conn| ops::get_algo_prefs_conn(conn, &auth.actor_id))
    {
        Ok(prefs) => (StatusCode::OK, Json(prefs)).into_response(),
        Err(e) => map_community_err(e),
    }
}

pub async fn put_algo_prefs(
    auth: ActorAuth,
    State(state): State<Arc<AppState>>,
    Json(prefs): Json<AlgoPreferencesDto>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .pool()
        .with_transaction(|tx| ops::put_algo_prefs_tx(tx, &auth.actor_id, &prefs, now_ms))
    {
        Ok(saved) => (StatusCode::OK, Json(saved)).into_response(),
        Err(e) => map_community_err(e),
    }
}

pub async fn record_signal(
    auth: ActorAuth,
    State(state): State<Arc<AppState>>,
    Json(mut req): Json<RecordSignalRequest>,
) -> Response {
    req.post_id = req.post_id.trim().to_string();
    let caller_uid = auth.caller_user_id.or_else(|| {
        auth.owner_user_id
            .and_then(|u| u64::try_from(u).ok())
            .filter(|&u| u > 0)
            .map(gpui_telegram_core::types::UserId)
    });

    if req.kind == EngagementSignalKind::Report {
        if let Some(uid) = caller_uid {
            if state.config.enforces_live_moderation()
                || fabushi_subscription::routing::HostedRoutingPool::from_env().is_ready()
                || crate::routes::moderation::has_test_moderation_override()
            {
                let reason_text = req.reason.clone().unwrap_or_default();
                let category = gpui_telegram_proto::ReportReasonCategory::parse(&reason_text)
                    .unwrap_or(gpui_telegram_proto::ReportReasonCategory::Other);
                let report_req = gpui_telegram_proto::SubmitContentReportRequest {
                    domain: gpui_telegram_proto::ModerationContentDomain::CommunityPost,
                    target_id: req.post_id.clone(),
                    reason_category: category,
                    reason_detail: reason_text,
                    evidence_urls: Vec::new(),
                };
                return match crate::routes::moderation::execute_content_report(
                    &state,
                    uid,
                    &report_req,
                )
                .await
                {
                    Ok(report_resp) => {
                        sync_report_to_ozone(
                            &state,
                            &auth.actor,
                            &req.post_id,
                            req.reason.as_deref(),
                        )
                        .await;
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "recorded": true,
                                "post_id": req.post_id,
                                "kind": "report",
                                "report_id": report_resp.report_id,
                                "status": report_resp.status,
                                "takedown_applied": report_resp.takedown_applied,
                                "billed_to_reporter": report_resp.billed_to_reporter,
                                "notification_sent": report_resp.notification_sent,
                                "verdict": report_resp.verdict,
                                "message_zh": report_resp.message_zh,
                                "message_en": report_resp.message_en,
                            })),
                        )
                            .into_response()
                    }
                    Err(resp) => resp,
                };
            }
        }
    }

    let now_ms = Utc::now().timestamp_millis();
    match state.db.pool().with_transaction(|tx| {
        if req.kind == EngagementSignalKind::Report {
            let _ = ensure_post_publicly_interactable_conn(tx, &req.post_id)?;
        }
        ops::record_signal_tx(tx, &auth.actor_id, &req, now_ms)
    }) {
        Ok(resp) => {
            if req.kind == EngagementSignalKind::Report {
                sync_report_to_ozone(&state, &auth.actor, &req.post_id, req.reason.as_deref())
                    .await;
            }
            if let Some(uid) = caller_uid {
                crate::routes::moments_reco_bridge::forward_community_signal_to_feedgen_and_harness(
                    &state,
                    uid,
                    &auth.actor_id,
                    &req,
                );
            }
            (StatusCode::OK, Json(resp)).into_response()
        }
        Err(e) => map_community_err(e),
    }
}
