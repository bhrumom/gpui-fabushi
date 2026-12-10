//! Canonical async HTTP client methods for Fabushi Full AI Moderation,
//! Official Designated Model Policies, Visibility Transitions, and
//! Reporter-Quota Community Reporting (`/api/v1/fabushi/moderation/*` and
//! `PATCH /api/v1/fabushi/{moments,shop/goods,scenes}/{id}/visibility`).

use gpui_telegram_proto::moderation_contracts::{
    ContentReportsListResponse, ContentVisibility, ModerationAuditsListResponse,
    OfficialModerationModelsResponse, SubmitContentReportRequest, SubmitContentReportResponse,
    UpdateContentVisibilityRequest, UpdateContentVisibilityResponse,
};
use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::client::TelegramClient;
use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::{extract_api_error, percent_encode_rfc3986};

fn validate_resource_id<'a>(kind: &str, raw: &'a str) -> Result<&'a str, HttpClientError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!("{kind} must not be empty, '.', or '..'"),
        });
    }
    Ok(trimmed)
}

pub(crate) fn build_my_reports_path(limit: Option<u32>) -> String {
    match limit {
        Some(n) => format!("/api/v1/fabushi/moderation/reports/mine?limit={n}"),
        None => "/api/v1/fabushi/moderation/reports/mine".to_string(),
    }
}

pub(crate) fn build_my_audits_path(limit: Option<u32>) -> String {
    match limit {
        Some(n) => format!("/api/v1/fabushi/moderation/audits/mine?limit={n}"),
        None => "/api/v1/fabushi/moderation/audits/mine".to_string(),
    }
}

pub(crate) fn build_moment_visibility_path(moment_id: &str) -> Result<String, HttpClientError> {
    let id = validate_resource_id("moment_id", moment_id)?;
    Ok(format!(
        "/api/v1/fabushi/moments/{}/visibility",
        percent_encode_rfc3986(id)
    ))
}

pub(crate) fn build_shop_goods_visibility_path(goods_id: &str) -> Result<String, HttpClientError> {
    let id = validate_resource_id("goods_id", goods_id)?;
    Ok(format!(
        "/api/v1/fabushi/shop/goods/{}/visibility",
        percent_encode_rfc3986(id)
    ))
}

pub(crate) fn build_code_scene_visibility_path(scene_id: &str) -> Result<String, HttpClientError> {
    let id = validate_resource_id("scene_id", scene_id)?;
    Ok(format!(
        "/api/v1/fabushi/scenes/{}/visibility",
        percent_encode_rfc3986(id)
    ))
}

fn extract_moderation_api_error(status: StatusCode, body: &str) -> HttpClientError {
    let trimmed = body.trim();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        let primary = v
            .get("summary_zh")
            .or_else(|| v.get("message_zh"))
            .or_else(|| v.get("message"))
            .or_else(|| v.get("description"))
            .or_else(|| v.get("error"))
            .or_else(|| v.get("verdict").and_then(|verdict| verdict.get("summary_zh")))
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(base) = primary {
            let mut msg = base.to_string();
            let hints = v
                .get("remediation_hints")
                .or_else(|| {
                    v.get("verdict")
                        .and_then(|verdict| verdict.get("remediation_hints"))
                })
                .and_then(|arr| arr.as_array());
            if let Some(arr) = hints {
                let collected: Vec<&str> = arr
                    .iter()
                    .filter_map(|item| item.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                if !collected.is_empty() {
                    msg.push_str(" | 建议：");
                    msg.push_str(&collected.join("；"));
                }
            }
            return match status {
                StatusCode::UNAUTHORIZED => HttpClientError::Unauthorized(msg),
                StatusCode::CONFLICT => HttpClientError::Conflict(msg),
                _ => HttpClientError::Api {
                    status: status.as_u16(),
                    message: msg,
                },
            };
        }
    }
    extract_api_error(status, body)
}

impl HttpClient {
    async fn request_moderation_json<
        B: Serialize + ?Sized,
        R: DeserializeOwned + Send + 'static,
    >(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<&B>,
    ) -> Result<R, HttpClientError> {
        let client = self.client.clone();
        let url = self.endpoint_url(path);
        let bearer = token
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        let json_body = match body {
            Some(b) => Some(serde_json::to_value(b)?),
            None => None,
        };
        self.run_on_tokio(async move {
            let mut req = client.request(method, &url);
            if let Some(ref tok) = bearer {
                req = req.bearer_auth(tok);
            }
            if let Some(ref val) = json_body {
                req = req.json(val);
            }
            let resp = req.send().await?;
            let status = resp.status();
            let text = resp.text().await?;
            if !status.is_success() {
                return Err(extract_moderation_api_error(status, &text));
            }
            Ok(serde_json::from_str(&text)?)
        })
        .await
    }

    /// Submits a reporter-quota community report across any of the 10 public domains
    /// (`POST /api/v1/fabushi/moderation/report`).
    pub async fn submit_content_report(
        &self,
        token: &str,
        req: &SubmitContentReportRequest,
    ) -> Result<SubmitContentReportResponse, HttpClientError> {
        self.request_moderation_json(
            Method::POST,
            "/api/v1/fabushi/moderation/report",
            Some(token),
            Some(req),
        )
        .await
    }

    /// Fetches the server-authoritative official designated moderation model catalog and per-domain policies
    /// (`GET /api/v1/fabushi/moderation/models`).
    pub async fn list_official_moderation_models(
        &self,
        token: Option<&str>,
    ) -> Result<OfficialModerationModelsResponse, HttpClientError> {
        self.request_moderation_json(
            Method::GET,
            "/api/v1/fabushi/moderation/models",
            token,
            None::<&()>,
        )
        .await
    }

    /// Lists content reports filed by the authenticated user
    /// (`GET /api/v1/fabushi/moderation/reports/mine?limit=...`).
    pub async fn list_my_content_reports(
        &self,
        token: &str,
        limit: Option<u32>,
    ) -> Result<ContentReportsListResponse, HttpClientError> {
        let path = build_my_reports_path(limit);
        self.request_moderation_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Lists AI moderation audit records associated with the authenticated user
    /// (`GET /api/v1/fabushi/moderation/audits/mine?limit=...`).
    pub async fn list_my_moderation_audits(
        &self,
        token: &str,
        limit: Option<u32>,
    ) -> Result<ModerationAuditsListResponse, HttpClientError> {
        let path = build_my_audits_path(limit);
        self.request_moderation_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Updates visibility (`private` <-> `public`) of a Moment post
    /// (`PATCH /api/v1/fabushi/moments/{moment_id}/visibility`).
    pub async fn update_moment_visibility(
        &self,
        token: &str,
        moment_id: &str,
        visibility: ContentVisibility,
    ) -> Result<UpdateContentVisibilityResponse, HttpClientError> {
        let path = build_moment_visibility_path(moment_id)?;
        let body = UpdateContentVisibilityRequest { visibility };
        self.request_moderation_json(Method::PATCH, &path, Some(token), Some(&body))
            .await
    }

    /// Updates visibility (`private` <-> `public`) of a Fabushi Shop goods listing
    /// (`PATCH /api/v1/fabushi/shop/goods/{goods_id}/visibility`).
    pub async fn update_shop_goods_visibility(
        &self,
        token: &str,
        goods_id: &str,
        visibility: ContentVisibility,
    ) -> Result<UpdateContentVisibilityResponse, HttpClientError> {
        let path = build_shop_goods_visibility_path(goods_id)?;
        let body = UpdateContentVisibilityRequest { visibility };
        self.request_moderation_json(Method::PATCH, &path, Some(token), Some(&body))
            .await
    }

    /// Updates visibility (`private` <-> `public`) of a Code Scene
    /// (`PATCH /api/v1/fabushi/scenes/{scene_id}/visibility`).
    pub async fn update_code_scene_visibility(
        &self,
        token: &str,
        scene_id: &str,
        visibility: ContentVisibility,
    ) -> Result<UpdateContentVisibilityResponse, HttpClientError> {
        let path = build_code_scene_visibility_path(scene_id)?;
        let body = UpdateContentVisibilityRequest { visibility };
        self.request_moderation_json(Method::PATCH, &path, Some(token), Some(&body))
            .await
    }
}

impl TelegramClient {
    /// Submits a reporter-quota community report (`POST /api/v1/fabushi/moderation/report`).
    pub async fn submit_content_report(
        &self,
        req: &SubmitContentReportRequest,
    ) -> Result<SubmitContentReportResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client.submit_content_report(&token, req).await
    }

    /// Lists official designated moderation models (`GET /api/v1/fabushi/moderation/models`).
    pub async fn list_official_moderation_models(
        &self,
    ) -> Result<OfficialModerationModelsResponse, HttpClientError> {
        let token = self.token();
        self.http_client
            .list_official_moderation_models(token.as_deref())
            .await
    }

    /// Lists content reports filed by the signed-in user
    /// (`GET /api/v1/fabushi/moderation/reports/mine?limit=...`).
    pub async fn list_my_content_reports(
        &self,
        limit: Option<u32>,
    ) -> Result<ContentReportsListResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .list_my_content_reports(&token, limit)
            .await
    }

    /// Lists moderation audits associated with the signed-in user
    /// (`GET /api/v1/fabushi/moderation/audits/mine?limit=...`).
    pub async fn list_my_moderation_audits(
        &self,
        limit: Option<u32>,
    ) -> Result<ModerationAuditsListResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .list_my_moderation_audits(&token, limit)
            .await
    }

    /// Updates a Moment's visibility (`PATCH /api/v1/fabushi/moments/{moment_id}/visibility`).
    pub async fn update_moment_visibility(
        &self,
        moment_id: &str,
        visibility: ContentVisibility,
    ) -> Result<UpdateContentVisibilityResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .update_moment_visibility(&token, moment_id, visibility)
            .await
    }

    /// Updates a Shop goods listing's visibility
    /// (`PATCH /api/v1/fabushi/shop/goods/{goods_id}/visibility`).
    pub async fn update_shop_goods_visibility(
        &self,
        goods_id: &str,
        visibility: ContentVisibility,
    ) -> Result<UpdateContentVisibilityResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .update_shop_goods_visibility(&token, goods_id, visibility)
            .await
    }

    /// Updates a Code Scene's visibility
    /// (`PATCH /api/v1/fabushi/scenes/{scene_id}/visibility`).
    pub async fn update_code_scene_visibility(
        &self,
        scene_id: &str,
        visibility: ContentVisibility,
    ) -> Result<UpdateContentVisibilityResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .update_code_scene_visibility(&token, scene_id, visibility)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use axum::extract::{Path, Query};
    use axum::http::{HeaderMap, StatusCode as AxumStatus, header};
    use axum::routing::{get, patch, post};
    use axum::{Json, Router};
    use gpui_telegram_proto::moderation_contracts::{
        ContentReportDto, FABUSHI_MODERATION_BOT_DISPLAY_NAME, FABUSHI_MODERATION_BOT_USER_ID,
        FABUSHI_MODERATION_BOT_USERNAME, MODERATION_RUBRIC_VERSION_V1, ModerationAuditDto,
        ModerationContentDomain, ModerationOutcomeStatus, ModerationVerdictDto,
        OfficialModerationDomainPolicyDto, OfficialModerationModelDescriptorDto,
        ReportReasonCategory,
    };
    use tokio::net::TcpListener;

    fn sample_verdict(
        domain: ModerationContentDomain,
        outcome: ModerationOutcomeStatus,
    ) -> ModerationVerdictDto {
        ModerationVerdictDto {
            rubric_version: MODERATION_RUBRIC_VERSION_V1.to_string(),
            domain,
            reviewer_name: domain.reviewer_persona_zh().to_string(),
            model_id: "deepseek-v3.2".to_string(),
            content_sha256: "a".repeat(64),
            outcome,
            overall_score: 92,
            confidence: 0.94,
            violations: Vec::new(),
            dimension_scores: Vec::new(),
            summary_zh: "官方 AI 审核已完成。".to_string(),
            summary_en: "Official AI review completed.".to_string(),
            remediation_hints: Vec::new(),
            reviewed_at_ms: 1_765_000_000_000,
        }
    }

    #[test]
    fn moderation_paths_encode_ids_and_reject_invalid_ids() {
        assert_eq!(
            build_my_reports_path(None),
            "/api/v1/fabushi/moderation/reports/mine"
        );
        assert_eq!(
            build_my_reports_path(Some(25)),
            "/api/v1/fabushi/moderation/reports/mine?limit=25"
        );
        assert_eq!(
            build_my_audits_path(None),
            "/api/v1/fabushi/moderation/audits/mine"
        );
        assert_eq!(
            build_my_audits_path(Some(10)),
            "/api/v1/fabushi/moderation/audits/mine?limit=10"
        );
        assert_eq!(
            build_moment_visibility_path("fpost:a/b").unwrap(),
            "/api/v1/fabushi/moments/fpost%3Aa%2Fb/visibility"
        );
        assert_eq!(
            build_shop_goods_visibility_path("fgoods_1").unwrap(),
            "/api/v1/fabushi/shop/goods/fgoods_1/visibility"
        );
        assert_eq!(
            build_code_scene_visibility_path("scene/01").unwrap(),
            "/api/v1/fabushi/scenes/scene%2F01/visibility"
        );
        for bad in ["", "   ", ".", ".."] {
            assert!(build_moment_visibility_path(bad).is_err());
            assert!(build_shop_goods_visibility_path(bad).is_err());
            assert!(build_code_scene_visibility_path(bad).is_err());
        }
    }

    #[test]
    fn extract_moderation_api_error_formats_summary_and_hints() {
        let body = serde_json::json!({
            "summary_zh": "内容包含高风险恶意脚本，未通过官方 AI 审核。",
            "remediation_hints": ["移除内联 eval 脚本", "补充安全说明"]
        })
        .to_string();
        match extract_moderation_api_error(StatusCode::UNPROCESSABLE_ENTITY, &body) {
            HttpClientError::Api { status, message } => {
                assert_eq!(status, 422);
                assert!(message.contains("内容包含高风险恶意脚本"));
                assert!(message.contains("移除内联 eval 脚本"));
                assert!(message.contains("补充安全说明"));
            }
            other => panic!("expected Api 422 error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn moderation_client_all_seven_routes_roundtrip() {
        let app = Router::new()
            .route(
                "/api/v1/fabushi/moderation/report",
                post(
                    |headers: HeaderMap, Json(req): Json<SubmitContentReportRequest>| async move {
                        assert_eq!(
                            headers
                                .get(header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok_mod")
                        );
                        assert_eq!(req.domain, ModerationContentDomain::Music);
                        assert_eq!(req.target_id, "cr_music_42");
                        assert_eq!(req.reason_category, ReportReasonCategory::ScamOrFraud);
                        Json(SubmitContentReportResponse {
                            report_id: "rep_42".to_string(),
                            status: ModerationOutcomeStatus::TakenDown,
                            takedown_applied: true,
                            verdict: sample_verdict(
                                ModerationContentDomain::Music,
                                ModerationOutcomeStatus::TakenDown,
                            ),
                            billed_to_reporter: true,
                            billed_model_id: "gemini-2.5-flash".to_string(),
                            notification_sent: true,
                            message_zh: "举报核实违规，已自动下架并通知双方。".to_string(),
                            message_en: "Violation confirmed; taken down and notified.".to_string(),
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/moderation/models",
                get(|| async {
                    Json(OfficialModerationModelsResponse {
                        rubric_version: MODERATION_RUBRIC_VERSION_V1.to_string(),
                        reviewer_bot_user_id: FABUSHI_MODERATION_BOT_USER_ID,
                        reviewer_bot_username: FABUSHI_MODERATION_BOT_USERNAME.to_string(),
                        reviewer_bot_display_name: FABUSHI_MODERATION_BOT_DISPLAY_NAME.to_string(),
                        official_models: vec![OfficialModerationModelDescriptorDto {
                            model_id: "deepseek-v3.2".to_string(),
                            vendor: "deepseek".to_string(),
                            display_name: "DeepSeek V3.2".to_string(),
                            cost_tier: "economical".to_string(),
                            rationale: "Official Go-tier text policy reviewer".to_string(),
                            input_per_million_micros: 280_000,
                            output_per_million_micros: 1_100_000,
                            context_window: 128_000,
                            supported_domains: vec![ModerationContentDomain::Moment],
                        }],
                        domain_policies: vec![OfficialModerationDomainPolicyDto {
                            domain: ModerationContentDomain::Moment,
                            display_name_zh: "动态".to_string(),
                            display_name_en: "Moment".to_string(),
                            reviewer_persona_zh: "动态专用 AI 审核员".to_string(),
                            reviewer_persona_en: "Fabushi Dedicated Moment AI Reviewer".to_string(),
                            primary_model_id: "deepseek-v3.2".to_string(),
                            fallback_model_ids: vec!["gemini-2.5-flash".to_string()],
                            min_overall_score: 80,
                            min_safety_score: 90,
                        }],
                        local_and_byok_allowed: false,
                        free_models_allowed: false,
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/moderation/reports/mine",
                get(
                    |headers: HeaderMap, Query(q): Query<HashMap<String, String>>| async move {
                        assert_eq!(
                            headers
                                .get(header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok_mod")
                        );
                        assert_eq!(q.get("limit").map(String::as_str), Some("15"));
                        Json(ContentReportsListResponse {
                            reports: vec![ContentReportDto {
                                report_id: "rep_42".to_string(),
                                domain: ModerationContentDomain::Music,
                                target_id: "cr_music_42".to_string(),
                                target_title: Some("Sample Track".to_string()),
                                reporter_user_id: 2001,
                                author_user_id: Some(1001),
                                reason_category: ReportReasonCategory::ScamOrFraud,
                                reason_detail: "Contains phishing links".to_string(),
                                content_sha256: "b".repeat(64),
                                status: ModerationOutcomeStatus::TakenDown,
                                takedown_applied: true,
                                billed_model_id: "gemini-2.5-flash".to_string(),
                                verdict: None,
                                created_at_ms: 1_765_000_000_000,
                                resolved_at_ms: Some(1_765_000_001_000),
                            }],
                            total: 1,
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/moderation/audits/mine",
                get(
                    |headers: HeaderMap, Query(q): Query<HashMap<String, String>>| async move {
                        assert_eq!(
                            headers
                                .get(header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok_mod")
                        );
                        assert_eq!(q.get("limit").map(String::as_str), Some("8"));
                        Json(ModerationAuditsListResponse {
                            audits: vec![ModerationAuditDto {
                                audit_id: "aud_1".to_string(),
                                domain: ModerationContentDomain::Moment,
                                target_id: "fpost_1".to_string(),
                                mode: "publish_review".to_string(),
                                actor_user_id: 1001,
                                billed_user_id: 1001,
                                visibility: ContentVisibility::Public,
                                model_id: "deepseek-v3.2".to_string(),
                                content_sha256: "c".repeat(64),
                                outcome: ModerationOutcomeStatus::Approved,
                                overall_score: 95,
                                confidence: 0.96,
                                summary_zh: "审核通过，已自动发布。".to_string(),
                                summary_en: "Approved and auto-published.".to_string(),
                                verdict: None,
                                created_at_ms: 1_765_000_000_000,
                            }],
                            total: 1,
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/moments/{id}/visibility",
                patch(
                    |headers: HeaderMap,
                     Path(id): Path<String>,
                     Json(req): Json<UpdateContentVisibilityRequest>| async move {
                        assert_eq!(
                            headers
                                .get(header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok_mod")
                        );
                        Json(UpdateContentVisibilityResponse {
                            domain: ModerationContentDomain::Moment,
                            target_id: id,
                            visibility: req.visibility,
                            moderation_triggered: req.visibility.is_public(),
                            verdict: req.visibility.is_public().then(|| {
                                sample_verdict(
                                    ModerationContentDomain::Moment,
                                    ModerationOutcomeStatus::Approved,
                                )
                            }),
                            message_zh: "动态可见性已更新。".to_string(),
                            message_en: "Moment visibility updated.".to_string(),
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/shop/goods/{id}/visibility",
                patch(
                    |Path(id): Path<String>, Json(req): Json<UpdateContentVisibilityRequest>| async move {
                        Json(UpdateContentVisibilityResponse {
                            domain: ModerationContentDomain::Product,
                            target_id: id,
                            visibility: req.visibility,
                            moderation_triggered: req.visibility.is_public(),
                            verdict: None,
                            message_zh: "商品可见性已更新。".to_string(),
                            message_en: "Product visibility updated.".to_string(),
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/scenes/{id}/visibility",
                patch(
                    |Path(id): Path<String>, Json(req): Json<UpdateContentVisibilityRequest>| async move {
                        if id == "scene_rejected" {
                            return (
                                AxumStatus::UNPROCESSABLE_ENTITY,
                                Json(serde_json::json!({
                                    "summary_zh": "代码场景存在危险外连，未通过审核。",
                                    "remediation_hints": ["移除未授权脚本请求"]
                                })),
                            );
                        }
                        (
                            AxumStatus::OK,
                            Json(
                                serde_json::to_value(UpdateContentVisibilityResponse {
                                    domain: ModerationContentDomain::CodeScene,
                                    target_id: id,
                                    visibility: req.visibility,
                                    moderation_triggered: req.visibility.is_public(),
                                    verdict: None,
                                    message_zh: "代码场景可见性已更新。".to_string(),
                                    message_en: "Code scene visibility updated.".to_string(),
                                })
                                .unwrap(),
                            ),
                        )
                    },
                ),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let http = HttpClient::new(format!("http://{addr}"));

        let models = http
            .list_official_moderation_models(None)
            .await
            .expect("list models");
        assert!(!models.local_and_byok_allowed);
        assert!(!models.free_models_allowed);
        assert_eq!(models.reviewer_bot_username, FABUSHI_MODERATION_BOT_USERNAME);

        let report_resp = http
            .submit_content_report(
                "tok_mod",
                &SubmitContentReportRequest {
                    domain: ModerationContentDomain::Music,
                    target_id: "cr_music_42".to_string(),
                    reason_category: ReportReasonCategory::ScamOrFraud,
                    reason_detail: "Contains phishing links".to_string(),
                    evidence_urls: Vec::new(),
                },
            )
            .await
            .expect("submit report");
        assert!(report_resp.takedown_applied);
        assert!(report_resp.billed_to_reporter);
        assert_eq!(report_resp.billed_model_id, "gemini-2.5-flash");

        let my_reports = http
            .list_my_content_reports("tok_mod", Some(15))
            .await
            .expect("list my reports");
        assert_eq!(my_reports.total, 1);
        assert_eq!(my_reports.reports[0].report_id, "rep_42");

        let my_audits = http
            .list_my_moderation_audits("tok_mod", Some(8))
            .await
            .expect("list my audits");
        assert_eq!(my_audits.total, 1);
        assert_eq!(my_audits.audits[0].audit_id, "aud_1");

        let moment_vis = http
            .update_moment_visibility("tok_mod", "fpost_1", ContentVisibility::Public)
            .await
            .expect("update moment visibility");
        assert_eq!(moment_vis.visibility, ContentVisibility::Public);
        assert!(moment_vis.moderation_triggered);

        let goods_vis = http
            .update_shop_goods_visibility("tok_mod", "fgoods_1", ContentVisibility::Private)
            .await
            .expect("update shop goods visibility");
        assert_eq!(goods_vis.visibility, ContentVisibility::Private);
        assert!(!goods_vis.moderation_triggered);

        let scene_vis = http
            .update_code_scene_visibility("tok_mod", "scene_1", ContentVisibility::Public)
            .await
            .expect("update code scene visibility");
        assert_eq!(scene_vis.visibility, ContentVisibility::Public);

        let rejected = http
            .update_code_scene_visibility("tok_mod", "scene_rejected", ContentVisibility::Public)
            .await
            .expect_err("rejected visibility upgrade should return 422");
        match rejected {
            HttpClientError::Api { status, message } => {
                assert_eq!(status, 422);
                assert!(message.contains("危险外连"));
                assert!(message.contains("移除未授权脚本请求"));
            }
            other => panic!("expected Api 422, got {other:?}"),
        }

        srv.abort();
    }
}
