//! Canonical HTTP routes for Fabushi Proactive Butler (`/api/v1/fabushi/proactive/*`).
//!
//! All 10 endpoints strictly require `AuthBearer` and isolate state per authenticated user
//! via `state.try_harness_workspace_for_user(auth.user_id)` (zero fallback to shared IDs).

use std::sync::Arc;

use axum::{
    Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, post},
};
use chrono::Utc;
use fabushi_harness::proactive::{
    CommitmentKind, CreateCommitmentInput, OccurrenceKind, ProactiveBudgetSnapshot,
    ProactiveCheckRun, ProactiveCommitment, ProactiveError, ProactiveFeedbackKind, Tier0ProbeKind,
    Tier0ProbeSpec, UpdateCommitmentPatch,
};
use fabushi_harness::security::BotRuntimePolicy;
use gpui_telegram_proto::fabushi_proactive_contracts::{
    FabushiProactiveBudgetDto, FabushiProactiveCheckRunDto, FabushiProactiveCommitmentDto,
    FabushiProactiveCommitmentResponse, FabushiProactiveCreateRequest,
    FabushiProactiveDreamingResponse, FabushiProactiveFeedbackRequest,
    FabushiProactiveFeedbackResponse, FabushiProactiveListResponse, FabushiProactivePolicyDto,
    FabushiProactivePolicyResponse, FabushiProactiveProbeDto, FabushiProactiveSnoozeRequest,
    FabushiProactiveStatusResponse, FabushiProactiveTriggerResponse,
};
use serde::Deserialize;

use crate::db::moments_store::OFFICIAL_DEFAULT_BOT_USER_ID;
use crate::routes::err_resp;
use crate::server::{AppState, AuthBearer};

const MAX_PROACTIVE_BODY_BYTES: usize = 256 * 1024;
const DEFAULT_COMMITMENTS_LIMIT: usize = 50;
const MAX_COMMITMENTS_LIMIT: usize = 200;
const DEFAULT_STATUS_RUNS_LIMIT: usize = 25;
const DEFAULT_SUPPRESS_DAYS: u32 = 7;
const DAY_MS: i64 = 24 * 60 * 60 * 1_000;

#[derive(Debug, Default, Deserialize)]
pub struct ProactiveBotQuery {
    pub bot_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ProactiveListQuery {
    pub bot_id: Option<String>,
    pub include_closed: Option<bool>,
    pub limit: Option<usize>,
}

/// Builds the Axum router mounting all 10 canonical `/api/v1/fabushi/proactive/*` routes.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/fabushi/proactive/status", get(proactive_status_get))
        .route(
            "/api/v1/fabushi/proactive/commitments",
            get(proactive_commitments_list).post(proactive_commitments_create),
        )
        .route(
            "/api/v1/fabushi/proactive/commitments/{id}/snooze",
            post(proactive_commitment_snooze),
        )
        .route(
            "/api/v1/fabushi/proactive/commitments/{id}/cancel",
            post(proactive_commitment_cancel),
        )
        .route(
            "/api/v1/fabushi/proactive/commitments/{id}/trigger",
            post(proactive_commitment_trigger),
        )
        .route(
            "/api/v1/fabushi/proactive/policy",
            get(proactive_policy_get).put(proactive_policy_put),
        )
        .route(
            "/api/v1/fabushi/proactive/feedback",
            post(proactive_feedback_post),
        )
        .route(
            "/api/v1/fabushi/proactive/dreaming",
            post(proactive_dreaming_post),
        )
        .layer(DefaultBodyLimit::max(MAX_PROACTIVE_BODY_BYTES))
}

fn default_bot_id() -> String {
    OFFICIAL_DEFAULT_BOT_USER_ID.to_string()
}

fn resolve_bot_id(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(default_bot_id)
}

fn map_proactive_err(err: ProactiveError) -> Response {
    match err {
        ProactiveError::InvalidArgument(msg) => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_proactive_argument", &msg)
        }
        ProactiveError::NotFound(msg) => {
            err_resp(StatusCode::NOT_FOUND, "proactive_not_found", &msg)
        }
        ProactiveError::LimitExceeded(msg) => err_resp(
            StatusCode::TOO_MANY_REQUESTS,
            "proactive_limit_exceeded",
            &msg,
        ),
        ProactiveError::BudgetExhausted(msg) => err_resp(
            StatusCode::TOO_MANY_REQUESTS,
            "proactive_budget_exhausted",
            &msg,
        ),
        ProactiveError::Unavailable(msg) => err_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            "proactive_unavailable",
            &msg,
        ),
        other => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "proactive_internal_error",
            &other.to_string(),
        ),
    }
}

fn policy_to_dto(bot_id: &str, policy: BotRuntimePolicy) -> FabushiProactivePolicyDto {
    FabushiProactivePolicyDto {
        bot_id: bot_id.to_string(),
        proactive_enabled: policy.proactive_enabled,
        proactive_idle_only: policy.proactive_idle_only,
        quiet_hours_enabled: policy.quiet_hours_enabled,
        quiet_hours_start_hour: policy.quiet_hours_start_hour,
        quiet_hours_end_hour: policy.quiet_hours_end_hour,
        quiet_hours_tz: policy.quiet_hours_tz,
        daily_proactive_token_cap: policy.daily_proactive_token_cap,
        daily_chat_nudge_cap: policy.daily_chat_nudge_cap,
        daily_moment_cap: policy.daily_moment_cap,
        min_chat_cooldown_secs: policy.min_chat_cooldown_secs,
        dreaming_enabled: policy.dreaming_enabled,
        allow_autonomous_moments: policy.allow_autonomous_moments,
    }
}

fn probe_to_dto(probe: Tier0ProbeSpec) -> FabushiProactiveProbeDto {
    FabushiProactiveProbeDto {
        kind: probe.kind.as_str().to_string(),
        target: probe.target,
        expected_pattern: probe.expected_pattern,
        interval_secs: probe.interval_secs,
    }
}

fn probe_from_dto(dto: FabushiProactiveProbeDto) -> Tier0ProbeSpec {
    Tier0ProbeSpec {
        kind: Tier0ProbeKind::parse(&dto.kind),
        target: dto.target,
        expected_pattern: dto.expected_pattern,
        interval_secs: dto.interval_secs,
    }
}

fn commitment_to_dto(c: ProactiveCommitment) -> FabushiProactiveCommitmentDto {
    FabushiProactiveCommitmentDto {
        id: c.id,
        bot_id: c.bot_id,
        chat_id: c.chat_id,
        title: c.title,
        goal: c.goal,
        kind: c.kind.as_str().to_string(),
        occurrence: c.occurrence.as_str().to_string(),
        status: c.status.as_str().to_string(),
        priority: c.priority,
        probe: probe_to_dto(c.probe),
        next_check_at_ms: c.next_check_at_ms,
        expires_at_ms: c.expires_at_ms,
        last_checked_at_ms: c.last_checked_at_ms,
        last_summary: c.last_summary,
        coalesce_key: c.coalesce_key,
        check_count: c.check_count,
        max_checks: c.max_checks,
        backoff_step: c.backoff_step,
        consecutive_failures: c.consecutive_failures,
        created_at_ms: c.created_at_ms,
        updated_at_ms: c.updated_at_ms,
    }
}

fn budget_to_dto(b: ProactiveBudgetSnapshot) -> FabushiProactiveBudgetDto {
    FabushiProactiveBudgetDto {
        bot_id: b.bot_id,
        day_key: b.day_key,
        tokens_used: b.tokens_used,
        tokens_cap: b.tokens_cap,
        chat_nudges_used: b.chat_nudges_used,
        chat_nudges_cap: b.chat_nudges_cap,
        moments_used: b.moments_used,
        moments_cap: b.moments_cap,
        tier0_checks: b.tier0_checks,
        tier2_llm_wakes: b.tier2_llm_wakes,
        quiet_hours_active: b.quiet_hours_active,
        active_commitments: b.active_commitments,
        waiting_user_commitments: b.waiting_user_commitments,
    }
}

fn run_to_dto(r: ProactiveCheckRun) -> FabushiProactiveCheckRunDto {
    FabushiProactiveCheckRunDto {
        id: r.id,
        commitment_id: r.commitment_id,
        bot_id: r.bot_id,
        tier_reached: r.tier_reached,
        outcome_kind: r.outcome_kind,
        delivery_channel: r.delivery_channel.as_str().to_string(),
        tokens_used: r.tokens_used,
        duration_ms: r.duration_ms,
        detail: r.detail,
        created_at_ms: r.created_at_ms,
    }
}

/// `GET /api/v1/fabushi/proactive/status?bot_id=...`
async fn proactive_status_get(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Query(query): Query<ProactiveBotQuery>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let bot_id = resolve_bot_id(query.bot_id.as_deref());
    let policy = policy_to_dto(&bot_id, ws.proactive_service.get_policy(&bot_id));
    let budget = match ws.proactive_service.get_budget_snapshot(&bot_id) {
        Ok(b) => budget_to_dto(b),
        Err(err) => return map_proactive_err(err),
    };
    let commitments = match ws
        .proactive_service
        .list_commitments(Some(&bot_id), false, DEFAULT_COMMITMENTS_LIMIT)
    {
        Ok(list) => list.into_iter().map(commitment_to_dto).collect(),
        Err(err) => return map_proactive_err(err),
    };
    let recent_runs = match ws
        .proactive_service
        .list_recent_runs(Some(&bot_id), DEFAULT_STATUS_RUNS_LIMIT)
    {
        Ok(runs) => runs.into_iter().map(run_to_dto).collect(),
        Err(err) => return map_proactive_err(err),
    };

    Json(FabushiProactiveStatusResponse {
        policy,
        budget,
        commitments,
        recent_runs,
    })
    .into_response()
}

/// `GET /api/v1/fabushi/proactive/commitments?bot_id=...&include_closed=...&limit=...`
async fn proactive_commitments_list(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Query(query): Query<ProactiveListQuery>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let bot_id_opt = query
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let include_closed = query.include_closed.unwrap_or(false);
    let limit = query
        .limit
        .unwrap_or(DEFAULT_COMMITMENTS_LIMIT)
        .clamp(1, MAX_COMMITMENTS_LIMIT);

    match ws
        .proactive_service
        .list_commitments(bot_id_opt, include_closed, limit)
    {
        Ok(list) => Json(FabushiProactiveListResponse {
            commitments: list.into_iter().map(commitment_to_dto).collect(),
        })
        .into_response(),
        Err(err) => map_proactive_err(err),
    }
}

/// `POST /api/v1/fabushi/proactive/commitments`
async fn proactive_commitments_create(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Json(req): Json<FabushiProactiveCreateRequest>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let bot_id = resolve_bot_id(req.bot_id.as_deref());
    let input = CreateCommitmentInput {
        bot_id,
        chat_id: req.chat_id,
        title: req.title,
        goal: req.goal,
        kind: CommitmentKind::parse(&req.kind),
        occurrence: req
            .occurrence
            .as_deref()
            .map(OccurrenceKind::parse)
            .unwrap_or(OccurrenceKind::Once),
        priority: req.priority,
        probe: req.probe.map(probe_from_dto),
        next_check_at_ms: req.next_check_at_ms,
        check_in_secs: req.check_in_secs,
        expires_at_ms: None,
        expires_in_secs: req.expires_in_secs,
        coalesce_key: req.coalesce_key,
        max_checks: req.max_checks,
        scratch_json: None,
        evidence_refs_json: None,
    };

    match ws.proactive_service.create_commitment(input) {
        Ok(created) => (
            StatusCode::CREATED,
            Json(FabushiProactiveCommitmentResponse {
                commitment: commitment_to_dto(created),
            }),
        )
            .into_response(),
        Err(err) => map_proactive_err(err),
    }
}

/// `POST /api/v1/fabushi/proactive/commitments/{id}/snooze`
async fn proactive_commitment_snooze(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(id): Path<String>,
    Json(req): Json<FabushiProactiveSnoozeRequest>,
) -> Response {
    let cid = id.trim();
    if cid.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_commitment_id",
            "Commitment id cannot be empty",
        );
    }
    if req.duration_secs == 0 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_proactive_argument",
            "duration_secs must be > 0",
        );
    }
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let mut snoozed = match ws
        .proactive_service
        .snooze_commitment(cid, req.duration_secs)
    {
        Ok(c) => c,
        Err(err) => return map_proactive_err(err),
    };
    if let Some(reason) = req
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(400).collect::<String>())
    {
        if let Ok(updated) = ws.proactive_service.update_commitment(
            &snoozed.id,
            UpdateCommitmentPatch {
                last_summary: Some(Some(reason)),
                ..Default::default()
            },
        ) {
            snoozed = updated;
        }
    }
    Json(FabushiProactiveCommitmentResponse {
        commitment: commitment_to_dto(snoozed),
    })
    .into_response()
}

/// `POST /api/v1/fabushi/proactive/commitments/{id}/cancel`
async fn proactive_commitment_cancel(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(id): Path<String>,
) -> Response {
    let cid = id.trim();
    if cid.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_commitment_id",
            "Commitment id cannot be empty",
        );
    }
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    match ws.proactive_service.cancel_commitment(cid) {
        Ok(cancelled) => Json(FabushiProactiveCommitmentResponse {
            commitment: commitment_to_dto(cancelled),
        })
        .into_response(),
        Err(err) => map_proactive_err(err),
    }
}

/// `POST /api/v1/fabushi/proactive/commitments/{id}/trigger`
async fn proactive_commitment_trigger(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(id): Path<String>,
) -> Response {
    let cid = id.trim();
    if cid.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_commitment_id",
            "Commitment id cannot be empty",
        );
    }
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let report = match ws.proactive_service.evaluate_commitment_now(cid).await {
        Ok(r) => r,
        Err(err) => return map_proactive_err(err),
    };
    // Synchronously mirror any newly published butler Moment into `fabushi_moments_posts`
    // (idempotent with the background event mirror) so immediate reads see it without race.
    if let Some(ref post_id) = report.published_post_id {
        if let Ok(Some(post)) = ws.feed.get_post(post_id) {
            crate::routes::fabushi_moments::persist_harness_feed_post_to_server_moments_with_butler_meta(
                &state.db,
                Some(auth.user_id.0 as i64),
                Some(ws.feed.as_ref()),
                &post,
                None,
                Some(&report.commitment.id),
            );
        }
    }
    Json(FabushiProactiveTriggerResponse {
        commitment: commitment_to_dto(report.commitment),
        tier_reached: report.tier_reached,
        outcome_kind: report.outcome_kind,
        delivery_channel: report.delivery_channel.as_str().to_string(),
        detail: report.detail,
    })
    .into_response()
}

/// `GET /api/v1/fabushi/proactive/policy?bot_id=...`
async fn proactive_policy_get(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Query(query): Query<ProactiveBotQuery>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let bot_id = resolve_bot_id(query.bot_id.as_deref());
    let policy = ws.proactive_service.get_policy(&bot_id);
    Json(FabushiProactivePolicyResponse {
        policy: policy_to_dto(&bot_id, policy),
    })
    .into_response()
}

/// `PUT /api/v1/fabushi/proactive/policy`
async fn proactive_policy_put(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Json(req): Json<FabushiProactivePolicyDto>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let bot_id = resolve_bot_id(Some(req.bot_id.as_str()));
    let updated = match ws.proactive_service.update_policy(&bot_id, |policy| {
        policy.proactive_enabled = req.proactive_enabled;
        policy.proactive_idle_only = req.proactive_idle_only;
        policy.quiet_hours_enabled = req.quiet_hours_enabled;
        policy.quiet_hours_start_hour = req.quiet_hours_start_hour;
        policy.quiet_hours_end_hour = req.quiet_hours_end_hour;
        policy.quiet_hours_tz = req.quiet_hours_tz.clone();
        policy.daily_proactive_token_cap = req.daily_proactive_token_cap;
        policy.daily_chat_nudge_cap = req.daily_chat_nudge_cap;
        policy.daily_moment_cap = req.daily_moment_cap;
        policy.min_chat_cooldown_secs = req.min_chat_cooldown_secs;
        policy.dreaming_enabled = req.dreaming_enabled;
        policy.allow_autonomous_moments = req.allow_autonomous_moments;
    }) {
        Ok(saved) => saved,
        Err(err) => return map_proactive_err(err),
    };
    Json(FabushiProactivePolicyResponse {
        policy: policy_to_dto(&bot_id, updated),
    })
    .into_response()
}

/// `POST /api/v1/fabushi/proactive/feedback`
async fn proactive_feedback_post(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Json(req): Json<FabushiProactiveFeedbackRequest>,
) -> Response {
    let Some(feedback) = ProactiveFeedbackKind::parse(&req.feedback) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_proactive_feedback",
            "feedback must be one of: accepted, dismissed, snoozed, muted_topic",
        );
    };
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };

    let commitment_opt = req
        .commitment_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|cid| ws.proactive_service.get_commitment(cid).ok().flatten());
    let bot_id = req
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| commitment_opt.as_ref().map(|c| c.bot_id.clone()))
        .unwrap_or_else(default_bot_id);
    let category_key = commitment_opt
        .as_ref()
        .and_then(|c| {
            c.coalesce_key
                .clone()
                .or_else(|| Some(c.kind.as_str().to_string()))
        })
        .or_else(|| {
            req.post_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });

    let now_ms = Utc::now().timestamp_millis();
    let suppression_expires_at_ms = match feedback {
        ProactiveFeedbackKind::Dismissed | ProactiveFeedbackKind::MutedTopic => {
            let days = i64::from(req.suppress_days.unwrap_or(DEFAULT_SUPPRESS_DAYS).clamp(1, 30));
            Some(now_ms.saturating_add(days.saturating_mul(DAY_MS)))
        }
        ProactiveFeedbackKind::Accepted | ProactiveFeedbackKind::Snoozed => None,
    };

    let updated = match ws.proactive_service.record_feedback(
        &bot_id,
        req.commitment_id.as_deref(),
        req.dedup_hash.as_deref(),
        category_key.as_deref(),
        feedback,
        req.suppress_days,
    ) {
        Ok(n) => n,
        Err(err) => return map_proactive_err(err),
    };

    if matches!(
        feedback,
        ProactiveFeedbackKind::Dismissed | ProactiveFeedbackKind::MutedTopic
    ) {
        if let Some(pid) = req
            .post_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = state.db.upsert_moment_viewer_feedback(
                pid,
                auth.user_id.0 as i64,
                Some(true),
                Some(true),
                None,
                None,
                feedback.as_str(),
                None,
            );
        }
    }

    Json(FabushiProactiveFeedbackResponse {
        ok: true,
        recorded: updated > 0,
        commitment_id: req.commitment_id,
        suppression_expires_at_ms,
    })
    .into_response()
}

/// `POST /api/v1/fabushi/proactive/dreaming?bot_id=...`
async fn proactive_dreaming_post(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Query(query): Query<ProactiveBotQuery>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let bot_id_opt = query
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let report = match ws.proactive_service.run_dreaming_now(bot_id_opt).await {
        Ok(r) => r,
        Err(err) => return map_proactive_err(err),
    };
    if let Some(ref post_id) = report.published_moment_id {
        if let Ok(Some(post)) = ws.feed.get_post(post_id) {
            crate::routes::fabushi_moments::persist_harness_feed_post_to_server_moments_with_butler_meta(
                &state.db,
                Some(auth.user_id.0 as i64),
                Some(ws.feed.as_ref()),
                &post,
                Some("sleep_reflection"),
                None,
            );
        }
    }
    Json(FabushiProactiveDreamingResponse {
        expired_commitments: report.expired_commitments,
        pruned_logs: report.pruned_logs,
        published_moment_id: report.published_moment_id,
        summary: report.summary,
    })
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, header};
    use gpui_telegram_core::types::UserId;
    use tower::ServiceExt;

    use crate::config::ServerConfig;
    use crate::db::schema::UserRecord;

    fn test_state() -> Arc<AppState> {
        let mut cfg = ServerConfig::default();
        cfg.rate_limit_rps = 0;
        cfg.rate_limit_burst = 0;
        Arc::new(AppState::new(cfg))
    }

    fn seed_user(state: &AppState, user_id: u64, username: &str) -> String {
        let now_ms = Utc::now().timestamp_millis();
        state
            .db
            .create_user(&UserRecord {
                user_id: UserId(user_id),
                username: Some(username.to_string()),
                phone: None,
                first_name: username.to_string(),
                last_name: None,
                bio: None,
                password_hash: Some("hash".to_string()),
                is_bot: false,
                is_verified: true,
                is_support: false,
                is_scam: false,
                is_fake: false,
                profile_photo_file_id: None,
                account_generation: 1,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            })
            .expect("seed user");
        let (_, token) = state
            .session_store
            .issue_session(user_id, "cli-test", "gpui_desktop", "2.62.0", 1, 3600)
            .expect("issue session");
        token
    }

    async fn read_json<T: serde::de::DeserializeOwned>(resp: Response) -> T {
        let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
            .await
            .expect("read body");
        serde_json::from_slice(&bytes).expect("parse json response")
    }

    #[tokio::test]
    async fn proactive_routes_require_auth_and_roundtrip_all_10_endpoints_with_tenant_isolation() {
        let state = test_state();
        let alice_token = seed_user(&state, 9101, "alice_proactive");
        let bob_token = seed_user(&state, 9102, "bob_proactive");
        let app = router().with_state(Arc::clone(&state));

        // 0. Unauthenticated request is rejected with 401.
        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/proactive/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // 1. Create a commitment for Alice.
        let create_body = serde_json::to_vec(&FabushiProactiveCreateRequest {
            bot_id: Some("777000".to_string()),
            title: "Watch release build".to_string(),
            goal: "Track release build completion and publish milestone".to_string(),
            kind: "watch_job".to_string(),
            occurrence: Some("once".to_string()),
            priority: Some(4),
            check_in_secs: Some(120),
            coalesce_key: Some("release:v2.62.0".to_string()),
            ..Default::default()
        })
        .unwrap();
        let created_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/proactive/commitments")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(create_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created_resp.status(), StatusCode::CREATED);
        let created: FabushiProactiveCommitmentResponse = read_json(created_resp).await;
        let cid = created.commitment.id.clone();
        assert_eq!(created.commitment.bot_id, "777000");
        assert_eq!(created.commitment.title, "Watch release build");

        // 2. Status & list for Alice include the commitment; Bob's workspace is completely isolated.
        let status_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/proactive/status?bot_id=777000")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(status_resp.status(), StatusCode::OK);
        let status: FabushiProactiveStatusResponse = read_json(status_resp).await;
        assert_eq!(status.commitments.len(), 1);
        assert_eq!(status.budget.active_commitments, 1);

        let bob_list_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/proactive/commitments?bot_id=777000")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_list_resp.status(), StatusCode::OK);
        let bob_list: FabushiProactiveListResponse = read_json(bob_list_resp).await;
        assert!(bob_list.commitments.is_empty());

        // 3. Policy GET + PUT roundtrip.
        let pol_get = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/proactive/policy?bot_id=777000")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pol_get.status(), StatusCode::OK);
        let mut pol: FabushiProactivePolicyResponse = read_json(pol_get).await;
        pol.policy.quiet_hours_start_hour = 22;
        pol.policy.daily_chat_nudge_cap = 2;

        let pol_put = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/fabushi/proactive/policy")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_vec(&pol.policy).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pol_put.status(), StatusCode::OK);
        let pol_saved: FabushiProactivePolicyResponse = read_json(pol_put).await;
        assert_eq!(pol_saved.policy.quiet_hours_start_hour, 22);
        assert_eq!(pol_saved.policy.daily_chat_nudge_cap, 2);

        // 4. Snooze, Trigger, Feedback, Dreaming, and Cancel endpoints all succeed cleanly.
        let snooze_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/fabushi/proactive/commitments/{cid}/snooze"))
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&FabushiProactiveSnoozeRequest {
                            duration_secs: 1800,
                            reason: Some("Paused during standup".to_string()),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(snooze_resp.status(), StatusCode::OK);
        let snoozed: FabushiProactiveCommitmentResponse = read_json(snooze_resp).await;
        assert_eq!(snoozed.commitment.status, "snoozed");
        assert_eq!(
            snoozed.commitment.last_summary.as_deref(),
            Some("Paused during standup")
        );

        let trigger_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/fabushi/proactive/commitments/{cid}/trigger"))
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(trigger_resp.status(), StatusCode::OK);
        let triggered: FabushiProactiveTriggerResponse = read_json(trigger_resp).await;
        assert_eq!(triggered.commitment.id, cid);

        let fb_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/proactive/feedback")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&FabushiProactiveFeedbackRequest {
                            bot_id: Some("777000".to_string()),
                            commitment_id: Some(cid.clone()),
                            feedback: "dismissed".to_string(),
                            suppress_days: Some(5),
                            ..Default::default()
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(fb_resp.status(), StatusCode::OK);
        let fb: FabushiProactiveFeedbackResponse = read_json(fb_resp).await;
        assert!(fb.ok && fb.recorded && fb.suppression_expires_at_ms.is_some());

        let dream_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/proactive/dreaming?bot_id=777000")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(dream_resp.status(), StatusCode::OK);
        let dreaming: FabushiProactiveDreamingResponse = read_json(dream_resp).await;
        assert!(!dreaming.summary.is_empty());

        let cancel_resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/fabushi/proactive/commitments/{cid}/cancel"))
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cancel_resp.status(), StatusCode::OK);
        let cancelled: FabushiProactiveCommitmentResponse = read_json(cancel_resp).await;
        assert_eq!(cancelled.commitment.status, "cancelled");
    }
}
