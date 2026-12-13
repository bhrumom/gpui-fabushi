//! Canonical async HTTP client for Fabushi Proactive Butler (`/api/v1/fabushi/proactive/*`).

use std::fmt;
use std::time::Duration;

use gpui_telegram_proto::fabushi_proactive_contracts::{
    FabushiProactiveCommitmentResponse, FabushiProactiveCreateRequest,
    FabushiProactiveDreamingResponse, FabushiProactiveFeedbackRequest,
    FabushiProactiveFeedbackResponse, FabushiProactiveListResponse, FabushiProactivePolicyDto,
    FabushiProactivePolicyResponse, FabushiProactiveSnoozeRequest, FabushiProactiveStatusResponse,
    FabushiProactiveTriggerResponse,
};
use reqwest::Method;

use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::percent_encode_rfc3986;

const PROACTIVE_LLM_OP_TIMEOUT: Duration = Duration::from_secs(65);

/// Typed client wrapper for `/api/v1/fabushi/proactive/*` endpoints.
#[derive(Clone)]
pub struct ProactiveClient {
    http: HttpClient,
}

impl fmt::Debug for ProactiveClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProactiveClient")
            .field("base_url", &self.http.base_url)
            .finish()
    }
}

impl ProactiveClient {
    pub fn new(http: HttpClient) -> Self {
        Self { http }
    }

    /// Fetches the bot's proactive policy, daily budget, active commitments, and recent runs
    /// (`GET /api/v1/fabushi/proactive/status?bot_id=...`).
    pub async fn get_status(
        &self,
        token: &str,
        bot_id: Option<&str>,
    ) -> Result<FabushiProactiveStatusResponse, HttpClientError> {
        let path = build_proactive_status_path(bot_id);
        self.http
            .request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Lists proactive commitments (`GET /api/v1/fabushi/proactive/commitments?bot_id=...&include_closed=...`).
    pub async fn list_commitments(
        &self,
        token: &str,
        bot_id: Option<&str>,
        include_closed: bool,
    ) -> Result<FabushiProactiveListResponse, HttpClientError> {
        self.list_commitments_with_limit(token, bot_id, include_closed, None)
            .await
    }

    /// Lists proactive commitments with an optional result cap.
    pub async fn list_commitments_with_limit(
        &self,
        token: &str,
        bot_id: Option<&str>,
        include_closed: bool,
        limit: Option<usize>,
    ) -> Result<FabushiProactiveListResponse, HttpClientError> {
        let path = build_proactive_commitments_path(bot_id, include_closed, limit);
        self.http
            .request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Schedules a new durable proactive commitment (`POST /api/v1/fabushi/proactive/commitments`).
    pub async fn create_commitment(
        &self,
        token: &str,
        req: &FabushiProactiveCreateRequest,
    ) -> Result<FabushiProactiveCommitmentResponse, HttpClientError> {
        self.http
            .request_json(
                Method::POST,
                "/api/v1/fabushi/proactive/commitments",
                Some(token),
                Some(req),
            )
            .await
    }

    /// Snoozes an active commitment (`POST /api/v1/fabushi/proactive/commitments/{id}/snooze`).
    pub async fn snooze_commitment(
        &self,
        token: &str,
        commitment_id: &str,
        req: &FabushiProactiveSnoozeRequest,
    ) -> Result<FabushiProactiveCommitmentResponse, HttpClientError> {
        let id = validate_commitment_id(commitment_id)?;
        let path = build_proactive_commitment_action_path(id, "snooze");
        self.http
            .request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Cancels a proactive commitment (`POST /api/v1/fabushi/proactive/commitments/{id}/cancel`).
    pub async fn cancel_commitment(
        &self,
        token: &str,
        commitment_id: &str,
    ) -> Result<FabushiProactiveCommitmentResponse, HttpClientError> {
        let id = validate_commitment_id(commitment_id)?;
        let path = build_proactive_commitment_action_path(id, "cancel");
        self.http
            .request_json(Method::POST, &path, Some(token), None::<&()>)
            .await
    }

    /// Immediately evaluates a proactive commitment (`POST /api/v1/fabushi/proactive/commitments/{id}/trigger`).
    pub async fn trigger_commitment(
        &self,
        token: &str,
        commitment_id: &str,
    ) -> Result<FabushiProactiveTriggerResponse, HttpClientError> {
        let id = validate_commitment_id(commitment_id)?;
        let path = build_proactive_commitment_action_path(id, "trigger");
        self.http
            .request_json_with_timeout(
                Method::POST,
                &path,
                Some(token),
                None::<&()>,
                Some(PROACTIVE_LLM_OP_TIMEOUT),
            )
            .await
    }

    /// Fetches per-bot proactive butler policy (`GET /api/v1/fabushi/proactive/policy?bot_id=...`).
    pub async fn get_policy(
        &self,
        token: &str,
        bot_id: Option<&str>,
    ) -> Result<FabushiProactivePolicyResponse, HttpClientError> {
        let path = build_proactive_policy_path(bot_id);
        self.http
            .request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Updates per-bot proactive butler policy (`PUT /api/v1/fabushi/proactive/policy`).
    pub async fn update_policy(
        &self,
        token: &str,
        policy: &FabushiProactivePolicyDto,
    ) -> Result<FabushiProactivePolicyResponse, HttpClientError> {
        self.http
            .request_json(
                Method::PUT,
                "/api/v1/fabushi/proactive/policy",
                Some(token),
                Some(policy),
            )
            .await
    }

    /// Records explicit user feedback on a surfaced proactive item (`POST /api/v1/fabushi/proactive/feedback`).
    pub async fn submit_feedback(
        &self,
        token: &str,
        req: &FabushiProactiveFeedbackRequest,
    ) -> Result<FabushiProactiveFeedbackResponse, HttpClientError> {
        self.http
            .request_json(
                Method::POST,
                "/api/v1/fabushi/proactive/feedback",
                Some(token),
                Some(req),
            )
            .await
    }

    /// Triggers an offline dreaming / consolidation cycle (`POST /api/v1/fabushi/proactive/dreaming`).
    pub async fn run_dreaming(
        &self,
        token: &str,
        bot_id: Option<&str>,
    ) -> Result<FabushiProactiveDreamingResponse, HttpClientError> {
        let path = build_proactive_dreaming_path(bot_id);
        self.http
            .request_json_with_timeout(
                Method::POST,
                &path,
                Some(token),
                None::<&()>,
                Some(PROACTIVE_LLM_OP_TIMEOUT),
            )
            .await
    }
}

fn validate_commitment_id(commitment_id: &str) -> Result<&str, HttpClientError> {
    let trimmed = commitment_id.trim();
    if trimmed.is_empty() {
        return Err(HttpClientError::Api {
            status: 400,
            message: "Proactive commitment_id cannot be empty".to_string(),
        });
    }
    Ok(trimmed)
}

pub(crate) fn build_proactive_status_path(bot_id: Option<&str>) -> String {
    match bot_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(bid) => format!(
            "/api/v1/fabushi/proactive/status?bot_id={}",
            percent_encode_rfc3986(bid)
        ),
        None => "/api/v1/fabushi/proactive/status".to_string(),
    }
}

pub(crate) fn build_proactive_commitments_path(
    bot_id: Option<&str>,
    include_closed: bool,
    limit: Option<usize>,
) -> String {
    let mut query_parts = Vec::new();
    if let Some(bid) = bot_id.map(str::trim).filter(|s| !s.is_empty()) {
        query_parts.push(format!("bot_id={}", percent_encode_rfc3986(bid)));
    }
    if include_closed {
        query_parts.push("include_closed=true".to_string());
    }
    if let Some(lim) = limit {
        query_parts.push(format!("limit={lim}"));
    }
    if query_parts.is_empty() {
        "/api/v1/fabushi/proactive/commitments".to_string()
    } else {
        format!(
            "/api/v1/fabushi/proactive/commitments?{}",
            query_parts.join("&")
        )
    }
}

pub(crate) fn build_proactive_commitment_action_path(commitment_id: &str, action: &str) -> String {
    format!(
        "/api/v1/fabushi/proactive/commitments/{}/{}",
        percent_encode_rfc3986(commitment_id.trim()),
        action
    )
}

pub(crate) fn build_proactive_policy_path(bot_id: Option<&str>) -> String {
    match bot_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(bid) => format!(
            "/api/v1/fabushi/proactive/policy?bot_id={}",
            percent_encode_rfc3986(bid)
        ),
        None => "/api/v1/fabushi/proactive/policy".to_string(),
    }
}

pub(crate) fn build_proactive_dreaming_path(bot_id: Option<&str>) -> String {
    match bot_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(bid) => format!(
            "/api/v1/fabushi/proactive/dreaming?bot_id={}",
            percent_encode_rfc3986(bid)
        ),
        None => "/api/v1/fabushi/proactive/dreaming".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;

    use axum::extract::{Path, Query};
    use axum::http::{HeaderMap, header};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use gpui_telegram_proto::fabushi_proactive_contracts::{
        FabushiProactiveBudgetDto, FabushiProactiveCheckRunDto, FabushiProactiveCommitmentDto,
        FabushiProactiveProbeDto,
    };
    use parking_lot::Mutex;
    use tokio::net::TcpListener;

    #[test]
    fn proactive_client_paths_encode_ids_and_queries() {
        assert_eq!(
            build_proactive_status_path(None),
            "/api/v1/fabushi/proactive/status"
        );
        assert_eq!(
            build_proactive_status_path(Some("   ")),
            "/api/v1/fabushi/proactive/status"
        );
        assert_eq!(
            build_proactive_status_path(Some("bot:777000")),
            "/api/v1/fabushi/proactive/status?bot_id=bot%3A777000"
        );

        assert_eq!(
            build_proactive_commitments_path(None, false, None),
            "/api/v1/fabushi/proactive/commitments"
        );
        assert_eq!(
            build_proactive_commitments_path(Some("bot:42"), true, Some(20)),
            "/api/v1/fabushi/proactive/commitments?bot_id=bot%3A42&include_closed=true&limit=20"
        );

        assert_eq!(
            build_proactive_commitment_action_path("pcmt:a/b", "snooze"),
            "/api/v1/fabushi/proactive/commitments/pcmt%3Aa%2Fb/snooze"
        );
        assert_eq!(
            build_proactive_commitment_action_path("pcmt_1", "cancel"),
            "/api/v1/fabushi/proactive/commitments/pcmt_1/cancel"
        );
        assert_eq!(
            build_proactive_commitment_action_path("pcmt_1", "trigger"),
            "/api/v1/fabushi/proactive/commitments/pcmt_1/trigger"
        );

        assert_eq!(
            build_proactive_policy_path(None),
            "/api/v1/fabushi/proactive/policy"
        );
        assert_eq!(
            build_proactive_policy_path(Some("bot:777000")),
            "/api/v1/fabushi/proactive/policy?bot_id=bot%3A777000"
        );

        assert_eq!(
            build_proactive_dreaming_path(None),
            "/api/v1/fabushi/proactive/dreaming"
        );
        assert_eq!(
            build_proactive_dreaming_path(Some("bot:777000")),
            "/api/v1/fabushi/proactive/dreaming?bot_id=bot%3A777000"
        );

        assert!(validate_commitment_id("   ").is_err());
        assert_eq!(validate_commitment_id(" pcmt_1 ").unwrap(), "pcmt_1");
    }

    #[tokio::test]
    async fn proactive_client_roundtrips_all_canonical_endpoints() {
        let observed_auth = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let auth_status = Arc::clone(&observed_auth);
        let auth_policy_put = Arc::clone(&observed_auth);

        let app = Router::new()
            .route(
                "/api/v1/fabushi/proactive/status",
                get(
                    move |Query(q): Query<HashMap<String, String>>, headers: HeaderMap| {
                        let auth_log = Arc::clone(&auth_status);
                        async move {
                            auth_log.lock().push(
                                headers
                                    .get(header::AUTHORIZATION)
                                    .and_then(|v| v.to_str().ok())
                                    .map(str::to_string),
                            );
                            let bot_id = q
                                .get("bot_id")
                                .cloned()
                                .unwrap_or_else(|| "bot:777000".to_string());
                            Json(FabushiProactiveStatusResponse {
                                policy: FabushiProactivePolicyDto {
                                    bot_id: bot_id.clone(),
                                    ..Default::default()
                                },
                                budget: FabushiProactiveBudgetDto {
                                    bot_id: bot_id.clone(),
                                    day_key: "2026-12-13".to_string(),
                                    tokens_used: 1_200,
                                    tokens_cap: 30_000,
                                    chat_nudges_used: 1,
                                    chat_nudges_cap: 4,
                                    moments_used: 1,
                                    moments_cap: 3,
                                    tier0_checks: 6,
                                    tier2_llm_wakes: 1,
                                    quiet_hours_active: false,
                                    active_commitments: 1,
                                    waiting_user_commitments: 0,
                                },
                                commitments: vec![FabushiProactiveCommitmentDto {
                                    id: "pcmt_1".to_string(),
                                    bot_id: bot_id.clone(),
                                    title: "Watch CI".to_string(),
                                    goal: "Report when CI completes".to_string(),
                                    ..Default::default()
                                }],
                                recent_runs: vec![FabushiProactiveCheckRunDto {
                                    id: "prun_1".to_string(),
                                    commitment_id: "pcmt_1".to_string(),
                                    bot_id,
                                    tier_reached: 0,
                                    outcome_kind: "no_change".to_string(),
                                    delivery_channel: "silent".to_string(),
                                    ..Default::default()
                                }],
                            })
                        }
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/proactive/commitments",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    let include_closed = q.get("include_closed").map(String::as_str) == Some("true");
                    let mut items = vec![FabushiProactiveCommitmentDto {
                        id: "pcmt_active".to_string(),
                        bot_id: q.get("bot_id").cloned().unwrap_or_default(),
                        status: "watching".to_string(),
                        ..Default::default()
                    }];
                    if include_closed {
                        items.push(FabushiProactiveCommitmentDto {
                            id: "pcmt_closed".to_string(),
                            status: "resolved".to_string(),
                            ..Default::default()
                        });
                    }
                    Json(FabushiProactiveListResponse { commitments: items })
                })
                .post(|Json(req): Json<FabushiProactiveCreateRequest>| async move {
                    Json(FabushiProactiveCommitmentResponse {
                        commitment: FabushiProactiveCommitmentDto {
                            id: "pcmt_created".to_string(),
                            bot_id: req.bot_id.unwrap_or_else(|| "bot:777000".to_string()),
                            chat_id: req.chat_id,
                            title: req.title,
                            goal: req.goal,
                            kind: req.kind,
                            probe: req.probe.unwrap_or_default(),
                            coalesce_key: req.coalesce_key,
                            max_checks: req.max_checks.unwrap_or(24),
                            ..Default::default()
                        },
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/proactive/commitments/{id}/snooze",
                post(
                    |Path(id): Path<String>, Json(req): Json<FabushiProactiveSnoozeRequest>| async move {
                        Json(FabushiProactiveCommitmentResponse {
                            commitment: FabushiProactiveCommitmentDto {
                                id,
                                status: "snoozed".to_string(),
                                last_summary: req.reason,
                                next_check_at_ms: (req.duration_secs as i64) * 1_000,
                                ..Default::default()
                            },
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/proactive/commitments/{id}/cancel",
                post(|Path(id): Path<String>| async move {
                    Json(FabushiProactiveCommitmentResponse {
                        commitment: FabushiProactiveCommitmentDto {
                            id,
                            status: "cancelled".to_string(),
                            ..Default::default()
                        },
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/proactive/commitments/{id}/trigger",
                post(|Path(id): Path<String>| async move {
                    Json(FabushiProactiveTriggerResponse {
                        commitment: FabushiProactiveCommitmentDto {
                            id,
                            status: "resolved".to_string(),
                            ..Default::default()
                        },
                        tier_reached: 2,
                        outcome_kind: "completed".to_string(),
                        delivery_channel: "moments".to_string(),
                        detail: Some("Milestone posted".to_string()),
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/proactive/policy",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    Json(FabushiProactivePolicyResponse {
                        policy: FabushiProactivePolicyDto {
                            bot_id: q
                                .get("bot_id")
                                .cloned()
                                .unwrap_or_else(|| "bot:777000".to_string()),
                            ..Default::default()
                        },
                    })
                })
                .put(
                    move |headers: HeaderMap, Json(policy): Json<FabushiProactivePolicyDto>| {
                        let auth_log = Arc::clone(&auth_policy_put);
                        async move {
                            auth_log.lock().push(
                                headers
                                    .get(header::AUTHORIZATION)
                                    .and_then(|v| v.to_str().ok())
                                    .map(str::to_string),
                            );
                            Json(FabushiProactivePolicyResponse { policy })
                        }
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/proactive/feedback",
                post(|Json(req): Json<FabushiProactiveFeedbackRequest>| async move {
                    Json(FabushiProactiveFeedbackResponse {
                        ok: true,
                        recorded: true,
                        commitment_id: req.commitment_id,
                        suppression_expires_at_ms: req
                            .suppress_days
                            .map(|d| (d as i64) * 86_400_000),
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/proactive/dreaming",
                post(|Query(q): Query<HashMap<String, String>>| async move {
                    let bot = q.get("bot_id").cloned().unwrap_or_else(|| "default".into());
                    Json(FabushiProactiveDreamingResponse {
                        expired_commitments: 1,
                        pruned_logs: 5,
                        published_moment_id: Some("fpost_dream_42".to_string()),
                        summary: format!("Dreaming complete for {bot}"),
                    })
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = ProactiveClient::new(HttpClient::new(format!("http://{addr}")));

        let status = client
            .get_status("tok_proactive", Some("bot:777000"))
            .await
            .expect("get_status");
        assert_eq!(status.policy.bot_id, "bot:777000");
        assert_eq!(status.budget.tokens_used, 1_200);
        assert_eq!(status.commitments.len(), 1);
        assert_eq!(status.recent_runs.len(), 1);

        let listed = client
            .list_commitments("tok_proactive", Some("bot:777000"), true)
            .await
            .expect("list_commitments");
        assert_eq!(listed.commitments.len(), 2);

        let created = client
            .create_commitment(
                "tok_proactive",
                &FabushiProactiveCreateRequest {
                    bot_id: Some("bot:777000".to_string()),
                    title: "Watch deploy".to_string(),
                    goal: "Notify once rollout finishes".to_string(),
                    kind: "watch_job".to_string(),
                    probe: Some(FabushiProactiveProbeDto {
                        kind: "http_endpoint".to_string(),
                        target: "https://example.com/health".to_string(),
                        expected_pattern: Some("ok".to_string()),
                        interval_secs: 120,
                    }),
                    coalesce_key: Some("deploy:prod".to_string()),
                    ..Default::default()
                },
            )
            .await
            .expect("create_commitment");
        assert_eq!(created.commitment.id, "pcmt_created");
        assert_eq!(created.commitment.probe.kind, "http_endpoint");

        let snoozed = client
            .snooze_commitment(
                "tok_proactive",
                "pcmt_created",
                &FabushiProactiveSnoozeRequest {
                    duration_secs: 1_800,
                    reason: Some("Later".to_string()),
                },
            )
            .await
            .expect("snooze_commitment");
        assert_eq!(snoozed.commitment.status, "snoozed");
        assert_eq!(snoozed.commitment.last_summary.as_deref(), Some("Later"));

        let cancelled = client
            .cancel_commitment("tok_proactive", "pcmt_created")
            .await
            .expect("cancel_commitment");
        assert_eq!(cancelled.commitment.status, "cancelled");

        let triggered = client
            .trigger_commitment("tok_proactive", "pcmt_created")
            .await
            .expect("trigger_commitment");
        assert_eq!(triggered.tier_reached, 2);
        assert_eq!(triggered.delivery_channel, "moments");

        let fetched_policy = client
            .get_policy("tok_proactive", Some("bot:777000"))
            .await
            .expect("get_policy");
        assert_eq!(fetched_policy.policy.bot_id, "bot:777000");

        let mut updated_req = fetched_policy.policy;
        updated_req.quiet_hours_start_hour = 22;
        updated_req.daily_chat_nudge_cap = 2;
        let updated_policy = client
            .update_policy("tok_proactive", &updated_req)
            .await
            .expect("update_policy");
        assert_eq!(updated_policy.policy.quiet_hours_start_hour, 22);
        assert_eq!(updated_policy.policy.daily_chat_nudge_cap, 2);

        let fb = client
            .submit_feedback(
                "tok_proactive",
                &FabushiProactiveFeedbackRequest {
                    bot_id: Some("bot:777000".to_string()),
                    commitment_id: Some("pcmt_created".to_string()),
                    feedback: "dismissed".to_string(),
                    suppress_days: Some(7),
                    ..Default::default()
                },
            )
            .await
            .expect("submit_feedback");
        assert!(fb.ok);
        assert!(fb.recorded);
        assert_eq!(fb.suppression_expires_at_ms, Some(7 * 86_400_000));

        let dreaming = client
            .run_dreaming("tok_proactive", Some("bot:777000"))
            .await
            .expect("run_dreaming");
        assert_eq!(dreaming.expired_commitments, 1);
        assert_eq!(
            dreaming.published_moment_id.as_deref(),
            Some("fpost_dream_42")
        );

        let auth_headers = observed_auth.lock().clone();
        assert_eq!(
            auth_headers,
            vec![
                Some("Bearer tok_proactive".to_string()),
                Some("Bearer tok_proactive".to_string())
            ]
        );

        srv.abort();
    }
}
