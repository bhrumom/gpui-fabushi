//! Unified Server-Authoritative Official AI Moderation, Visibility Upgrade Gate,
//! Official Designated Model Routing, `@FabushiReviewBot` Notification Delivery,
//! and Reporter-Quota Community Content Reporting (`/api/v1/fabushi/moderation/*`).
//!
//! Security & Governance Invariants:
//! - Private self-only content (`ContentVisibility::Private`) bypasses AI moderation completely
//!   with zero token / quota cost and is hidden from all non-owners.
//! - Public content across ALL 10 domains MUST pass server-side official AI review using
//!   ONLY curated paid Go-subscription models (`fabushi_subscription::moderation_models`).
//!   Client verdicts, local/Ollama models, free models, and user BYOK endpoints are strictly
//!   forbidden for authoritative moderation.
//! - Approved public content goes live automatically with ZERO human review queue.
//! - Community reports are billed to the REPORTER's official subscription/credit quota:
//!   - Confirmed violation -> automatic cross-domain takedown + `@FabushiReviewBot` DM &
//!     notification to BOTH reporter and author.
//!   - No violation -> content stays live + `@FabushiReviewBot` DM & notification to reporter.

use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, patch, post},
};
use chrono::Utc;
use fabushi_harness::gateway::{UnifiedMessage, UnifiedRequest, UnifiedRole};
use fabushi_harness::moderation::{
    DEFAULT_REPORT_COOLDOWN_SECS, DEFAULT_REPORT_DAILY_LIMIT, MODERATION_RUBRIC_VERSION,
    ModerationAiDriver, ModerationDriverError, ModerationEngineError, ModerationMode,
    ModerationNotificationMessage, ModerationRawCompletion, ModerationReportContext,
    ModerationRunOutput, ModerationSubmission, ReportEligibilityInput, ReportGuardError,
    build_publish_rejected_notification, build_report_dismissed_reporter_notification,
    build_report_takedown_author_notification, build_report_takedown_reporter_notification,
    check_report_eligibility, designated_models_for_domain, run_domain_moderation,
    run_stage1_preflight, stage1_finding_to_violation,
};
use fabushi_subscription::moderation_models::{
    build_official_moderation_models_response, validate_moderation_model_strict,
};
use fabushi_subscription::routing::HostedRoutingPool;
use gpui_telegram_community::store::ops::insert_notification_conn;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::community_contracts::CommunityNotificationKind;
use gpui_telegram_proto::sync::UpdateEvent;
use gpui_telegram_proto::ws::WsServerFrame;
use gpui_telegram_proto::{
    ContentVisibility, FABUSHI_MODERATION_BOT_DISPLAY_NAME, FABUSHI_MODERATION_BOT_USER_ID,
    FABUSHI_MODERATION_BOT_USERNAME, ModerationContentDomain, ModerationOutcomeStatus,
    ModerationVerdictDto, SubmitContentReportRequest, SubmitContentReportResponse,
    UpdateContentVisibilityRequest, UpdateContentVisibilityResponse,
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::atproto_bridge::creations_bridge::on_creation_unpublished_or_deleted;
use crate::db::billing_store::{BillingRejection, personal_workspace_id};
use crate::db::moderation_store::{NewContentModerationAudit, NewContentReportRecord};
use crate::routes::community::{broadcast_community_event, delete_post_in_search};
use crate::routes::err_resp;
use crate::routes::magpie_api::{HostedInternalTurnError, execute_hosted_internal_turn};
use crate::server::{AppState, AuthBearer};

const MAX_MODERATION_BODY_BYTES: usize = 64 * 1024;
const DEFAULT_MODERATION_LIST_LIMIT: usize = 50;

/// Test-only async hook allowing deterministic unit tests inside `gpui_telegram_server`
/// without any production fake LLM stubs.
#[cfg(test)]
pub(crate) type TestModerationAiOverrideFn = Arc<
    dyn Fn(String, String, String) -> Result<ModerationRawCompletion, ModerationDriverError>
        + Send
        + Sync,
>;

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_MODERATION_AI_OVERRIDE: TestModerationAiOverrideFn;
}

#[cfg(test)]
pub(crate) fn has_test_moderation_override() -> bool {
    TEST_MODERATION_AI_OVERRIDE.try_with(|_| ()).is_ok()
}

#[cfg(not(test))]
pub(crate) fn has_test_moderation_override() -> bool {
    false
}

/// Extracts bounded UTF-8 text snippets of code/markup assets (`html`, `js`, `mjs`, `css`, `svg`,
/// `json`) from a `.fapp` archive so official MiniApp/Game AI reviewers audit actual executable
/// content rather than manifest metadata alone.
pub(crate) fn extract_fapp_archive_code_artifacts(
    package_bytes: &[u8],
) -> Vec<fabushi_harness::moderation::ModerationArtifactField> {
    if package_bytes.is_empty() {
        return Vec::new();
    }
    let policy = fabushi_harness::apps::FappVerificationPolicy::default()
        .allow_self_signed_community(true)
        .allow_local_dev(true);
    let Ok(verified) = fabushi_harness::apps::inspect_and_verify_fapp(package_bytes, &policy)
    else {
        return Vec::new();
    };
    const MAX_FILES: usize = 6;
    const MAX_PER_FILE_CHARS: usize = 6_000;
    const MAX_TOTAL_CHARS: usize = 24_000;
    let mut out = Vec::new();
    let mut total_chars = 0usize;
    for (path, bytes) in &verified.files {
        if out.len() >= MAX_FILES || total_chars >= MAX_TOTAL_CHARS {
            break;
        }
        let lower = path.to_ascii_lowercase();
        let is_code_asset = lower.ends_with(".html")
            || lower.ends_with(".htm")
            || lower.ends_with(".js")
            || lower.ends_with(".mjs")
            || lower.ends_with(".css")
            || lower.ends_with(".svg")
            || (lower.ends_with(".json") && lower != "manifest.json" && lower != "integrity.json");
        if !is_code_asset {
            continue;
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            continue;
        };
        let remaining = MAX_TOTAL_CHARS.saturating_sub(total_chars);
        let budget = MAX_PER_FILE_CHARS.min(remaining);
        if budget == 0 {
            break;
        }
        let snippet: String = text.chars().take(budget).collect();
        if snippet.trim().is_empty() {
            continue;
        }
        total_chars = total_chars.saturating_add(snippet.chars().count());
        out.push(fabushi_harness::moderation::ModerationArtifactField {
            name: path.clone(),
            content: snippet,
        });
    }
    out
}

#[derive(Debug, Default, Deserialize)]
pub struct ModerationListQuery {
    pub limit: Option<usize>,
}

/// Mounts all canonical `/api/v1/fabushi/moderation/*` routes and visibility PATCH routes.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/fabushi/moderation/report", post(moderation_report_submit))
        .route("/api/v1/fabushi/moderation/models", get(moderation_models_list))
        .route(
            "/api/v1/fabushi/moderation/reports/mine",
            get(moderation_reports_mine),
        )
        .route(
            "/api/v1/fabushi/moderation/audits/mine",
            get(moderation_audits_mine),
        )
        .route(
            "/api/v1/fabushi/moments/{id}/visibility",
            patch(moments_visibility_patch),
        )
        .route(
            "/api/v1/fabushi/shop/goods/{id}/visibility",
            patch(shop_goods_visibility_patch),
        )
        .route(
            "/api/v1/fabushi/scenes/{id}/visibility",
            patch(scenes_visibility_patch),
        )
        .layer(DefaultBodyLimit::max(MAX_MODERATION_BODY_BYTES))
}

/// Server-authoritative [`ModerationAiDriver`] executing strictly via official hosted
/// subscription routing (`HostedRoutingPool` + `execute_hosted_internal_turn`) with
/// `preferred_source: None` (official Go subscription or prepaid Credits ONLY; zero free/local/BYOK).
pub struct ServerOfficialModerationDriver {
    state: Arc<AppState>,
    billed_user_id: UserId,
    caller_kind: &'static str,
}

impl ServerOfficialModerationDriver {
    pub fn new(state: Arc<AppState>, billed_user_id: UserId, caller_kind: &'static str) -> Self {
        Self {
            state,
            billed_user_id,
            caller_kind,
        }
    }
}

fn format_billing_rejection(rej: BillingRejection) -> String {
    match rej {
        BillingRejection::InsufficientFunds {
            available_micros,
            required_micros,
            ..
        } => format!(
            "Official subscription or prepaid credit balance insufficient for AI moderation (available_micros={available_micros}, required_micros={required_micros}). Please subscribe to Fabushi Go or top up Credits."
        ),
        BillingRejection::GoLimitExceeded {
            limit_name,
            resets_at,
            ..
        } => format!(
            "Official Go subscription allowance window `{limit_name}` exceeded (resets at {resets_at}). Enable Extra Usage credits or retry after reset."
        ),
        BillingRejection::EntitlementRequired { reason } => reason,
        BillingRejection::PolicyBudgetExceeded { resets_at, .. } => {
            format!("Workspace AI budget limit exceeded (resets at {resets_at}).")
        }
        BillingRejection::FreeLimitExceeded { resets_at, .. } => {
            format!("Free tier cannot be used for official moderation (resets at {resets_at}).")
        }
        BillingRejection::Database(msg) => format!("Billing verification failed: {msg}"),
    }
}

#[async_trait]
impl ModerationAiDriver for ServerOfficialModerationDriver {
    async fn complete_moderation_json(
        &self,
        model_id: &str,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<ModerationRawCompletion, ModerationDriverError> {
        let policy = validate_moderation_model_strict(model_id).map_err(|reason| {
            ModerationDriverError::Unavailable(format!(
                "non-official moderation model rejected: {reason}"
            ))
        })?;

        #[cfg(test)]
        {
            if let Ok(hook) = TEST_MODERATION_AI_OVERRIDE.try_with(Arc::clone) {
                return hook(
                    policy.model_id.to_string(),
                    system_prompt.to_string(),
                    user_prompt.to_string(),
                );
            }
        }

        let workspace_id = personal_workspace_id(self.billed_user_id);
        let unified = UnifiedRequest {
            model: policy.model_id.to_string(),
            system_prompt: system_prompt.to_string(),
            messages: vec![UnifiedMessage {
                role: UnifiedRole::User,
                content: user_prompt.to_string(),
                name: None,
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning: None,
                images: Vec::new(),
                audio: Vec::new(),
            }],
            tools: Vec::new(),
            temperature: Some(0.0),
            max_tokens: Some(1536),
            thinking_budget_tokens: None,
            stream: false,
        };

        let turn = tokio::time::timeout(
            std::time::Duration::from_secs(45),
            execute_hosted_internal_turn(
                &self.state,
                &workspace_id,
                self.billed_user_id,
                None,
                unified,
                None, // Official Go subscription or prepaid Credits ONLY (never Free, never BYOK)
                self.caller_kind,
                None,
            ),
        )
        .await
        .map_err(|_| {
            ModerationDriverError::UpstreamFailed(
                "Official AI moderation request timed out".to_string(),
            )
        })?;

        match turn {
            Ok(res) => Ok(ModerationRawCompletion {
                model_id: res.model_id,
                raw_text: res.unified.content,
                input_tokens: res.unified.usage.input_tokens,
                output_tokens: res.unified.usage.output_tokens,
            }),
            Err(HostedInternalTurnError::NotConfigured) => Err(ModerationDriverError::Unavailable(
                "Official hosted moderation inference pool is not configured".to_string(),
            )),
            Err(HostedInternalTurnError::BillingRejected(rej)) => {
                Err(ModerationDriverError::QuotaExceeded(format_billing_rejection(rej)))
            }
            Err(HostedInternalTurnError::Upstream { message, .. }) => {
                Err(ModerationDriverError::UpstreamFailed(message))
            }
        }
    }
}

/// Runs official single-kernel AI moderation with ordered failover strictly inside
/// `fabushi_subscription::moderation_models::designated_models_for_domain(domain)`.
pub async fn run_official_moderation_with_failover(
    state: &Arc<AppState>,
    billed_user_id: UserId,
    caller_kind: &'static str,
    mode: ModerationMode,
    submission: &ModerationSubmission,
    report_ctx: Option<&ModerationReportContext>,
    now_ms: i64,
) -> Result<ModerationRunOutput, ModerationEngineError> {
    // 1. Private self-only content bypasses AI review immediately (zero quota).
    if mode == ModerationMode::PublishReview && submission.visibility == ContentVisibility::Private
    {
        let driver = ServerOfficialModerationDriver::new(
            Arc::clone(state),
            billed_user_id,
            caller_kind,
        );
        let primary = designated_models_for_domain(submission.domain)[0];
        return run_domain_moderation(&driver, primary, mode, submission, report_ctx, now_ms).await;
    }

    // 2. Offline `:memory:` non-moderation unit/CRUD tests that neither enable
    // `require_live_moderation` nor configure a hosted upstream nor install a test hook
    // still run full deterministic Stage-1 preflight (blocking XSS/SSRF/BiDi/malware).
    // Production (`ServerConfig::from_env()` or any file-backed DB) ALWAYS has
    // `enforces_live_moderation() == true` and NEVER enters this branch.
    let allow_in_memory_stage1_only = mode == ModerationMode::PublishReview
        && !state.config.enforces_live_moderation()
        && !HostedRoutingPool::from_env().is_ready()
        && !has_test_moderation_override();
    if allow_in_memory_stage1_only {
        let stage1 = run_stage1_preflight(submission);
        let primary_model = designated_models_for_domain(submission.domain)[0];
        if !stage1.blockers.is_empty() {
            let violations = stage1
                .blockers
                .iter()
                .map(stage1_finding_to_violation)
                .collect();
            let remediation_hints = stage1
                .blockers
                .iter()
                .filter_map(|b| b.remediation_hint.clone())
                .collect();
            let verdict = ModerationVerdictDto {
                rubric_version: MODERATION_RUBRIC_VERSION.to_string(),
                domain: submission.domain,
                reviewer_name: submission.domain.reviewer_persona_zh().to_string(),
                model_id: primary_model.to_string(),
                content_sha256: stage1.content_sha256.clone(),
                outcome: ModerationOutcomeStatus::Rejected,
                overall_score: 0,
                confidence: 1.0,
                violations,
                dimension_scores: Vec::new(),
                summary_zh: "确定性安全预检发现阻断问题，未通过公开审核。".to_string(),
                summary_en: "Deterministic Stage-1 security preflight blocked public submission."
                    .to_string(),
                remediation_hints,
                reviewed_at_ms: now_ms,
            };
            return Ok(ModerationRunOutput {
                verdict,
                stage1,
                input_tokens: 0,
                output_tokens: 0,
                repaired_json: false,
            });
        }
        let verdict = ModerationVerdictDto {
            rubric_version: MODERATION_RUBRIC_VERSION.to_string(),
            domain: submission.domain,
            reviewer_name: submission.domain.reviewer_persona_zh().to_string(),
            model_id: primary_model.to_string(),
            content_sha256: stage1.content_sha256.clone(),
            outcome: ModerationOutcomeStatus::Approved,
            overall_score: 95,
            confidence: 0.95,
            violations: Vec::new(),
            dimension_scores: Vec::new(),
            summary_zh: "确定性安全预检通过，已自动上架公开区域。".to_string(),
            summary_en: "Deterministic Stage-1 preflight passed; automatically published."
                .to_string(),
            remediation_hints: Vec::new(),
            reviewed_at_ms: now_ms,
        };
        return Ok(ModerationRunOutput {
            verdict,
            stage1,
            input_tokens: 0,
            output_tokens: 0,
            repaired_json: false,
        });
    }

    // 3. Authoritative official-model AI moderation with failover inside the curated allowlist.
    let driver =
        ServerOfficialModerationDriver::new(Arc::clone(state), billed_user_id, caller_kind);
    let candidates = designated_models_for_domain(submission.domain);
    let mut last_err: Option<ModerationEngineError> = None;

    for &model_id in candidates {
        if validate_moderation_model_strict(model_id).is_err() {
            continue;
        }
        match run_domain_moderation(&driver, model_id, mode, submission, report_ctx, now_ms).await {
            Ok(out) => return Ok(out),
            Err(err @ ModerationEngineError::Driver(ModerationDriverError::QuotaExceeded(_))) => {
                // Quota/subscription exhaustion MUST NOT fail over to another model.
                return Err(err);
            }
            Err(
                err @ ModerationEngineError::Driver(
                    ModerationDriverError::Unavailable(_)
                        | ModerationDriverError::UpstreamFailed(_),
                ),
            ) => {
                tracing::warn!(
                    domain = %submission.domain,
                    model_id = %model_id,
                    mode = %mode,
                    error = %err,
                    "Official moderation model unavailable/failed; trying next allowlisted official model"
                );
                last_err = Some(err);
                continue;
            }
            Err(other) => return Err(other),
        }
    }

    Err(last_err.unwrap_or_else(|| {
        ModerationEngineError::Driver(ModerationDriverError::Unavailable(
            "No healthy official moderation model is currently available".to_string(),
        ))
    }))
}

/// Maps a [`ModerationEngineError`] to an explicit fail-closed HTTP response.
pub fn map_moderation_engine_error(err: ModerationEngineError) -> Response {
    match err {
        ModerationEngineError::Driver(ModerationDriverError::QuotaExceeded(msg)) => {
            let status = if msg.contains("allowance window") {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::PAYMENT_REQUIRED
            };
            (
                status,
                Json(json!({
                    "error": "official_subscription_quota_required",
                    "message": msg,
                    "message_zh": "公开审核或社区举报必须使用官方订阅额度或官方预付余额（禁止使用本地模型、免费模型或自定义 BYOK）。请开通 Fabushi Go 订阅或充值 Credits 后重试。",
                    "message_en": "Public moderation and community reporting require an active official Fabushi subscription or Credits balance (local, free, and BYOK models are not permitted).",
                })),
            )
                .into_response()
        }
        ModerationEngineError::Driver(
            ModerationDriverError::Unavailable(msg) | ModerationDriverError::UpstreamFailed(msg),
        ) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "moderation_service_unavailable",
                "message": msg,
                "message_zh": "官方 AI 审核服务暂时不可用，为保障社区安全本次公开操作已拒绝（fail-closed），请稍后重试或先设为「仅自己可见」。",
                "message_en": "Official AI moderation service is temporarily unavailable. Operation failed closed for safety; retry shortly or publish privately.",
            })),
        )
            .into_response(),
        ModerationEngineError::NonOfficialModelRejected { model_id, reason } => err_resp(
            StatusCode::FORBIDDEN,
            "non_official_moderation_model",
            &format!("Model `{model_id}` rejected: {reason}"),
        ),
        ModerationEngineError::MissingReportContext => err_resp(
            StatusCode::BAD_REQUEST,
            "missing_report_context",
            "Report investigation requires report context",
        ),
        ModerationEngineError::InvalidVerdictJson(msg) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "error": "moderation_verdict_invalid",
                "message": format!("Official AI reviewer produced an invalid structured verdict (fail-closed): {msg}"),
            })),
        )
            .into_response(),
    }
}

/// Outcome of the unified public publish / visibility-upgrade gate [`moderate_public_content`].
#[derive(Debug, Clone)]
pub enum ModeratePublicOutcome {
    /// Content is private (`only me`), exempted with zero AI calls and zero quota cost.
    PrivateExempt(ModerationVerdictDto),
    /// Public content passed official domain AI moderation and may auto-publish immediately.
    Approved {
        verdict: ModerationVerdictDto,
        audit_id: String,
    },
}

impl ModeratePublicOutcome {
    pub fn verdict(&self) -> &ModerationVerdictDto {
        match self {
            Self::PrivateExempt(v) => v,
            Self::Approved { verdict, .. } => verdict,
        }
    }

    pub fn summary_text(&self) -> String {
        let v = self.verdict();
        if v.summary_zh.trim().is_empty() {
            v.summary_en.clone()
        } else {
            v.summary_zh.clone()
        }
    }
}

/// Unified pre-publish / visibility-upgrade AI moderation gate for ALL 10 content domains.
///
/// - `ContentVisibility::Private` -> immediate `PrivateExempt` (0 AI calls, 0 quota).
/// - `ContentVisibility::Public` -> runs specialized official AI reviewer billed to `author_user_id`:
///   - `Approved` -> records audit and returns `Ok(ModeratePublicOutcome::Approved { .. })` for instant live publish.
///   - `Rejected` -> records audit, sends `@FabushiReviewBot` DM to author, returns HTTP 422 structured verdict.
///   - Quota/Service errors -> fails closed with HTTP 402/429/503.
pub async fn moderate_public_content(
    state: &Arc<AppState>,
    author_user_id: UserId,
    submission: &ModerationSubmission,
) -> Result<ModeratePublicOutcome, Response> {
    let now_ms = Utc::now().timestamp_millis();
    let run = run_official_moderation_with_failover(
        state,
        author_user_id,
        "moderation_publish",
        ModerationMode::PublishReview,
        submission,
        None,
        now_ms,
    )
    .await
    .map_err(map_moderation_engine_error)?;

    if run.verdict.outcome == ModerationOutcomeStatus::PrivateExempt {
        return Ok(ModeratePublicOutcome::PrivateExempt(run.verdict));
    }

    let audit_id = state
        .db
        .insert_content_moderation_audit(&NewContentModerationAudit {
            domain: submission.domain,
            target_id: &submission.target_id,
            mode: ModerationMode::PublishReview.as_str(),
            actor_user_id: author_user_id.0 as i64,
            billed_user_id: author_user_id.0 as i64,
            visibility: submission.visibility,
            verdict: &run.verdict,
            input_tokens: run.input_tokens,
            output_tokens: run.output_tokens,
            created_at_ms: now_ms,
        })
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "Failed persisting publish moderation audit");
            format!("maud_ephemeral_{}", Uuid::new_v4().simple())
        });

    if run.verdict.outcome == ModerationOutcomeStatus::Approved {
        return Ok(ModeratePublicOutcome::Approved {
            verdict: run.verdict,
            audit_id,
        });
    }

    // Rejected -> deliver actionable @FabushiReviewBot DM to author and fail closed with 422.
    let notif = build_publish_rejected_notification(&submission.title, &run.verdict);
    let _ = deliver_moderation_notification(state, author_user_id, &notif, None).await;

    let msg = if run.verdict.summary_zh.trim().is_empty() {
        run.verdict.summary_en.clone()
    } else {
        run.verdict.summary_zh.clone()
    };
    Err((
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "error": "moderation_rejected",
            "message": msg,
            "audit_id": audit_id,
            "summary_zh": run.verdict.summary_zh,
            "summary_en": run.verdict.summary_en,
            "remediation_hints": run.verdict.remediation_hints,
            "verdict": run.verdict,
        })),
    )
        .into_response())
}

/// Ensures `@FabushiReviewBot` (`b:777030`) exists in `community_actors` so community inbox
/// notifications can reference it cleanly via foreign key.
fn ensure_moderation_bot_community_actor(state: &AppState, now_ms: i64) -> String {
    let actor_id = format!("b:{FABUSHI_MODERATION_BOT_USER_ID}");
    let _ = state.db.pool().with_writer(|conn| {
        conn.execute(
            "INSERT INTO community_actors (
                actor_id, linked_user_id, owner_user_id, actor_kind, handle, display_name,
                bio, avatar_shape, avatar_color, verified_tier, bot_badge, created_at_ms, updated_at_ms
             ) VALUES (
                ?1, ?2, 0, 'bot', ?3, ?4,
                'Official Fabushi AI Content Reviewer', 'shield', 'indigo', 'official_bot', 'AI Reviewer', ?5, ?5
             ) ON CONFLICT(actor_id) DO NOTHING",
            params![
                actor_id,
                FABUSHI_MODERATION_BOT_USER_ID,
                FABUSHI_MODERATION_BOT_USERNAME,
                FABUSHI_MODERATION_BOT_DISPLAY_NAME,
                now_ms,
            ],
        )
        .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
        Ok(())
    });
    actor_id
}

/// Delivers a moderation result message to `recipient_uid` via BOTH:
/// 1. Direct 1:1 IM chat message from official `@FabushiReviewBot` (`UserId(777_030)`),
///    persisted to SQLite `messages` and pushed in real time over WebSocket PTS.
/// 2. Community Notification Inbox (`community_notifications`, `kind = 'mod_action'`) when
///    the user has a community actor identity.
pub async fn deliver_moderation_notification(
    state: &AppState,
    recipient_uid: UserId,
    notif: &ModerationNotificationMessage,
    target_post_id: Option<&str>,
) -> bool {
    if recipient_uid.0 == 0 {
        return false;
    }
    let bot_uid = crate::server::ensure_moderation_reviewer_bot(&state.db);
    let mut delivered = false;

    if let Ok((chat_id, _created)) = state
        .db
        .ensure_companion_bot_chat_record(recipient_uid, bot_uid)
    {
        let bot_id_hint = bot_uid.0.to_string();
        if crate::routes::hermes::deliver_hermes_proactive_message(
            state,
            chat_id,
            Some(&bot_id_hint),
            &notif.combined_dm_text,
            None,
        )
        .await
        .is_some()
        {
            delivered = true;
        }
    }

    // Best-effort mirror into Community Notifications inbox when recipient actor exists.
    let now_ms = Utc::now().timestamp_millis();
    let bot_actor_id = ensure_moderation_bot_community_actor(state, now_ms);
    let preview: String = format!("{} — {}", notif.title_zh, notif.body_zh)
        .chars()
        .take(280)
        .collect();
    let _ = state.db.pool().with_writer(|conn| {
        let recip_actor: Option<String> = conn
            .query_row(
                "SELECT actor_id FROM community_actors
                 WHERE linked_user_id = ?1 AND actor_kind = 'human'
                 LIMIT 1",
                params![recipient_uid.0 as i64],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
        if let Some(recip_aid) = recip_actor {
            let _ = insert_notification_conn(
                conn,
                &recip_aid,
                &bot_actor_id,
                CommunityNotificationKind::ModAction,
                target_post_id,
                None,
                &preview,
                now_ms,
            );
        }
        Ok(())
    });

    delivered
}

fn map_report_guard_err(err: ReportGuardError) -> Response {
    match err {
        ReportGuardError::SelfReportForbidden => err_resp(
            StatusCode::FORBIDDEN,
            "self_report_forbidden",
            &err.to_string(),
        ),
        ReportGuardError::PrivateContentNotReportable => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Target public content not found",
        ),
        ReportGuardError::AlreadyTakenDown => err_resp(
            StatusCode::CONFLICT,
            "already_taken_down",
            &err.to_string(),
        ),
        ReportGuardError::DuplicateReport { .. } => err_resp(
            StatusCode::CONFLICT,
            "duplicate_report",
            &err.to_string(),
        ),
        ReportGuardError::CooldownActive { retry_after_secs } => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "error": "report_cooldown_active",
                "message": err.to_string(),
                "retry_after_secs": retry_after_secs,
            })),
        )
            .into_response(),
        ReportGuardError::DailyLimitExceeded { limit } => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "error": "report_daily_limit_exceeded",
                "message": err.to_string(),
                "daily_limit": limit,
            })),
        )
            .into_response(),
        ReportGuardError::ReasonDetailTooLong { .. }
        | ReportGuardError::TooManyEvidenceUrls { .. }
        | ReportGuardError::UnsafeEvidenceUrl { .. } => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_report", &err.to_string())
        }
    }
}

/// Core unified community reporting executor shared by:
/// - `POST /api/v1/fabushi/moderation/report`
/// - `POST /api/v1/fabushi/apps/{app_id}/report`
/// - `POST /api/v1/community/signals` (`EngagementSignalKind::Report`)
///
/// Charges the REPORTER's official subscription/credit quota for an independent domain-specialized
/// AI review, atomically takes down confirmed violations, and delivers `@FabushiReviewBot` DMs.
pub async fn execute_content_report(
    state: &Arc<AppState>,
    reporter_user_id: UserId,
    req: &SubmitContentReportRequest,
) -> Result<SubmitContentReportResponse, Response> {
    let tid = req.target_id.trim();
    if tid.is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_target_id",
            "target_id cannot be empty",
        ));
    }

    let target = state
        .db
        .load_domain_moderation_target(req.domain, tid)
        .map_err(crate::routes::map_telegram_err)?
        .ok_or_else(|| {
            err_resp(
                StatusCode::NOT_FOUND,
                "not_found",
                &format!("Target {}:{} not found", req.domain.as_str(), tid),
            )
        })?;

    let now_ms = Utc::now().timestamp_millis();
    let rate = state
        .db
        .check_reporter_rate_and_dedup(
            target.domain,
            &target.canonical_target_id,
            &target.content_sha256,
            reporter_user_id.0 as i64,
            now_ms,
        )
        .map_err(crate::routes::map_telegram_err)?;

    check_report_eligibility(&ReportEligibilityInput {
        domain: target.domain,
        target_id: target.canonical_target_id.clone(),
        target_visibility: target.visibility,
        target_already_taken_down: target.already_taken_down,
        author_user_id: target.author_user_id,
        reporter_user_id: reporter_user_id.0 as i64,
        content_sha256: target.content_sha256.clone(),
        reason_detail: req.reason_detail.clone(),
        evidence_urls: req.evidence_urls.clone(),
        duplicate_report_exists: rate.duplicate_report_exists,
        seconds_since_last_report: rate.seconds_since_last_report,
        reports_in_last_24h: rate.reports_in_last_24h,
        cooldown_secs: DEFAULT_REPORT_COOLDOWN_SECS,
        daily_limit: DEFAULT_REPORT_DAILY_LIMIT,
    })
    .map_err(map_report_guard_err)?;

    let report_id = format!("rep_{}", Uuid::new_v4().simple());
    let report_ctx = ModerationReportContext {
        report_id: report_id.clone(),
        reporter_user_id: reporter_user_id.0 as i64,
        reason_category: req.reason_category,
        reason_detail: req.reason_detail.trim().to_string(),
        evidence_urls: req.evidence_urls.clone(),
    };

    // Execute domain-specialized AI investigation billed strictly to REPORTER's official quota.
    let run = run_official_moderation_with_failover(
        state,
        reporter_user_id,
        "moderation_report",
        ModerationMode::ReportInvestigation,
        &target.submission,
        Some(&report_ctx),
        now_ms,
    )
    .await
    .map_err(map_moderation_engine_error)?;

    let resolved_ms = Utc::now().timestamp_millis();
    let audit_id = state
        .db
        .insert_content_moderation_audit(&NewContentModerationAudit {
            domain: target.domain,
            target_id: &target.canonical_target_id,
            mode: ModerationMode::ReportInvestigation.as_str(),
            actor_user_id: reporter_user_id.0 as i64,
            billed_user_id: reporter_user_id.0 as i64,
            visibility: target.visibility,
            verdict: &run.verdict,
            input_tokens: run.input_tokens,
            output_tokens: run.output_tokens,
            created_at_ms: resolved_ms,
        })
        .ok();

    let is_takedown = run.verdict.outcome == ModerationOutcomeStatus::TakenDown;
    let mut takedown_applied = false;
    let mut notification_sent = false;
    let post_id_hint = (target.domain == ModerationContentDomain::CommunityPost)
        .then_some(target.canonical_target_id.as_str());

    if is_takedown {
        let td = state
            .db
            .apply_domain_takedown(
                target.domain,
                &target.canonical_target_id,
                &report_id,
                &run.verdict,
                resolved_ms,
            )
            .map_err(crate::routes::map_telegram_err)?;
        takedown_applied = td.applied;

        if takedown_applied {
            // Propagate takedown to ATProto/Ozone, search index, and live WebSocket clients.
            if let Some(ck) = td.creation_kind.or(target.creation_kind) {
                on_creation_unpublished_or_deleted(state, &td.canonical_target_id).await;
                state.gateway_hub.broadcast_to_all(WsServerFrame::Update(
                    UpdateEvent::PublicCatalogChanged {
                        creation_id: td.canonical_target_id.clone(),
                        kind: ck,
                        action: "removed".to_string(),
                    },
                ));
            }
            if target.domain == ModerationContentDomain::CommunityPost {
                delete_post_in_search(state, &td.canonical_target_id);
                broadcast_community_event(
                    state,
                    "post_taken_down",
                    td.community_id.clone(),
                    Some(td.canonical_target_id.clone()),
                    None,
                    None,
                    &json!({
                        "report_id": report_id,
                        "model_id": run.verdict.model_id,
                        "reason": run.verdict.summary_zh,
                    }),
                );
            }
        }

        let reporter_msg = build_report_takedown_reporter_notification(
            &report_id,
            &target.title,
            &run.verdict,
        );
        if deliver_moderation_notification(state, reporter_user_id, &reporter_msg, post_id_hint)
            .await
        {
            notification_sent = true;
        }
        if let Some(author_uid) = td.author_user_id.or(target.author_user_id) {
            let author_msg = build_report_takedown_author_notification(
                &report_id,
                &target.title,
                &run.verdict,
            );
            let _ = deliver_moderation_notification(
                state,
                UserId(author_uid as u64),
                &author_msg,
                post_id_hint,
            )
            .await;
        }
    } else {
        // No violation confirmed: keep content live and notify REPORTER ONLY with AI reasoning.
        let reporter_msg = build_report_dismissed_reporter_notification(
            &report_id,
            &target.title,
            &run.verdict,
        );
        notification_sent =
            deliver_moderation_notification(state, reporter_user_id, &reporter_msg, post_id_hint)
                .await;
    }

    let _ = state.db.insert_content_report(&NewContentReportRecord {
        report_id: &report_id,
        domain: target.domain,
        target_id: &target.canonical_target_id,
        target_title: Some(&target.title),
        reporter_user_id: reporter_user_id.0 as i64,
        author_user_id: target.author_user_id,
        reason_category: req.reason_category,
        reason_detail: req.reason_detail.trim(),
        evidence_urls: &req.evidence_urls,
        content_sha256: &target.content_sha256,
        status: run.verdict.outcome,
        takedown_applied,
        billed_model_id: &run.verdict.model_id,
        verdict: &run.verdict,
        audit_id: audit_id.as_deref(),
        created_at_ms: now_ms,
        resolved_at_ms: resolved_ms,
    });

    let (message_zh, message_en) = if takedown_applied {
        (
            format!(
                "官方 AI 审核员（{}）复核确认存在违规，已自动下架该内容并通过 @{} 通知您与作者。",
                run.verdict.model_id, FABUSHI_MODERATION_BOT_USERNAME
            ),
            format!(
                "Official AI reviewer ({}) confirmed a policy violation; content was automatically taken down and both parties were notified via @{}.",
                run.verdict.model_id, FABUSHI_MODERATION_BOT_USERNAME
            ),
        )
    } else {
        (
            format!(
                "官方 AI 审核员（{}）复核后未发现明确违规，该内容维持公开；详细审核说明已通过 @{} 发送给您。",
                run.verdict.model_id, FABUSHI_MODERATION_BOT_USERNAME
            ),
            format!(
                "Official AI reviewer ({}) found no policy violation; the content remains public and a detailed explanation was delivered to you via @{}.",
                run.verdict.model_id, FABUSHI_MODERATION_BOT_USERNAME
            ),
        )
    };

    Ok(SubmitContentReportResponse {
        report_id,
        status: run.verdict.outcome,
        takedown_applied,
        billed_model_id: run.verdict.model_id.clone(),
        verdict: run.verdict,
        billed_to_reporter: true,
        notification_sent,
        message_zh,
        message_en,
    })
}

// ============================================================================
// Canonical HTTP Handlers (`/api/v1/fabushi/moderation/*` & visibility PATCH)
// ============================================================================

/// `POST /api/v1/fabushi/moderation/report`
async fn moderation_report_submit(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<SubmitContentReportRequest>,
) -> Response {
    match execute_content_report(&state, auth.user_id, &req).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(resp) => resp,
    }
}

/// `GET /api/v1/fabushi/moderation/models`
async fn moderation_models_list() -> Response {
    Json(build_official_moderation_models_response()).into_response()
}

/// `GET /api/v1/fabushi/moderation/reports/mine`
async fn moderation_reports_mine(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(query): Query<ModerationListQuery>,
) -> Response {
    let limit = query.limit.unwrap_or(DEFAULT_MODERATION_LIST_LIMIT);
    match state
        .db
        .list_my_content_reports(auth.user_id.0 as i64, limit)
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => crate::routes::map_telegram_err(err),
    }
}

/// `GET /api/v1/fabushi/moderation/audits/mine`
async fn moderation_audits_mine(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(query): Query<ModerationListQuery>,
) -> Response {
    let limit = query.limit.unwrap_or(DEFAULT_MODERATION_LIST_LIMIT);
    match state
        .db
        .list_my_content_moderation_audits(auth.user_id.0 as i64, limit)
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => crate::routes::map_telegram_err(err),
    }
}

async fn handle_visibility_patch(
    state: Arc<AppState>,
    caller_uid: UserId,
    domain: ModerationContentDomain,
    target_id: String,
    req: UpdateContentVisibilityRequest,
) -> Response {
    let tid = target_id.trim();
    if tid.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "invalid_id", "Target id cannot be empty");
    }
    let Some(target) = state
        .db
        .load_domain_moderation_target(domain, tid)
        .ok()
        .flatten()
    else {
        return err_resp(StatusCode::NOT_FOUND, "not_found", "Content item not found");
    };
    if target.author_user_id != Some(caller_uid.0 as i64)
        && !crate::routes::hermes::caller_is_admin(&state, caller_uid)
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Only the content owner can change visibility",
        );
    }

    let now_ms = Utc::now().timestamp_millis();
    let owner_uid = target.author_user_id.unwrap_or(caller_uid.0 as i64);

    if req.visibility == ContentVisibility::Private {
        let updated = match domain {
            ModerationContentDomain::Moment => state.db.update_moment_visibility(
                &target.canonical_target_id,
                owner_uid,
                ContentVisibility::Private,
                None,
                now_ms,
            ),
            ModerationContentDomain::Product => state.db.update_shop_goods_visibility(
                &target.canonical_target_id,
                owner_uid,
                ContentVisibility::Private,
                None,
                now_ms,
            ),
            ModerationContentDomain::CodeScene => state.db.update_code_scene_visibility(
                &target.canonical_target_id,
                owner_uid,
                ContentVisibility::Private,
                None,
                now_ms,
            ),
            _ => Ok(false),
        };
        return match updated {
            Ok(true) => Json(UpdateContentVisibilityResponse {
                domain,
                target_id: target.canonical_target_id,
                visibility: ContentVisibility::Private,
                moderation_triggered: false,
                verdict: None,
                message_zh: "已设为仅自己可见，已从公开领域隐藏（无需审核）。".to_string(),
                message_en: "Switched to Private (Only Me); hidden from public feeds without moderation.".to_string(),
            })
            .into_response(),
            Ok(false) => err_resp(StatusCode::NOT_FOUND, "not_found", "Content item not found"),
            Err(err) => crate::routes::map_telegram_err(err),
        };
    }

    // Switching to Public MUST pass official AI moderation billed to the owner.
    let mut sub = target.submission.clone();
    sub.visibility = ContentVisibility::Public;
    let outcome = match moderate_public_content(&state, caller_uid, &sub).await {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let verdict = outcome.verdict().clone();
    let updated = match domain {
        ModerationContentDomain::Moment => state.db.update_moment_visibility(
            &target.canonical_target_id,
            owner_uid,
            ContentVisibility::Public,
            Some(&verdict),
            now_ms,
        ),
        ModerationContentDomain::Product => state.db.update_shop_goods_visibility(
            &target.canonical_target_id,
            owner_uid,
            ContentVisibility::Public,
            Some(&verdict),
            now_ms,
        ),
        ModerationContentDomain::CodeScene => state.db.update_code_scene_visibility(
            &target.canonical_target_id,
            owner_uid,
            ContentVisibility::Public,
            Some(&verdict),
            now_ms,
        ),
        _ => Ok(false),
    };
    match updated {
        Ok(true) => Json(UpdateContentVisibilityResponse {
            domain,
            target_id: target.canonical_target_id,
            visibility: ContentVisibility::Public,
            moderation_triggered: true,
            verdict: Some(verdict),
            message_zh: "官方 AI 审核通过，已公开上架展示。".to_string(),
            message_en: "Official AI moderation approved; content is now publicly visible."
                .to_string(),
        })
        .into_response(),
        Ok(false) => err_resp(StatusCode::NOT_FOUND, "not_found", "Content item not found"),
        Err(err) => crate::routes::map_telegram_err(err),
    }
}

/// `PATCH /api/v1/fabushi/moments/{id}/visibility`
async fn moments_visibility_patch(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateContentVisibilityRequest>,
) -> Response {
    handle_visibility_patch(state, auth.user_id, ModerationContentDomain::Moment, id, req).await
}

/// `PATCH /api/v1/fabushi/shop/goods/{id}/visibility`
async fn shop_goods_visibility_patch(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateContentVisibilityRequest>,
) -> Response {
    handle_visibility_patch(state, auth.user_id, ModerationContentDomain::Product, id, req).await
}

/// `PATCH /api/v1/fabushi/scenes/{id}/visibility`
async fn scenes_visibility_patch(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateContentVisibilityRequest>,
) -> Response {
    handle_visibility_patch(state, auth.user_id, ModerationContentDomain::CodeScene, id, req).await
}
