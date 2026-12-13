//! Canonical async HTTP client for Fabushi Social Moments ("动态" / `/api/v1/fabushi/moments/*`).

use std::fmt;
use std::time::Duration;

use gpui_telegram_proto::fabushi_harness_contracts::{
    FabushiFeedGenerateRequest, FabushiFeedGenerateResponse,
};
use gpui_telegram_proto::fabushi_moments_contracts::{
    FabushiMomentAddCommentRequest, FabushiMomentAddCommentResponse, FabushiMomentDeleteResponse,
    FabushiMomentFeedbackRequest, FabushiMomentFeedbackResponse, FabushiMomentProfileResponse,
    FabushiMomentProfileSummaryDto, FabushiMomentProfileUpdateRequest, FabushiMomentPublishRequest,
    FabushiMomentPublishResponse, FabushiMomentRankModeDto, FabushiMomentToggleLikeRequest,
    FabushiMomentToggleLikeResponse, FabushiMomentsListResponse,
};
use reqwest::Method;

use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::{decode_json_response, percent_encode_rfc3986};

const MOMENTS_GENERATE_TIMEOUT: Duration = Duration::from_secs(65);

/// Typed client wrapper for `/api/v1/fabushi/moments/*` endpoints.
#[derive(Clone)]
pub struct MomentsClient {
    http: HttpClient,
}

impl fmt::Debug for MomentsClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MomentsClient")
            .field("base_url", &self.http.base_url)
            .finish()
    }
}

impl MomentsClient {
    pub fn new(http: HttpClient) -> Self {
        Self { http }
    }

    pub async fn list_moments(
        &self,
        token: &str,
        author_id: Option<&str>,
        author_bot_id: Option<i64>,
        limit: Option<usize>,
    ) -> Result<FabushiMomentsListResponse, HttpClientError> {
        let path = build_moments_list_path(author_id, author_bot_id, limit);
        self.http
            .request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Lists Moments with optional ranking mode (`?limit=N&sort=recommended|latest`).
    pub async fn list_moments_ranked(
        &self,
        token: &str,
        author_id: Option<&str>,
        author_bot_id: Option<i64>,
        limit: Option<usize>,
        mode: Option<FabushiMomentRankModeDto>,
    ) -> Result<FabushiMomentsListResponse, HttpClientError> {
        let path = build_moments_list_path_with_sort(author_id, author_bot_id, limit, mode);
        self.http
            .request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Lists Moments with optional ranking mode and proactive butler metadata filters
    /// (`?sort=...&butler_archetype=...&commitment_id=...`).
    #[allow(clippy::too_many_arguments)]
    pub async fn list_moments_filtered(
        &self,
        token: &str,
        author_id: Option<&str>,
        author_bot_id: Option<i64>,
        limit: Option<usize>,
        mode: Option<FabushiMomentRankModeDto>,
        butler_archetype: Option<&str>,
        commitment_id: Option<&str>,
    ) -> Result<FabushiMomentsListResponse, HttpClientError> {
        let path = build_moments_list_path_filtered(
            author_id,
            author_bot_id,
            limit,
            mode,
            butler_archetype,
            commitment_id,
        );
        self.http
            .request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Submits explicit or implicit engagement feedback (`POST /api/v1/fabushi/moments/{id}/feedback`).
    pub async fn submit_moment_feedback(
        &self,
        token: &str,
        post_id: &str,
        req: &FabushiMomentFeedbackRequest,
    ) -> Result<FabushiMomentFeedbackResponse, HttpClientError> {
        let path = build_moment_feedback_path(post_id);
        self.http
            .request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Triggers an on-demand Moment / editorial feed generation (`POST /api/v1/fabushi/feed/generate`).
    pub async fn generate_now(
        &self,
        token: &str,
        req: &FabushiFeedGenerateRequest,
    ) -> Result<FabushiFeedGenerateResponse, HttpClientError> {
        self.http
            .request_json_with_timeout(
                Method::POST,
                "/api/v1/fabushi/feed/generate",
                Some(token),
                Some(req),
                Some(MOMENTS_GENERATE_TIMEOUT),
            )
            .await
    }

    /// Fetches the user's transparent recommendation profile summary
    /// (`GET /api/v1/fabushi/moments/recommendation-profile`).
    pub async fn get_moment_recommendation_profile(
        &self,
        token: &str,
    ) -> Result<FabushiMomentProfileSummaryDto, HttpClientError> {
        self.http
            .request_json(
                Method::GET,
                "/api/v1/fabushi/moments/recommendation-profile",
                Some(token),
                None::<&()>,
            )
            .await
    }

    pub async fn publish_moment(
        &self,
        token: &str,
        req: &FabushiMomentPublishRequest,
    ) -> Result<FabushiMomentPublishResponse, HttpClientError> {
        self.publish_moment_with_id(token, None, req).await
    }

    pub async fn publish_moment_with_id(
        &self,
        token: &str,
        moment_id: Option<&str>,
        req: &FabushiMomentPublishRequest,
    ) -> Result<FabushiMomentPublishResponse, HttpClientError> {
        let normalized_id = moment_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let path = build_moment_publish_path(normalized_id.as_deref());
        let Some(mid) = normalized_id else {
            return self
                .http
                .request_json(Method::POST, &path, Some(token), Some(req))
                .await;
        };

        let client = self.http.client.clone();
        let url = self.http.endpoint_url(&path);
        let bearer = token.to_string();
        let json_body = serde_json::to_value(req)?;
        self.http
            .run_on_tokio(async move {
                let mut builder = client
                    .request(Method::POST, &url)
                    .bearer_auth(&bearer)
                    .json(&json_body);
                if let Ok(val) = reqwest::header::HeaderValue::from_str(&mid) {
                    builder = builder.header("x-moment-id", val);
                }
                let resp = builder.send().await?;
                let status = resp.status();
                let text = resp.text().await?;
                decode_json_response(status, text)
            })
            .await
    }

    pub async fn delete_moment(
        &self,
        token: &str,
        post_id: &str,
    ) -> Result<FabushiMomentDeleteResponse, HttpClientError> {
        let path = build_moment_item_path(post_id);
        self.http
            .request_json(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn toggle_like(
        &self,
        token: &str,
        post_id: &str,
        req: &FabushiMomentToggleLikeRequest,
    ) -> Result<FabushiMomentToggleLikeResponse, HttpClientError> {
        let path = build_moment_like_path(post_id);
        self.http
            .request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    pub async fn add_comment(
        &self,
        token: &str,
        post_id: &str,
        req: &FabushiMomentAddCommentRequest,
    ) -> Result<FabushiMomentAddCommentResponse, HttpClientError> {
        let path = build_moment_comments_path(post_id);
        self.http
            .request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    pub async fn delete_comment(
        &self,
        token: &str,
        post_id: &str,
        comment_id: &str,
    ) -> Result<FabushiMomentDeleteResponse, HttpClientError> {
        let path = build_moment_comment_item_path(post_id, comment_id);
        self.http
            .request_json(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn get_profile(
        &self,
        token: &str,
        actor_id: Option<&str>,
    ) -> Result<FabushiMomentProfileResponse, HttpClientError> {
        let path = build_moment_profile_path(actor_id);
        self.http
            .request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn update_profile(
        &self,
        token: &str,
        req: &FabushiMomentProfileUpdateRequest,
    ) -> Result<FabushiMomentProfileResponse, HttpClientError> {
        self.http
            .request_json(
                Method::PUT,
                "/api/v1/fabushi/moments/profile",
                Some(token),
                Some(req),
            )
            .await
    }

    pub async fn update_visibility(
        &self,
        token: &str,
        moment_id: &str,
        visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility,
    ) -> Result<
        gpui_telegram_proto::moderation_contracts::UpdateContentVisibilityResponse,
        HttpClientError,
    > {
        self.http
            .update_moment_visibility(token, moment_id, visibility)
            .await
    }
}

pub(crate) fn build_moment_publish_path(moment_id: Option<&str>) -> String {
    match moment_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(mid) => format!(
            "/api/v1/fabushi/moments?id={}",
            percent_encode_rfc3986(mid)
        ),
        None => "/api/v1/fabushi/moments".to_string(),
    }
}

pub(crate) fn build_moments_list_path(
    author_id: Option<&str>,
    author_bot_id: Option<i64>,
    limit: Option<usize>,
) -> String {
    build_moments_list_path_with_sort(author_id, author_bot_id, limit, None)
}

pub(crate) fn build_moments_list_path_with_sort(
    author_id: Option<&str>,
    author_bot_id: Option<i64>,
    limit: Option<usize>,
    mode: Option<FabushiMomentRankModeDto>,
) -> String {
    build_moments_list_path_filtered(author_id, author_bot_id, limit, mode, None, None)
}

pub(crate) fn build_moments_list_path_filtered(
    author_id: Option<&str>,
    author_bot_id: Option<i64>,
    limit: Option<usize>,
    mode: Option<FabushiMomentRankModeDto>,
    butler_archetype: Option<&str>,
    commitment_id: Option<&str>,
) -> String {
    let mut query_parts = Vec::new();
    if let Some(aid) = author_id.map(str::trim).filter(|s| !s.is_empty()) {
        query_parts.push(format!("author_id={}", percent_encode_rfc3986(aid)));
    }
    if let Some(bid) = author_bot_id {
        query_parts.push(format!("author_bot_id={bid}"));
    }
    if let Some(lim) = limit {
        query_parts.push(format!("limit={lim}"));
    }
    if let Some(sort_mode) = mode {
        query_parts.push(format!("sort={}", sort_mode.as_str()));
    }
    if let Some(arch) = butler_archetype.map(str::trim).filter(|s| !s.is_empty()) {
        query_parts.push(format!("butler_archetype={}", percent_encode_rfc3986(arch)));
    }
    if let Some(cid) = commitment_id.map(str::trim).filter(|s| !s.is_empty()) {
        query_parts.push(format!("commitment_id={}", percent_encode_rfc3986(cid)));
    }
    if query_parts.is_empty() {
        "/api/v1/fabushi/moments".to_string()
    } else {
        format!("/api/v1/fabushi/moments?{}", query_parts.join("&"))
    }
}

pub(crate) fn build_moment_feedback_path(post_id: &str) -> String {
    format!(
        "/api/v1/fabushi/moments/{}/feedback",
        percent_encode_rfc3986(post_id.trim())
    )
}

pub(crate) fn build_moment_item_path(post_id: &str) -> String {
    format!(
        "/api/v1/fabushi/moments/{}",
        percent_encode_rfc3986(post_id.trim())
    )
}

pub(crate) fn build_moment_like_path(post_id: &str) -> String {
    format!(
        "/api/v1/fabushi/moments/{}/like",
        percent_encode_rfc3986(post_id.trim())
    )
}

pub(crate) fn build_moment_comments_path(post_id: &str) -> String {
    format!(
        "/api/v1/fabushi/moments/{}/comments",
        percent_encode_rfc3986(post_id.trim())
    )
}

pub(crate) fn build_moment_comment_item_path(post_id: &str, comment_id: &str) -> String {
    format!(
        "/api/v1/fabushi/moments/{}/comments/{}",
        percent_encode_rfc3986(post_id.trim()),
        percent_encode_rfc3986(comment_id.trim()),
    )
}

pub(crate) fn build_moment_profile_path(actor_id: Option<&str>) -> String {
    match actor_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(aid) => format!(
            "/api/v1/fabushi/moments/profile?actor_id={}",
            percent_encode_rfc3986(aid)
        ),
        None => "/api/v1/fabushi/moments/profile".to_string(),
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
    use gpui_telegram_proto::fabushi_moments_contracts::{
        FabushiMomentFeedbackKindDto, FabushiMomentPostDto,
    };
    use parking_lot::Mutex;
    use tokio::net::TcpListener;

    #[test]
    fn moments_client_paths_encode_actor_and_resource_ids() {
        assert_eq!(build_moment_publish_path(None), "/api/v1/fabushi/moments");
        assert_eq!(
            build_moment_publish_path(Some("   ")),
            "/api/v1/fabushi/moments"
        );
        assert_eq!(
            build_moment_publish_path(Some("fpost_local_42")),
            "/api/v1/fabushi/moments?id=fpost_local_42"
        );
        assert_eq!(
            build_moment_publish_path(Some("fpost:a/b")),
            "/api/v1/fabushi/moments?id=fpost%3Aa%2Fb"
        );
        assert_eq!(
            build_moments_list_path(None, None, None),
            "/api/v1/fabushi/moments"
        );
        assert_eq!(
            build_moments_list_path(Some("bot:600001"), None, Some(50)),
            "/api/v1/fabushi/moments?author_id=bot%3A600001&limit=50"
        );
        assert_eq!(
            build_moments_list_path_with_sort(
                None,
                None,
                Some(30),
                Some(FabushiMomentRankModeDto::Recommended)
            ),
            "/api/v1/fabushi/moments?limit=30&sort=recommended"
        );
        assert_eq!(
            build_moments_list_path_with_sort(
                Some("user:7"),
                None,
                Some(20),
                Some(FabushiMomentRankModeDto::Latest)
            ),
            "/api/v1/fabushi/moments?author_id=user%3A7&limit=20&sort=latest"
        );
        assert_eq!(
            build_moment_feedback_path("fpost:1/2"),
            "/api/v1/fabushi/moments/fpost%3A1%2F2/feedback"
        );
        assert_eq!(
            build_moment_profile_path(Some("user:42")),
            "/api/v1/fabushi/moments/profile?actor_id=user%3A42"
        );
        assert_eq!(
            build_moment_profile_path(None),
            "/api/v1/fabushi/moments/profile"
        );
        assert_eq!(
            build_moment_comment_item_path("fpost_1", "fcmt_2"),
            "/api/v1/fabushi/moments/fpost_1/comments/fcmt_2"
        );
    }

    #[tokio::test]
    async fn moments_client_publish_with_id_sends_query_and_header() {
        #[derive(Debug, Default, Clone)]
        struct Captured {
            query_id: Option<String>,
            header_id: Option<String>,
            auth: Option<String>,
            body: String,
        }

        let captured = Arc::new(Mutex::new(Vec::<Captured>::new()));
        let captured_srv = Arc::clone(&captured);

        let app = Router::new().route(
            "/api/v1/fabushi/moments",
            post(
                move |Query(q): Query<HashMap<String, String>>,
                      headers: HeaderMap,
                      Json(req): Json<FabushiMomentPublishRequest>| {
                    let captured_inner = Arc::clone(&captured_srv);
                    async move {
                        let query_id = q.get("id").cloned();
                        let header_id = headers
                            .get("x-moment-id")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        let auth = headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        let post_id = query_id
                            .clone()
                            .or_else(|| header_id.clone())
                            .unwrap_or_else(|| "fpost_generated".to_string());
                        captured_inner.lock().push(Captured {
                            query_id,
                            header_id,
                            auth,
                            body: req.body.clone(),
                        });
                        Json(FabushiMomentPublishResponse {
                            post: FabushiMomentPostDto {
                                id: post_id,
                                body: req.body,
                                ..Default::default()
                            },
                        })
                    }
                },
            ),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = MomentsClient::new(HttpClient::new(format!("http://{addr}")));
        let req = FabushiMomentPublishRequest {
            body: "Idempotent moment".to_string(),
            ..Default::default()
        };

        let resp_with_id = client
            .publish_moment_with_id("tok_abc", Some("fpost_local_42"), &req)
            .await
            .expect("publish with id");
        assert_eq!(resp_with_id.post.id, "fpost_local_42");

        let resp_without_id = client
            .publish_moment("tok_abc", &req)
            .await
            .expect("publish without id");
        assert_eq!(resp_without_id.post.id, "fpost_generated");

        let log = captured.lock().clone();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].query_id.as_deref(), Some("fpost_local_42"));
        assert_eq!(log[0].header_id.as_deref(), Some("fpost_local_42"));
        assert_eq!(log[0].auth.as_deref(), Some("Bearer tok_abc"));
        assert_eq!(log[0].body, "Idempotent moment");

        assert_eq!(log[1].query_id, None);
        assert_eq!(log[1].header_id, None);
        assert_eq!(log[1].auth.as_deref(), Some("Bearer tok_abc"));

        srv.abort();
    }

    #[tokio::test]
    async fn moments_client_ranked_list_feedback_and_recommendation_profile() {
        let seen_sort = Arc::new(Mutex::new(Option::<String>::None));
        let seen_sort_srv = Arc::clone(&seen_sort);

        let app = Router::new()
            .route(
                "/api/v1/fabushi/moments",
                get(move |Query(q): Query<HashMap<String, String>>| {
                    let seen_inner = Arc::clone(&seen_sort_srv);
                    async move {
                        *seen_inner.lock() = q.get("sort").cloned();
                        Json(FabushiMomentsListResponse {
                            posts: vec![FabushiMomentPostDto {
                                id: "fpost_reco_1".into(),
                                body: "Ranked insight".into(),
                                recommendation_score: Some(0.91),
                                recommendation_reason: Some("High relevance".into()),
                                ..Default::default()
                            }],
                            profiles: vec![],
                            total: 1,
                        })
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/moments/{id}/feedback",
                post(
                    |Path(id): Path<String>, Json(req): Json<FabushiMomentFeedbackRequest>| async move {
                        let hidden = matches!(
                            req.kind,
                            FabushiMomentFeedbackKindDto::NotInterested
                                | FabushiMomentFeedbackKindDto::Hide
                        );
                        Json(FabushiMomentFeedbackResponse {
                            ok: true,
                            post_id: id,
                            hidden,
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/moments/recommendation-profile",
                get(|| async {
                    Json(FabushiMomentProfileSummaryDto {
                        top_interests: vec!["rust".into(), "systems".into()],
                        avoid_topics: vec!["ops_debug".into()],
                        muted_topics: vec![],
                        autonomous_enabled: true,
                        profile_warmth: 0.68,
                        recent_reject_count: 2,
                    })
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = MomentsClient::new(HttpClient::new(format!("http://{addr}")));

        let ranked = client
            .list_moments_ranked(
                "tok_xyz",
                None,
                None,
                Some(25),
                Some(FabushiMomentRankModeDto::Recommended),
            )
            .await
            .expect("list_moments_ranked");
        assert_eq!(seen_sort.lock().as_deref(), Some("recommended"));
        assert_eq!(ranked.posts.len(), 1);
        assert_eq!(ranked.posts[0].recommendation_score, Some(0.91));

        let fb = client
            .submit_moment_feedback(
                "tok_xyz",
                "fpost_reco_1",
                &FabushiMomentFeedbackRequest {
                    kind: FabushiMomentFeedbackKindDto::NotInterested,
                    dwell_ms: None,
                    topic: Some("ops_debug".into()),
                    author_id: Some("bot:777000".into()),
                    reason: Some("Low value".into()),
                },
            )
            .await
            .expect("submit_moment_feedback");
        assert!(fb.ok);
        assert_eq!(fb.post_id, "fpost_reco_1");
        assert!(fb.hidden);

        let profile = client
            .get_moment_recommendation_profile("tok_xyz")
            .await
            .expect("get_moment_recommendation_profile");
        assert_eq!(profile.top_interests, vec!["rust", "systems"]);
        assert_eq!(profile.avoid_topics, vec!["ops_debug"]);
        assert!(profile.autonomous_enabled);

        srv.abort();
    }

    #[tokio::test]
    async fn moments_client_forwards_butler_fields_filtered_list_and_generate_now() {
        use gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentCandidateHintsDto;

        assert_eq!(
            build_moments_list_path_filtered(
                Some("bot:777000"),
                None,
                Some(15),
                Some(FabushiMomentRankModeDto::Latest),
                Some("milestone_artifact"),
                Some("pcmt:1/2"),
            ),
            "/api/v1/fabushi/moments?author_id=bot%3A777000&limit=15&sort=latest&butler_archetype=milestone_artifact&commitment_id=pcmt%3A1%2F2"
        );

        let seen_query = Arc::new(Mutex::new(HashMap::<String, String>::new()));
        let seen_query_srv = Arc::clone(&seen_query);

        let app = Router::new()
            .route(
                "/api/v1/fabushi/moments",
                get(move |Query(q): Query<HashMap<String, String>>| {
                    let seen_inner = Arc::clone(&seen_query_srv);
                    async move {
                        *seen_inner.lock() = q.clone();
                        Json(FabushiMomentsListResponse {
                            posts: vec![FabushiMomentPostDto {
                                id: "fpost_butler_7".to_string(),
                                title: "Release built".to_string(),
                                body: "Artifacts verified.".to_string(),
                                action_prompt: Some("Review release checklist".to_string()),
                                butler_archetype: q.get("butler_archetype").cloned(),
                                commitment_id: q.get("commitment_id").cloned(),
                                coalesce_key: Some("release:v2.62.0".to_string()),
                                candidate_hints: Some(FabushiMomentCandidateHintsDto {
                                    topic_tags: vec!["release".to_string()],
                                    user_relevance_score: Some(0.95),
                                    anti_noise_score: Some(0.90),
                                    evidence_summary: Some("CI green".to_string()),
                                    local_gate_verified: true,
                                    origin_kind: Some("butler_proactive".to_string()),
                                }),
                                ..Default::default()
                            }],
                            profiles: vec![],
                            total: 1,
                        })
                    }
                })
                .post(|Json(req): Json<FabushiMomentPublishRequest>| async move {
                    Json(FabushiMomentPublishResponse {
                        post: FabushiMomentPostDto {
                            id: "fpost_butler_echo".to_string(),
                            title: req.title.unwrap_or_default(),
                            body: req.body,
                            action_prompt: req.action_prompt,
                            butler_archetype: req.butler_archetype,
                            commitment_id: req.commitment_id,
                            coalesce_key: req.coalesce_key,
                            candidate_hints: req.candidate_hints,
                            ..Default::default()
                        },
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/feed/generate",
                post(|Json(req): Json<FabushiFeedGenerateRequest>| async move {
                    Json(FabushiFeedGenerateResponse {
                        outcome: "created".to_string(),
                        post: None,
                        reason: req.topic_instruction,
                    })
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = MomentsClient::new(HttpClient::new(format!("http://{addr}")));

        let hints = FabushiMomentCandidateHintsDto {
            topic_tags: vec!["rust".to_string(), "proactive".to_string()],
            user_relevance_score: Some(0.91),
            anti_noise_score: Some(0.89),
            evidence_summary: Some("Verified build milestone".to_string()),
            local_gate_verified: true,
            origin_kind: Some("butler_proactive".to_string()),
        };
        let pub_resp = client
            .publish_moment(
                "tok_butler",
                &FabushiMomentPublishRequest {
                    title: Some("Milestone ready".to_string()),
                    body: "Build passed cleanly.".to_string(),
                    butler_archetype: Some("milestone_artifact".to_string()),
                    commitment_id: Some("pcmt_42".to_string()),
                    coalesce_key: Some("proj:alpha".to_string()),
                    action_prompt: Some("Open artifact summary".to_string()),
                    candidate_hints: Some(hints.clone()),
                    ..Default::default()
                },
            )
            .await
            .expect("publish butler moment");
        assert_eq!(
            pub_resp.post.butler_archetype.as_deref(),
            Some("milestone_artifact")
        );
        assert_eq!(pub_resp.post.commitment_id.as_deref(), Some("pcmt_42"));
        assert_eq!(pub_resp.post.coalesce_key.as_deref(), Some("proj:alpha"));
        assert_eq!(
            pub_resp.post.action_prompt.as_deref(),
            Some("Open artifact summary")
        );
        assert_eq!(pub_resp.post.candidate_hints, Some(hints));

        let filtered = client
            .list_moments_filtered(
                "tok_butler",
                Some("bot:777000"),
                None,
                Some(10),
                Some(FabushiMomentRankModeDto::Recommended),
                Some("milestone_artifact"),
                Some("pcmt_42"),
            )
            .await
            .expect("list_moments_filtered");
        assert_eq!(
            seen_query.lock().get("butler_archetype").map(String::as_str),
            Some("milestone_artifact")
        );
        assert_eq!(
            seen_query.lock().get("commitment_id").map(String::as_str),
            Some("pcmt_42")
        );
        assert_eq!(filtered.posts.len(), 1);
        assert_eq!(
            filtered.posts[0].coalesce_key.as_deref(),
            Some("release:v2.62.0")
        );
        assert!(
            filtered.posts[0]
                .candidate_hints
                .as_ref()
                .is_some_and(|h| h.local_gate_verified)
        );

        let generated = client
            .generate_now(
                "tok_butler",
                &FabushiFeedGenerateRequest {
                    topic_instruction: Some("Summarize today's milestones".to_string()),
                    bot_id: Some(777_000),
                    ..Default::default()
                },
            )
            .await
            .expect("generate_now");
        assert_eq!(generated.outcome, "created");
        assert_eq!(
            generated.reason.as_deref(),
            Some("Summarize today's milestones")
        );

        srv.abort();
    }
}
