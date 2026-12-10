#![forbid(unsafe_code)]

//! In-chat MiniApp / Hosted-Website Official AI Review & Auto-Publish Authorization Card.
//!
//! Strictly local to the Desktop client (`MessageContent::LocalBotAssistCard` ->
//! `BotAssistCard::MiniAppReviewAuth`). Never synced to MTProto/cloud and never forgeable
//! by LLM tool parameters: user consent clicks dispatch directly through GPUI handlers to
//! `AppShell`, recording single-use value-bound `ApproveOnce` consent in `ApprovalLedger`.

use bot_browser::AssistCardStatus;
use fabushi_harness::apps::{
    AppDistributionKind as HarnessDistributionKind, ReviewDecision, ReviewProgressEvent,
    SubmissionDraft, SubmissionStatus, format_review_error_message_friendly,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_agent::hermes::ReviewQuotaProviderInfo;
use gpui_telegram_proto::miniapp_submission_contracts::SubmitStoreAppResponse;
use serde::{Deserialize, Serialize};

use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use crate::views::stage::cards::bot_assist_card::BotAssistCardAction;
use crate::views::stage::cards_interactive::InteractiveCardAction;

/// High-level lifecycle phase of [`MiniAppReviewAuthCard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppReviewCardPhase {
    /// Third-party Web App requires cryptographic domain ownership proof before store submission.
    PendingDomainVerification,
    /// Stage-1 preflight passed; awaiting explicit 1-click user consent for official AI review.
    AwaitingConsent,
    /// User authorized; official subscription model AI review and auto-publish upload is running live.
    #[serde(alias = "pending_human_review")]
    Reviewing,
    /// Saved as private (`仅自己可见 · 免审核`) with zero AI moderation quota spent.
    PrivatePublished,
    /// Approved by Fabushi official subscription AI reviewer and automatically live in App Store.
    Published,
    /// Preflight blocked or official AI reviewer requested changes with actionable remediation hints.
    NeedsFixes,
    /// Missing subscription quota, network error, or upload failure (retryable).
    Failed,
    /// User declined consent cleanly (0 AI tokens spent).
    Cancelled,
}

/// Distribution track displayed on [`MiniAppReviewAuthCard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniAppCardDistKind {
    HostedUrl,
    FappBundle,
}

/// Plain-language blocking issue / remediation hint shown on [`MiniAppReviewCardPhase::NeedsFixes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniAppReviewCardIssue {
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_hint: Option<String>,
}

/// Strictly-local chat timeline card driving the complete MiniApp / Website domain verification,
/// official subscription AI review, and instant Fabushi Store auto-publishing workflow inline inside chat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MiniAppReviewAuthCard {
    pub card_id: String,
    pub draft_id: String,
    pub app_id: String,
    pub slug: String,
    pub app_name: String,
    pub version: String,
    pub description: String,
    pub dist_kind: MiniAppCardDistKind,
    pub target_display: String,
    pub content_sha256_short: String,
    pub preflight_passed: bool,
    pub preflight_warning_count: usize,
    pub provider_name: String,
    pub model_id: String,
    pub provider_ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_message: Option<String>,
    pub estimated_input_tokens: u32,
    pub estimated_output_tokens: u32,
    pub auto_publish: bool,
    pub phase: MiniAppReviewCardPhase,
    pub live_step_label: String,
    pub dimensions_completed: u8,
    pub is_publishing_step: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overall_score: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<MiniAppReviewCardIssue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default)]
    pub approved_awaiting_upload: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deep_link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_challenge_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_normalized_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_verification_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_well_known_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_dns_txt_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_html_meta_tag: Option<String>,
    #[serde(default)]
    pub domain_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_verify_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_verify_error: Option<String>,
    #[serde(default)]
    pub is_verifying_domain: bool,
    pub created_at_ms: i64,
}

impl MiniAppReviewAuthCard {
    /// Deterministic local card identifier for `draft_id` so every lifecycle update mutates
    /// one single inline chat card in-place.
    pub fn card_id_for_draft(draft_id: &str) -> String {
        format!("miniapp_review_{}", draft_id.trim())
    }

    /// Constructs an inline chat authorization card from a prepared [`SubmissionDraft`] and the
    /// user's resolved local [`ReviewQuotaProviderInfo`].
    pub fn from_draft_for_consent(
        draft: &SubmissionDraft,
        provider: &ReviewQuotaProviderInfo,
        auto_publish: bool,
    ) -> Self {
        let dist_kind = match draft.distribution_kind {
            HarnessDistributionKind::HostedUrl => MiniAppCardDistKind::HostedUrl,
            HarnessDistributionKind::FappBundle => MiniAppCardDistKind::FappBundle,
        };
        let target_display = match draft.distribution_kind {
            HarnessDistributionKind::HostedUrl => draft
                .manifest
                .hosted_web
                .as_ref()
                .map(|hw| hw.launch_url.clone())
                .unwrap_or_else(|| draft.app_id.clone()),
            HarnessDistributionKind::FappBundle => {
                if !draft.slug.trim().is_empty() {
                    format!("{}.fapp · v{}", draft.slug.trim(), draft.manifest.version)
                } else {
                    format!("{} · v{}", draft.app_id, draft.manifest.version)
                }
            }
        };
        let sha_short: String = draft.content_sha256.chars().take(12).collect();
        let initial_phase = if !draft.preflight_report.passed {
            MiniAppReviewCardPhase::NeedsFixes
        } else {
            MiniAppReviewCardPhase::AwaitingConsent
        };
        let mut card = Self {
            card_id: Self::card_id_for_draft(&draft.draft_id),
            draft_id: draft.draft_id.clone(),
            app_id: draft.app_id.clone(),
            slug: draft.slug.clone(),
            app_name: if draft.manifest.name.trim().is_empty() {
                draft.slug.clone()
            } else {
                draft.manifest.name.clone()
            },
            version: draft.manifest.version.clone(),
            description: draft.manifest.description.trim().to_string(),
            dist_kind,
            target_display,
            content_sha256_short: sha_short,
            preflight_passed: draft.preflight_report.passed,
            preflight_warning_count: draft.preflight_report.warnings.len(),
            provider_name: provider.provider_name.clone(),
            model_id: provider.model_id.clone(),
            provider_ready: provider.ready,
            provider_message: provider.message.clone(),
            estimated_input_tokens: draft.preflight_report.estimated_input_tokens,
            estimated_output_tokens: draft.preflight_report.estimated_output_tokens,
            auto_publish,
            phase: initial_phase,
            live_step_label: String::new(),
            dimensions_completed: 0,
            is_publishing_step: false,
            overall_score: None,
            review_summary: None,
            issues: Vec::new(),
            error_message: None,
            approved_awaiting_upload: false,
            store_status: None,
            deep_link: None,
            domain_challenge_id: None,
            domain_normalized_host: draft.manifest.hosted_web.as_ref().and_then(|hw| {
                crate::views::content_hub::app_store_view::extract_web_url_host(
                    &hw.canonical_origin,
                )
            }),
            domain_verification_token: None,
            domain_well_known_url: None,
            domain_dns_txt_host: None,
            domain_html_meta_tag: None,
            domain_verified: dist_kind == MiniAppCardDistKind::FappBundle,
            domain_verify_method: None,
            domain_verify_error: None,
            is_verifying_domain: false,
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        card.sync_issues_from_draft(draft);
        card
    }

    /// Attaches a server-issued domain-ownership verification challenge and transitions the card
    /// into [`MiniAppReviewCardPhase::PendingDomainVerification`].
    pub fn apply_domain_challenge(
        &mut self,
        chg: &gpui_telegram_proto::miniapp_submission_contracts::DomainChallengeDto,
    ) {
        self.phase = MiniAppReviewCardPhase::PendingDomainVerification;
        self.domain_challenge_id = Some(chg.challenge_id.clone());
        self.domain_normalized_host = Some(chg.normalized_host.clone());
        self.domain_verification_token = Some(chg.token.clone());
        self.domain_well_known_url = Some(chg.instructions.well_known_txt_url.clone());
        self.domain_dns_txt_host = Some(chg.instructions.dns_txt_host.clone());
        self.domain_html_meta_tag = Some(chg.instructions.html_meta_tag.clone());
        self.domain_verified = false;
        self.domain_verify_error = None;
        self.is_verifying_domain = false;
    }

    /// Maps card phase onto canonical [`AssistCardStatus`] for stage metadata & lifecycle helpers.
    pub fn status(&self) -> AssistCardStatus {
        match self.phase {
            MiniAppReviewCardPhase::PendingDomainVerification
            | MiniAppReviewCardPhase::AwaitingConsent
            | MiniAppReviewCardPhase::Reviewing => AssistCardStatus::AwaitingUser,
            MiniAppReviewCardPhase::PrivatePublished | MiniAppReviewCardPhase::Published => {
                AssistCardStatus::Completed
            }
            MiniAppReviewCardPhase::Cancelled => AssistCardStatus::Cancelled,
            MiniAppReviewCardPhase::NeedsFixes | MiniAppReviewCardPhase::Failed => {
                AssistCardStatus::Denied
            }
        }
    }

    /// Refreshes provider readiness info on an existing card (e.g. when retrying after Settings).
    pub fn update_provider(&mut self, provider: &ReviewQuotaProviderInfo) {
        self.provider_name = provider.provider_name.clone();
        self.model_id = provider.model_id.clone();
        self.provider_ready = provider.ready;
        self.provider_message = provider.message.clone();
    }

    /// Transitions card immediately into active `Reviewing` state on user 1-click authorization.
    pub fn mark_review_authorized(&mut self, is_zh: bool) {
        self.phase = MiniAppReviewCardPhase::Reviewing;
        self.dimensions_completed = 0;
        self.is_publishing_step = false;
        self.error_message = None;
        self.issues.clear();
        self.live_step_label = if is_zh {
            "已授权，AI 辅助安全评估正在独立隔离执行…".to_string()
        } else {
            "Authorized — starting isolated advisory AI screening…".to_string()
        };
    }

    /// Transitions card cleanly into `Cancelled` state (0 AI tokens consumed).
    pub fn mark_cancelled(&mut self, is_zh: bool) {
        self.phase = MiniAppReviewCardPhase::Cancelled;
        self.is_publishing_step = false;
        self.error_message = None;
        self.live_step_label = if is_zh {
            "已取消本次评估，未消耗任何 AI 额度".to_string()
        } else {
            "Screening cancelled — zero AI tokens spent".to_string()
        };
    }

    /// Applies one live [`ReviewProgressEvent`] streamed from `DesktopMiniAppStudioBridge`.
    pub fn apply_progress(&mut self, event: &ReviewProgressEvent, is_zh: bool) {
        match event {
            ReviewProgressEvent::Stage1Completed {
                passed,
                blocker_count,
                warning_count,
            } => {
                self.preflight_passed = *passed;
                self.preflight_warning_count = *warning_count;
                if !*passed {
                    self.phase = MiniAppReviewCardPhase::NeedsFixes;
                    self.live_step_label = if is_zh {
                        format!("安全预检发现 {blocker_count} 项阻断问题")
                    } else {
                        format!("Security preflight found {blocker_count} blocker(s)")
                    };
                }
            }
            ReviewProgressEvent::AwaitingUserConsent {
                estimated_input_tokens,
                estimated_output_tokens,
                ..
            } => {
                self.estimated_input_tokens = *estimated_input_tokens;
                self.estimated_output_tokens = *estimated_output_tokens;
                if !matches!(
                    self.phase,
                    MiniAppReviewCardPhase::Reviewing | MiniAppReviewCardPhase::Published
                ) {
                    self.phase = MiniAppReviewCardPhase::AwaitingConsent;
                }
            }
            ReviewProgressEvent::AiReviewStarted { .. } => {
                self.phase = MiniAppReviewCardPhase::Reviewing;
                self.dimensions_completed = 0;
                self.is_publishing_step = false;
                self.error_message = None;
                self.live_step_label = if is_zh {
                    "官方 AI 审核官正在独立隔离审查…".to_string()
                } else {
                    "Official AI Reviewer is auditing in an isolated context…".to_string()
                };
            }
            ReviewProgressEvent::RepairRetryStarted { attempt, .. } => {
                self.phase = MiniAppReviewCardPhase::Reviewing;
                self.live_step_label = if is_zh {
                    format!("正在校验审核评分格式（第 {attempt} 次修正）…")
                } else {
                    format!("Validating review scorecard format (attempt {attempt})…")
                };
            }
            ReviewProgressEvent::DimensionEvaluated { .. } => {
                self.phase = MiniAppReviewCardPhase::Reviewing;
                self.dimensions_completed = self.dimensions_completed.saturating_add(1).min(6);
                self.live_step_label = if is_zh {
                    format!("已完成 {}/6 项安全与质量评估…", self.dimensions_completed)
                } else {
                    format!(
                        "Evaluated {}/6 safety & quality checks…",
                        self.dimensions_completed
                    )
                };
            }
            ReviewProgressEvent::VerdictEnforced {
                decision,
                overall_score,
                blocking_issues,
            } => {
                self.overall_score = Some(*overall_score);
                self.dimensions_completed = 6;
                match decision {
                    ReviewDecision::Approve => {
                        self.phase = MiniAppReviewCardPhase::Reviewing;
                        self.live_step_label = if is_zh {
                            format!("审核通过（{overall_score}/100），正在签发审核证明…")
                        } else {
                            format!("Approved ({overall_score}/100) — signing attestation…")
                        };
                    }
                    ReviewDecision::ChangesRequested | ReviewDecision::Reject => {
                        self.phase = MiniAppReviewCardPhase::NeedsFixes;
                        self.is_publishing_step = false;
                        self.live_step_label = if is_zh {
                            format!(
                                "审核未通过（{overall_score}/100，{} 项待修复）",
                                (*blocking_issues).max(1)
                            )
                        } else {
                            format!(
                                "Changes needed ({overall_score}/100, {} issue(s))",
                                (*blocking_issues).max(1)
                            )
                        };
                    }
                }
            }
            ReviewProgressEvent::AttestationSigned { .. } => {
                if self.phase == MiniAppReviewCardPhase::Reviewing {
                    self.approved_awaiting_upload = true;
                    self.live_step_label = if is_zh {
                        "评估证明已签发，正在提交至 Fabushi 官方订阅模型 AI 审核并自动上架…"
                            .to_string()
                    } else {
                        "Attestation signed — submitting for Official AI Review & auto-publish…"
                            .to_string()
                    };
                }
            }
            ReviewProgressEvent::PublishingStarted { .. } => {
                self.phase = MiniAppReviewCardPhase::Reviewing;
                self.is_publishing_step = true;
                self.approved_awaiting_upload = true;
                self.error_message = None;
                self.live_step_label = if is_zh {
                    "正在执行 Fabushi 官方订阅模型 AI 审核并自动上架…".to_string()
                } else {
                    "Running Fabushi Official Subscription AI Review & auto-publishing…".to_string()
                };
            }
            ReviewProgressEvent::Published {
                app_id,
                slug,
                status,
                deep_link,
                review_score,
            } => {
                self.phase = if status.eq_ignore_ascii_case("private")
                    || status.eq_ignore_ascii_case("private_exempt")
                {
                    MiniAppReviewCardPhase::PrivatePublished
                } else if status.eq_ignore_ascii_case("published")
                    || status.eq_ignore_ascii_case("approved")
                {
                    MiniAppReviewCardPhase::Published
                } else {
                    MiniAppReviewCardPhase::NeedsFixes
                };
                self.is_publishing_step = false;
                self.approved_awaiting_upload = false;
                self.error_message = None;
                if !app_id.trim().is_empty() {
                    self.app_id = app_id.clone();
                }
                if !slug.trim().is_empty() {
                    self.slug = slug.clone();
                }
                self.store_status = Some(status.clone());
                if let Some(link) = deep_link
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.deep_link = Some(link.to_string());
                } else if !self.slug.is_empty() && self.deep_link.is_none() {
                    self.deep_link = Some(format!("fabushi://apps/{}", self.slug));
                }
                if let Some(score) = review_score {
                    self.overall_score = Some(*score);
                }
            }
            ReviewProgressEvent::ReviewFailed { reason } => {
                let lower = reason.to_ascii_lowercase();
                if self.phase == MiniAppReviewCardPhase::Cancelled
                    || lower.contains("declined")
                    || lower.contains("cancelled_by_user")
                    || lower.contains("timed out confirming")
                {
                    self.mark_cancelled(is_zh);
                    return;
                }
                self.phase = MiniAppReviewCardPhase::Failed;
                self.is_publishing_step = false;
                self.error_message = Some(format_review_error_message_friendly(reason));
            }
        }
    }

    /// Reconciles card metadata, issues, summary, and phase against the persisted [`SubmissionDraft`].
    pub fn apply_draft_snapshot(&mut self, draft: &SubmissionDraft) {
        self.preflight_passed = draft.preflight_report.passed;
        self.preflight_warning_count = draft.preflight_report.warnings.len();
        self.content_sha256_short = draft.content_sha256.chars().take(12).collect();
        self.sync_issues_from_draft(draft);

        if let Some(ref att) = draft.attestation {
            self.overall_score = Some(att.verdict.overall_score);
            let sum = att.verdict.summary.trim();
            if !sum.is_empty() {
                self.review_summary = Some(sum.to_string());
            }
            match att.verdict.decision {
                ReviewDecision::Approve => {
                    self.approved_awaiting_upload = !matches!(
                        draft.status,
                        SubmissionStatus::Published | SubmissionStatus::PendingAdminReview
                    );
                }
                ReviewDecision::ChangesRequested | ReviewDecision::Reject => {
                    if !matches!(
                        self.phase,
                        MiniAppReviewCardPhase::Published
                            | MiniAppReviewCardPhase::PrivatePublished
                    ) {
                        self.phase = MiniAppReviewCardPhase::NeedsFixes;
                        self.is_publishing_step = false;
                        self.approved_awaiting_upload = false;
                    }
                }
            }
        }

        match draft.status {
            SubmissionStatus::Published => {
                self.phase = MiniAppReviewCardPhase::Published;
                self.approved_awaiting_upload = false;
                self.store_status = Some("published".to_string());
                if self.deep_link.is_none() && !self.slug.is_empty() {
                    self.deep_link = Some(format!("fabushi://apps/{}", self.slug));
                }
            }
            SubmissionStatus::PendingAdminReview => {
                // Legacy persisted status upgraded to instant official AI review flow.
                self.phase = MiniAppReviewCardPhase::NeedsFixes;
                self.approved_awaiting_upload = false;
                self.store_status = Some("changes_requested".to_string());
                if self.deep_link.is_none() && !self.slug.is_empty() {
                    self.deep_link = Some(format!("fabushi://apps/{}", self.slug));
                }
            }
            SubmissionStatus::PreflightFailed => {
                self.phase = MiniAppReviewCardPhase::NeedsFixes;
                self.is_publishing_step = false;
                self.approved_awaiting_upload = false;
            }
            SubmissionStatus::ServerRejected => {
                self.phase = MiniAppReviewCardPhase::Failed;
                self.is_publishing_step = false;
                if let Some(ref err) = draft.last_error {
                    self.error_message = Some(format_review_error_message_friendly(err));
                }
            }
            _ => {}
        }
    }

    /// Applies a confirmed Official Fabushi App Store submission response
    /// (`published`, `private`/`private_exempt`, or AI review feedback).
    pub fn apply_store_published(&mut self, resp: &SubmitStoreAppResponse) {
        self.phase = if resp.status.eq_ignore_ascii_case("private")
            || resp.status.eq_ignore_ascii_case("private_exempt")
        {
            MiniAppReviewCardPhase::PrivatePublished
        } else if resp.status.eq_ignore_ascii_case("published")
            || resp.status.eq_ignore_ascii_case("approved")
        {
            MiniAppReviewCardPhase::Published
        } else {
            MiniAppReviewCardPhase::NeedsFixes
        };
        self.is_publishing_step = false;
        self.approved_awaiting_upload = false;
        self.error_message = None;
        if !resp.app_id.trim().is_empty() {
            self.app_id = resp.app_id.clone();
        }
        if !resp.slug.trim().is_empty() {
            self.slug = resp.slug.clone();
        }
        self.store_status = Some(resp.status.clone());
        self.overall_score = Some(resp.review_score);
        if !resp.deep_link.trim().is_empty() {
            self.deep_link = Some(resp.deep_link.clone());
        } else if !self.slug.is_empty() {
            self.deep_link = Some(format!("fabushi://apps/{}", self.slug));
        }
        if self.review_summary.is_none() && !resp.message.trim().is_empty() {
            self.review_summary = Some(resp.message.trim().to_string());
        }
    }

    fn sync_issues_from_draft(&mut self, draft: &SubmissionDraft) {
        let mut collected = Vec::new();
        for b in &draft.preflight_report.blockers {
            if collected.len() >= 4 {
                break;
            }
            collected.push(MiniAppReviewCardIssue {
                summary: b.message.trim().to_string(),
                fix_hint: b
                    .fix_hint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            });
        }
        if let Some(ref att) = draft.attestation {
            for issue in &att.verdict.blocking_issues {
                if collected.len() >= 4 {
                    break;
                }
                collected.push(MiniAppReviewCardIssue {
                    summary: issue.message.trim().to_string(),
                    fix_hint: issue
                        .fix_hint
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                });
            }
            if collected.is_empty()
                && matches!(
                    att.verdict.decision,
                    ReviewDecision::ChangesRequested | ReviewDecision::Reject
                )
            {
                for hint in &att.verdict.fix_hints {
                    if collected.len() >= 4 {
                        break;
                    }
                    let trimmed = hint.trim();
                    if !trimmed.is_empty() {
                        collected.push(MiniAppReviewCardIssue {
                            summary: trimmed.to_string(),
                            fix_hint: None,
                        });
                    }
                }
            }
        }
        self.issues = collected;
    }

    /// Estimated pixel height for `ConversationStage::estimate_message_height`.
    pub fn estimated_height(&self) -> f32 {
        match self.phase {
            MiniAppReviewCardPhase::PendingDomainVerification => 340.0,
            MiniAppReviewCardPhase::AwaitingConsent => 266.0,
            MiniAppReviewCardPhase::Reviewing => 236.0,
            MiniAppReviewCardPhase::PrivatePublished => 226.0,
            MiniAppReviewCardPhase::Published => 236.0,
            MiniAppReviewCardPhase::NeedsFixes => {
                (216.0 + (self.issues.len() as f32 * 44.0)).min(430.0)
            }
            MiniAppReviewCardPhase::Failed => 226.0,
            MiniAppReviewCardPhase::Cancelled => 160.0,
        }
    }

    /// Total estimated tokens for concise display (`~3.4k tokens`).
    pub fn estimated_total_tokens_label(&self) -> String {
        let total = self
            .estimated_input_tokens
            .saturating_add(self.estimated_output_tokens);
        if total >= 1000 {
            format!("~{:.1}k tokens", total as f64 / 1000.0)
        } else {
            format!("~{total} tokens")
        }
    }
}

fn pill_badge(label: impl Into<String>, fg: Rgba, bg: Rgba, border: Rgba) -> Div {
    div()
        .px(px(8.0))
        .py(px(2.0))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .child(label.into())
}

fn render_step_row(
    icon_text: &'static str,
    label: String,
    active: bool,
    done: bool,
    pal: &TdesktopThemePalette,
) -> Div {
    let ob = pal.openbot_palette();
    let dot_color = if done {
        ob.success()
    } else if active {
        ob.accent()
    } else {
        ob.text_muted()
    };
    let text_color = if done || active {
        ob.text_primary()
    } else {
        ob.text_muted()
    };
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .w(px(18.0))
                .h(px(18.0))
                .rounded_full()
                .bg(Rgba { a: 0.14, ..dot_color })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.5))
                .font_weight(FontWeight::BOLD)
                .text_color(dot_color)
                .child(icon_text),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(text_color)
                .truncate()
                .child(label),
        )
}

/// Renders the compact 5-step publication lifecycle stepper:
/// `1. 域名验证 -> 2. 自动预检 -> 3. 确认提交 -> 4. 官方 AI 审核与自动上架 -> 5. 正式上架`.
fn render_five_step_progress_bar(
    card: &MiniAppReviewAuthCard,
    palette: &TdesktopThemePalette,
    lang_id: &str,
) -> Div {
    let ob = palette.openbot_palette();
    let succ = ob.success();
    let accent = ob.accent();
    let warn = ob.warning();

    // Active step index (0..=5 where 5 means all 5 steps complete).
    let active_idx: usize = match card.phase {
        MiniAppReviewCardPhase::PendingDomainVerification => 0,
        MiniAppReviewCardPhase::NeedsFixes if !card.preflight_passed => 1,
        MiniAppReviewCardPhase::AwaitingConsent => 2,
        MiniAppReviewCardPhase::Reviewing if card.is_publishing_step => 3,
        MiniAppReviewCardPhase::Reviewing => 2,
        MiniAppReviewCardPhase::PrivatePublished | MiniAppReviewCardPhase::Published => 5,
        MiniAppReviewCardPhase::NeedsFixes => 3,
        MiniAppReviewCardPhase::Failed | MiniAppReviewCardPhase::Cancelled => {
            if card.approved_awaiting_upload {
                3
            } else if card.preflight_passed {
                2
            } else {
                1
            }
        }
    };

    let steps: &[(&str, &str)] = &[
        ("1. 域名验证", "1. Domain"),
        ("2. 自动预检", "2. Preflight"),
        ("3. 确认提交", "3. Submit"),
        ("4. 官方 AI 审核与自动上架", "4. Official AI Auto-Publish"),
        ("5. 正式上架", "5. Live"),
    ];

    div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(4.0))
        .children(steps.iter().enumerate().map(|(idx, &(zh, en))| {
            let completed = idx < active_idx
                || (idx == 0 && card.domain_verified && card.phase != MiniAppReviewCardPhase::PendingDomainVerification);
            let current = idx == active_idx && active_idx < 5;
            let (fg, bg, bd) = if completed {
                (succ, Rgba { a: 0.12, ..succ }, Rgba { a: 0.28, ..succ })
            } else if current {
                let c = if card.phase == MiniAppReviewCardPhase::PendingDomainVerification
                    || card.phase == MiniAppReviewCardPhase::NeedsFixes
                {
                    warn
                } else {
                    accent
                };
                (c, Rgba { a: 0.14, ..c }, Rgba { a: 0.34, ..c })
            } else {
                (ob.text_muted(), ob.bg_control(), ob.border_hairline())
            };
            let prefix = if completed {
                "✓ "
            } else if current {
                "● "
            } else {
                ""
            };
            div()
                .px(px(6.5))
                .py(px(2.0))
                .rounded(px(999.0))
                .bg(bg)
                .border_1()
                .border_color(bd)
                .text_size(px(10.0))
                .font_weight(if current || completed {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(fg)
                .child(format!("{prefix}{}", tr_str(lang_id, zh, en)))
        }))
}

/// Renders [`MiniAppReviewAuthCard`] inline inside the chat timeline.
pub fn render_miniapp_review_auth_card<V: 'static>(
    card: &MiniAppReviewAuthCard,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let is_zh = lang_id.starts_with("zh");
    let succ = ob.success();
    let warn = ob.warning();
    let danger = ob.danger();
    let accent = ob.accent();

    let (border_tint, icon_name, icon_fg, status_label, status_fg) = match card.phase {
        MiniAppReviewCardPhase::PendingDomainVerification => (
            Rgba { a: 0.48, ..warn },
            IconName::ShieldMod,
            warn,
            tr_str(lang_id, "待验证域名所有权", "Verify Domain"),
            warn,
        ),
        MiniAppReviewCardPhase::AwaitingConsent => (
            Rgba { a: 0.45, ..accent },
            IconName::ShieldMod,
            accent,
            if card.preflight_passed {
                tr_str(lang_id, "预检通过 · 待授权", "Preflight Pass · Authorize")
            } else {
                tr_str(lang_id, "预检未通过", "Preflight Blocked")
            },
            if card.preflight_passed { succ } else { danger },
        ),
        MiniAppReviewCardPhase::Reviewing => (
            Rgba { a: 0.45, ..accent },
            IconName::ShieldMod,
            accent,
            if card.is_publishing_step {
                tr_str(lang_id, "官方 AI 审核并上架中…", "Official AI Reviewing…")
            } else {
                tr_str(lang_id, "官方 AI 审核中…", "Official AI Reviewing…")
            },
            accent,
        ),
        MiniAppReviewCardPhase::PrivatePublished => (
            Rgba { a: 0.42, ..accent },
            IconName::SelectCheck,
            accent,
            tr_str(lang_id, "私密发布 · 仅自己可见（免审核）", "Private · Only Me (No Review)"),
            accent,
        ),
        MiniAppReviewCardPhase::Published => (
            Rgba { a: 0.48, ..succ },
            IconName::SelectCheck,
            succ,
            tr_str(
                lang_id,
                "官方订阅模型 AI 审核通过 · 已自动上架",
                "Official AI Approved · Auto-Published",
            ),
            succ,
        ),
        MiniAppReviewCardPhase::NeedsFixes => (
            Rgba { a: 0.48, ..warn },
            IconName::ShieldMod,
            warn,
            tr_str(
                lang_id,
                "AI 审核未通过 · 请按建议修改",
                "AI Review Failed · Needs Fixes",
            ),
            warn,
        ),
        MiniAppReviewCardPhase::Failed => (
            Rgba { a: 0.48, ..danger },
            IconName::ShieldMod,
            danger,
            tr_str(lang_id, "审核未完成", "Review Failed"),
            danger,
        ),
        MiniAppReviewCardPhase::Cancelled => (
            ob.border_strong_hairline(),
            IconName::ShieldMod,
            ob.text_muted(),
            tr_str(lang_id, "已取消", "Cancelled"),
            ob.text_muted(),
        ),
    };

    let dist_label = match card.dist_kind {
        MiniAppCardDistKind::HostedUrl => tr_str(lang_id, "网站应用", "Web App"),
        MiniAppCardDistKind::FappBundle => ".fapp",
    };
    let score_pill = card.overall_score.map(|score| {
        let col = if score >= 80 { succ } else { warn };
        pill_badge(
            format!("{score}/100"),
            col,
            Rgba { a: 0.14, ..col },
            Rgba { a: 0.30, ..col },
        )
    });

    let header_title = match card.phase {
        MiniAppReviewCardPhase::PendingDomainVerification => tr_str(
            lang_id,
            "请验证域名所有权后提交官方 AI 审核",
            "Verify Domain Ownership Before Official AI Review",
        ),
        MiniAppReviewCardPhase::PrivatePublished => tr_str(
            lang_id,
            "私密发布 · 仅自己可见（免审核）",
            "Published Privately · Only Visible to You (No Review)",
        ),
        MiniAppReviewCardPhase::Published => tr_str(
            lang_id,
            "官方订阅模型 AI 审核通过 · 已自动上架",
            "Approved by Official Subscription AI Reviewer · Auto-Published",
        ),
        MiniAppReviewCardPhase::NeedsFixes => tr_str(
            lang_id,
            "AI 审核未通过 · 请按建议修改",
            "Official AI Review Did Not Pass · Please Revise",
        ),
        _ => tr_str(
            lang_id,
            "Fabushi 官方订阅模型 AI 审核与自动上架",
            "Fabushi Official AI Review & Auto-Publish",
        ),
    };

    let mut root = div()
        .id(SharedString::from(format!(
            "fabushi-miniapp-review-card-{}",
            card.draft_id
        )))
        .w_full()
        .max_w(px(520.0))
        .p(px(14.0))
        .rounded(px(14.0))
        .bg(ob.bg_surface_raised())
        .border_1()
        .border_color(border_tint)
        .flex()
        .flex_col()
        .gap(px(10.0))
        // Header Row
        .child(
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded(px(8.0))
                                .bg(Rgba { a: 0.14, ..icon_fg })
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon_rgba(icon_name, 14.0, icon_fg)),
                        )
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(header_title),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(pill_badge(
                            dist_label,
                            ob.text_secondary(),
                            ob.bg_control(),
                            ob.border_hairline(),
                        ))
                        .when_some(score_pill, |row, pill| row.child(pill))
                        .child(pill_badge(
                            status_label,
                            status_fg,
                            Rgba {
                                a: 0.14,
                                ..status_fg
                            },
                            Rgba {
                                a: 0.30,
                                ..status_fg
                            },
                        )),
                ),
        )
        // 5-Step Standard Publication Stepper
        .child(render_five_step_progress_bar(card, palette, lang_id))
        // Compact App Identity Strip
        .child(
            div()
                .w_full()
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(9.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .truncate()
                                .child(card.app_name.clone()),
                        )
                        .when(!card.version.trim().is_empty(), |row| {
                            row.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_muted())
                                    .child(format!("v{}", card.version.trim())),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(ob.text_secondary())
                        .truncate()
                        .child(card.target_display.clone()),
                )
                .when(
                    !card.description.is_empty()
                        && matches!(
                            card.phase,
                            MiniAppReviewCardPhase::PendingDomainVerification
                                | MiniAppReviewCardPhase::AwaitingConsent
                                | MiniAppReviewCardPhase::NeedsFixes
                        ),
                    |col| {
                        col.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(ob.text_muted())
                                .truncate()
                                .child(card.description.clone()),
                        )
                    },
                ),
        );

    match card.phase {
        MiniAppReviewCardPhase::PendingDomainVerification => {
            let host_str = card
                .domain_normalized_host
                .as_deref()
                .unwrap_or("example.com");
            let token_str = card
                .domain_verification_token
                .clone()
                .unwrap_or_default();
            let wk_url = card
                .domain_well_known_url
                .clone()
                .unwrap_or_else(|| format!("https://{host_str}/.well-known/fabushi-site-verification.txt"));
            let dns_host = card
                .domain_dns_txt_host
                .clone()
                .unwrap_or_else(|| format!("_fabushi-verify.{host_str}"));
            let meta_tag = card.domain_html_meta_tag.clone().unwrap_or_else(|| {
                format!(r#"<meta name="fabushi-site-verification" content="{token_str}">"#)
            });

            let guide = div()
                .w_full()
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(
                            lang_id,
                            "任选以下 1 种方式证明域名所有权（若仅为个人收藏他人网站，请在小程序页使用「+ 添加个人网页」）：",
                            "Prove ownership via any 1 method below (for personal bookmarks of third-party sites, use '+ Add Web Shortcut'):",
                        )),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_secondary())
                        .child(format!("1. HTTPS: {wk_url}")),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_secondary())
                        .child(format!("2. DNS TXT: {dns_host}")),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_secondary())
                        .child(format!("3. HTML <head>: {meta_tag}")),
                )
                .when(!token_str.is_empty(), |col| {
                    col.child(
                        div()
                            .mt(px(2.0))
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .text_size(px(10.5))
                            .text_color(ob.text_primary())
                            .child(token_str.clone()),
                    )
                });

            root = root.child(guide);
            if let Some(ref err) = card.domain_verify_error {
                root = root.child(
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(Rgba { a: 0.12, ..danger })
                        .border_1()
                        .border_color(Rgba { a: 0.30, ..danger })
                        .text_size(px(11.5))
                        .text_color(danger)
                        .child(err.clone()),
                );
            }

            let tok_copy = token_str.clone();
            let act_copy = on_action.clone();
            let cid_v = card.card_id.clone();
            let did_v = card.draft_id.clone();
            let chg_v = card.domain_challenge_id.clone().unwrap_or_default();
            let act_verify = on_action;
            let can_verify = !chg_v.is_empty() && !card.is_verifying_domain;

            root = root.child(
                div()
                    .w_full()
                    .pt(px(2.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .when(!tok_copy.is_empty(), |row| {
                        row.child(
                            div()
                                .id(SharedString::from(format!(
                                    "miniapp-review-copy-token-{}",
                                    card.draft_id
                                )))
                                .cursor_pointer()
                                .h(px(32.0))
                                .px(px(12.0))
                                .rounded(px(8.0))
                                .bg(ob.bg_control())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        act_copy(
                                            this,
                                            InteractiveCardAction::BotAssist(
                                                BotAssistCardAction::MiniAppReviewCopyText {
                                                    text: tok_copy.clone(),
                                                    label: "verification token".to_string(),
                                                },
                                            ),
                                            cx,
                                        );
                                    }),
                                )
                                .child(tr_str(lang_id, "复制验证令牌", "Copy Token")),
                        )
                    })
                    .child({
                        let mut verify_btn = div()
                            .id(SharedString::from(format!(
                                "miniapp-review-verify-domain-{}",
                                card.draft_id
                            )))
                            .h(px(32.0))
                            .px(px(14.0))
                            .rounded(px(8.0))
                            .bg(accent)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .child(if card.is_verifying_domain {
                                tr_str(lang_id, "验证中…", "Verifying…")
                            } else {
                                tr_str(lang_id, "立即验证域名", "Verify Domain Now")
                            });
                        if can_verify {
                            verify_btn = verify_btn
                                .cursor_pointer()
                                .hover(|s| s.bg(ob.accent_hover()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        act_verify(
                                            this,
                                            InteractiveCardAction::BotAssist(
                                                BotAssistCardAction::MiniAppReviewVerifyDomain {
                                                    card_id: cid_v.clone(),
                                                    draft_id: did_v.clone(),
                                                    challenge_id: chg_v.clone(),
                                                    method: None,
                                                },
                                            ),
                                            cx,
                                        );
                                    }),
                                );
                        } else {
                            verify_btn = verify_btn.opacity(0.45);
                        }
                        verify_btn
                    }),
            );
        }
        MiniAppReviewCardPhase::AwaitingConsent => {
            let can_authorize = card.preflight_passed && card.provider_ready;
            let quota_strip = div()
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(if card.provider_ready {
                    Rgba { a: 0.08, ..succ }
                } else {
                    Rgba { a: 0.10, ..danger }
                })
                .border_1()
                .border_color(if card.provider_ready {
                    Rgba { a: 0.24, ..succ }
                } else {
                    Rgba { a: 0.30, ..danger }
                })
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(if card.provider_ready {
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .child(format!(
                            "{}: {} / {}",
                            tr_str(lang_id, "本机模型", "Local AI"),
                            card.provider_name,
                            card.model_id
                        ))
                } else {
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(danger)
                        .child(tr_str(
                            lang_id,
                            "尚未配置可用 AI 模型，请先前往设置配置",
                            "No usable AI provider configured yet",
                        ))
                })
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(format!(
                            "{} {}",
                            tr_str(lang_id, "预估", "Est."),
                            card.estimated_total_tokens_label()
                        )),
                );

            let note = div()
                .text_size(px(11.5))
                .line_height(px(17.0))
                .text_color(ob.text_secondary())
                .child(tr_str(
                    lang_id,
                    "公开发布审核仅由 Fabushi 官方订阅指定模型在服务端权威执行（不支持本地/免费模型），官方 AI 审核通过后即自动上架公开商店，无需等待人工审核。",
                    "Public Store moderation runs exclusively server-side on Fabushi official subscription models (local/free models are disallowed). Approved apps go live automatically with no human wait.",
                ));

            let cid_cancel = card.card_id.clone();
            let did_cancel = card.draft_id.clone();
            let act_cancel = on_action.clone();
            let cancel_btn = div()
                .id(SharedString::from(format!(
                    "miniapp-review-cancel-{}",
                    card.draft_id
                )))
                .cursor_pointer()
                .h(px(32.0))
                .px(px(12.0))
                .rounded(px(8.0))
                .bg(ob.bg_control())
                .hover(|s| s.bg(ob.bg_control_hover()))
                .border_1()
                .border_color(ob.border_strong_hairline())
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ob.text_primary())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_cancel(
                            this,
                            InteractiveCardAction::BotAssist(
                                BotAssistCardAction::MiniAppReviewConsent {
                                    card_id: cid_cancel.clone(),
                                    draft_id: did_cancel.clone(),
                                    approved: false,
                                },
                            ),
                            cx,
                        );
                    }),
                )
                .child(tr_str(lang_id, "取消", "Cancel"));

            let mut actions = div()
                .w_full()
                .pt(px(2.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(cancel_btn);

            if !card.provider_ready {
                let act_settings = on_action.clone();
                actions = actions.child(
                    div()
                        .id(SharedString::from(format!(
                            "miniapp-review-settings-{}",
                            card.draft_id
                        )))
                        .cursor_pointer()
                        .h(px(32.0))
                        .px(px(13.0))
                        .rounded(px(8.0))
                        .bg(accent)
                        .hover(|s| s.bg(ob.accent_hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_settings(
                                    this,
                                    InteractiveCardAction::BotAssist(
                                        BotAssistCardAction::MiniAppReviewOpenSettings,
                                    ),
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang_id, "前往配置 AI 模型", "Configure AI Provider")),
                );
            } else {
                let cid_ok = card.card_id.clone();
                let did_ok = card.draft_id.clone();
                let act_ok = on_action;
                let primary_label = tr_str(
                    lang_id,
                    "确认提交官方 AI 审核并自动上架",
                    "Submit for Official AI Auto-Publish",
                );
                let mut auth_btn = div()
                    .id(SharedString::from(format!(
                        "miniapp-review-authorize-{}",
                        card.draft_id
                    )))
                    .h(px(32.0))
                    .px(px(14.0))
                    .rounded(px(8.0))
                    .bg(accent)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(primary_label);
                if can_authorize {
                    auth_btn = auth_btn
                        .cursor_pointer()
                        .hover(|s| s.bg(ob.accent_hover()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_ok(
                                    this,
                                    InteractiveCardAction::BotAssist(
                                        BotAssistCardAction::MiniAppReviewConsent {
                                            card_id: cid_ok.clone(),
                                            draft_id: did_ok.clone(),
                                            approved: true,
                                        },
                                    ),
                                    cx,
                                );
                            }),
                        );
                } else {
                    auth_btn = auth_btn.opacity(0.45);
                }
                actions = actions.child(auth_btn);
            }

            root = root.child(quota_strip).child(note).child(actions);
        }
        MiniAppReviewCardPhase::Reviewing => {
            let step2_done = card.is_publishing_step || card.overall_score.is_some();
            let step2_label = if step2_done {
                if let Some(score) = card.overall_score {
                    if is_zh {
                        format!("安全预审与签名校验完成（{score}/100）")
                    } else {
                        format!("Safety pre-check & attestation completed ({score}/100)")
                    }
                } else {
                    tr_str(lang_id, "安全预审与签名校验已完成", "Safety pre-check completed")
                        .to_string()
                }
            } else if card.dimensions_completed > 0 {
                if is_zh {
                    format!("官方 AI 审核进行中（{}/6 项）…", card.dimensions_completed)
                } else {
                    format!(
                        "Official AI review in progress ({}/6)…",
                        card.dimensions_completed
                    )
                }
            } else {
                tr_str(
                    lang_id,
                    "官方订阅模型 AI 审核员正在独立审查…",
                    "Official Subscription AI Reviewer auditing…",
                )
                .to_string()
            };

            let steps = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(render_step_row(
                    "✓",
                    tr_str(lang_id, "安全预检已通过", "Security preflight passed").to_string(),
                    false,
                    true,
                    palette,
                ))
                .child(render_step_row(
                    if step2_done { "✓" } else { "●" },
                    step2_label,
                    !step2_done,
                    step2_done,
                    palette,
                ))
                .child(render_step_row(
                    if card.is_publishing_step { "●" } else { "○" },
                    if card.is_publishing_step {
                        tr_str(
                            lang_id,
                            "正在由 Fabushi 官方订阅模型 AI 审核并自动上架…",
                            "Running Official Subscription AI Review & auto-publishing…",
                        )
                        .to_string()
                    } else {
                        tr_str(
                            lang_id,
                            "完成后由官方订阅模型 AI 审核通过即自动上架",
                            "Auto-publishes immediately once Official AI Reviewer approves",
                        )
                        .to_string()
                    },
                    card.is_publishing_step,
                    false,
                    palette,
                ));

            root = root.child(steps).when(!card.live_step_label.is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(card.live_step_label.clone()),
                )
            });
        }
        MiniAppReviewCardPhase::PrivatePublished => {
            root = root.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.10, ..accent })
                    .border_1()
                    .border_color(Rgba { a: 0.28, ..accent })
                    .text_size(px(11.5))
                    .line_height(px(17.0))
                    .text_color(ob.text_primary())
                    .child(tr_str(
                        lang_id,
                        "私密发布 · 仅自己可见（免审核）：已直接保存至您的个人空间，不消耗官方 AI 审核额度且不会出现在公开商店。如需面向他人公开，可随时切换为公开并由官方订阅模型 AI 审核自动上架。",
                        "Published privately (only visible to you, no review required): saved with zero official AI moderation quota and hidden from the public store.",
                    )),
            );
            if let Some(ref summary) = card.review_summary {
                root = root.child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(17.0))
                        .text_color(ob.text_secondary())
                        .child(summary.clone()),
                );
            }
            let act_store = on_action;
            root = root.child(
                div()
                    .w_full()
                    .pt(px(2.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "miniapp-review-private-store-{}",
                                card.draft_id
                            )))
                            .cursor_pointer()
                            .h(px(32.0))
                            .px(px(12.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_store(
                                        this,
                                        InteractiveCardAction::BotAssist(
                                            BotAssistCardAction::MiniAppReviewOpenStore,
                                        ),
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang_id, "前往我的发布查看", "View in App Store")),
                    ),
            );
        }
        MiniAppReviewCardPhase::Published => {
            if let Some(ref summary) = card.review_summary {
                root = root.child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(18.0))
                        .text_color(ob.text_secondary())
                        .child(summary.clone()),
                );
            }
            if let Some(ref link) = card.deep_link {
                root = root.child(
                    div()
                        .px(px(9.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .bg(Rgba { a: 0.10, ..succ })
                        .border_1()
                        .border_color(Rgba { a: 0.25, ..succ })
                        .text_size(px(11.0))
                        .text_color(succ)
                        .truncate()
                        .child(link.clone()),
                );
            }

            let app_id_open = card.app_id.clone();
            let slug_open = card.slug.clone();
            let act_open = on_action.clone();
            let act_store = on_action;

            root = root.child(
                div()
                    .w_full()
                    .pt(px(2.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "miniapp-review-open-store-{}",
                                card.draft_id
                            )))
                            .cursor_pointer()
                            .h(px(32.0))
                            .px(px(12.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_store(
                                        this,
                                        InteractiveCardAction::BotAssist(
                                            BotAssistCardAction::MiniAppReviewOpenStore,
                                        ),
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang_id, "查看商店", "View App Store")),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "miniapp-review-open-app-{}",
                                card.draft_id
                            )))
                            .cursor_pointer()
                            .h(px(32.0))
                            .px(px(14.0))
                            .rounded(px(8.0))
                            .bg(succ)
                            .hover(|s| s.opacity(0.9))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_open(
                                        this,
                                        InteractiveCardAction::BotAssist(
                                            BotAssistCardAction::MiniAppReviewOpenApp {
                                                app_id: app_id_open.clone(),
                                                slug: slug_open.clone(),
                                            },
                                        ),
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang_id, "立即打开体验", "Open Now")),
                    ),
            );
        }
        MiniAppReviewCardPhase::NeedsFixes => {
            if let Some(ref summary) = card.review_summary {
                root = root.child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(17.0))
                        .text_color(ob.text_secondary())
                        .child(summary.clone()),
                );
            }
            if !card.issues.is_empty() {
                root = root.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .children(card.issues.iter().map(|issue| {
                            div()
                                .w_full()
                                .px(px(9.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(Rgba { a: 0.10, ..warn })
                                .border_1()
                                .border_color(Rgba { a: 0.28, ..warn })
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(format!("• {}", issue.summary)),
                                )
                                .when_some(issue.fix_hint.clone(), |inner, hint| {
                                    inner.child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(ob.text_secondary())
                                            .child(format!("💡 {hint}")),
                                    )
                                })
                        })),
                );
            }

            let cid_retry = card.card_id.clone();
            let did_retry = card.draft_id.clone();
            let cid_fix = card.card_id.clone();
            let did_fix = card.draft_id.clone();
            let act_retry = on_action.clone();
            let act_fix = on_action;

            root = root.child(
                div()
                    .w_full()
                    .pt(px(2.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "miniapp-review-retry-{}",
                                card.draft_id
                            )))
                            .cursor_pointer()
                            .h(px(32.0))
                            .px(px(12.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_retry(
                                        this,
                                        InteractiveCardAction::BotAssist(
                                            BotAssistCardAction::MiniAppReviewRetry {
                                                card_id: cid_retry.clone(),
                                                draft_id: did_retry.clone(),
                                            },
                                        ),
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang_id, "重试审核", "Retry Review")),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "miniapp-review-autofix-{}",
                                card.draft_id
                            )))
                            .cursor_pointer()
                            .h(px(32.0))
                            .px(px(14.0))
                            .rounded(px(8.0))
                            .bg(accent)
                            .hover(|s| s.bg(ob.accent_hover()))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_fix(
                                        this,
                                        InteractiveCardAction::BotAssist(
                                            BotAssistCardAction::MiniAppReviewAskBotFix {
                                                card_id: cid_fix.clone(),
                                                draft_id: did_fix.clone(),
                                            },
                                        ),
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang_id, "交给 AI 自动修复", "Auto-Fix with AI")),
                    ),
            );
        }
        MiniAppReviewCardPhase::Failed => {
            let err_text = card
                .error_message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    tr_str(
                        lang_id,
                        "本次审核未能完成，请稍后重试或检查本机 AI 模型配置。",
                        "Review did not complete. Please retry or check your local AI provider settings.",
                    )
                    .to_string()
                });
            root = root.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.10, ..danger })
                    .border_1()
                    .border_color(Rgba { a: 0.28, ..danger })
                    .text_size(px(12.0))
                    .line_height(px(17.5))
                    .text_color(ob.text_primary())
                    .child(err_text),
            );

            let cid_retry = card.card_id.clone();
            let did_retry = card.draft_id.clone();
            let act_retry = on_action.clone();
            let mut actions = div()
                .w_full()
                .pt(px(2.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0));

            if !card.provider_ready {
                let act_settings = on_action.clone();
                actions = actions.child(
                    div()
                        .id(SharedString::from(format!(
                            "miniapp-review-fail-settings-{}",
                            card.draft_id
                        )))
                        .cursor_pointer()
                        .h(px(32.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_control())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .border_1()
                        .border_color(ob.border_strong_hairline())
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_settings(
                                    this,
                                    InteractiveCardAction::BotAssist(
                                        BotAssistCardAction::MiniAppReviewOpenSettings,
                                    ),
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang_id, "前往配置 AI 模型", "AI Settings")),
                );
            } else if !card.approved_awaiting_upload {
                let cid_fix = card.card_id.clone();
                let did_fix = card.draft_id.clone();
                let act_fix = on_action.clone();
                actions = actions.child(
                    div()
                        .id(SharedString::from(format!(
                            "miniapp-review-fail-autofix-{}",
                            card.draft_id
                        )))
                        .cursor_pointer()
                        .h(px(32.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_control())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .border_1()
                        .border_color(ob.border_strong_hairline())
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_fix(
                                    this,
                                    InteractiveCardAction::BotAssist(
                                        BotAssistCardAction::MiniAppReviewAskBotFix {
                                            card_id: cid_fix.clone(),
                                            draft_id: did_fix.clone(),
                                        },
                                    ),
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang_id, "交给 AI 自动修复", "Auto-Fix with AI")),
                );
            }

            let primary_retry_label = if card.approved_awaiting_upload {
                tr_str(lang_id, "重试上架（不重复扣额度）", "Retry Publish (0 Tokens)")
            } else {
                tr_str(lang_id, "重试审核", "Retry Review")
            };
            actions = actions.child(
                div()
                    .id(SharedString::from(format!(
                        "miniapp-review-fail-retry-{}",
                        card.draft_id
                    )))
                    .cursor_pointer()
                    .h(px(32.0))
                    .px(px(14.0))
                    .rounded(px(8.0))
                    .bg(accent)
                    .hover(|s| s.bg(ob.accent_hover()))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            act_retry(
                                this,
                                InteractiveCardAction::BotAssist(
                                    BotAssistCardAction::MiniAppReviewRetry {
                                        card_id: cid_retry.clone(),
                                        draft_id: did_retry.clone(),
                                    },
                                ),
                                cx,
                            );
                        }),
                    )
                    .child(primary_retry_label),
            );
            root = root.child(actions);
        }
        MiniAppReviewCardPhase::Cancelled => {
            let cid_retry = card.card_id.clone();
            let did_retry = card.draft_id.clone();
            let act_retry = on_action;
            root = root.child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(ob.text_muted())
                            .child(tr_str(
                                lang_id,
                                "已取消本次审核，未消耗任何本机 AI 额度。",
                                "Review cancelled — zero local AI tokens spent.",
                            )),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "miniapp-review-reopen-{}",
                                card.draft_id
                            )))
                            .cursor_pointer()
                            .h(px(28.0))
                            .px(px(10.0))
                            .rounded(px(7.0))
                            .bg(ob.bg_control())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .border_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_retry(
                                        this,
                                        InteractiveCardAction::BotAssist(
                                            BotAssistCardAction::MiniAppReviewRetry {
                                                card_id: cid_retry.clone(),
                                                draft_id: did_retry.clone(),
                                            },
                                        ),
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang_id, "重新提交审核", "Start Review")),
                    ),
            );
        }
    }

    root.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabushi_harness::apps::{
        AppDistributionKind, AppSourceTrack, FabushiAppManifestV1, HostedWebAppSpec,
        PreflightReport, SubmissionDraft, SubmissionStatus,
    };
    use gpui_telegram_proto::miniapp_package_contracts::{
        AppDistributionKind as ProtoAppDistributionKind, AppTrustTier as ProtoAppTrustTier,
    };
    use gpui_telegram_proto::miniapp_submission_contracts::{
        DomainChallengeDto, DomainChallengeProofInstructionsDto, SubmitStoreAppResponse,
    };

    fn sample_web_draft() -> SubmissionDraft {
        SubmissionDraft {
            draft_id: "draft_test_01".to_string(),
            app_id: "web.thirdparty.com.example".to_string(),
            slug: "example-com".to_string(),
            distribution_kind: AppDistributionKind::HostedUrl,
            source_track: AppSourceTrack::ThirdPartyUrl,
            manifest: FabushiAppManifestV1 {
                id: "web.thirdparty.com.example".to_string(),
                slug: "example-com".to_string(),
                name: "Example Web".to_string(),
                version: "1.0.0".to_string(),
                description: "Example description".to_string(),
                distribution_kind: AppDistributionKind::HostedUrl,
                hosted_web: Some(HostedWebAppSpec {
                    launch_url: "https://example.com/".to_string(),
                    canonical_origin: "https://example.com".to_string(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            website_inspection: None,
            project_dir: None,
            fapp_path: None,
            content_sha256: "a".repeat(64),
            preflight_report: PreflightReport {
                passed: true,
                distribution_kind: AppDistributionKind::HostedUrl,
                content_sha256: "a".repeat(64),
                report_hash: "b".repeat(64),
                blockers: Vec::new(),
                warnings: Vec::new(),
                inspected_files: vec!["https://example.com/".to_string()],
                estimated_input_tokens: 1200,
                estimated_output_tokens: 300,
                summary: "Passed".to_string(),
            },
            attestation: None,
            status: SubmissionStatus::ReadyForReview,
            server_submission_id: None,
            last_error: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    #[std::prelude::v1::test]
    fn official_ai_auto_publish_and_private_publish_transitions_cleanly() {
        let draft = sample_web_draft();
        let provider = ReviewQuotaProviderInfo {
            ready: true,
            provider_name: "anthropic".to_string(),
            model_id: "claude-sonnet".to_string(),
            message: None,
        };
        let mut card = MiniAppReviewAuthCard::from_draft_for_consent(&draft, &provider, true);
        assert_eq!(card.phase, MiniAppReviewCardPhase::AwaitingConsent);

        let rejected_resp = SubmitStoreAppResponse {
            app_id: draft.app_id.clone(),
            slug: draft.slug.clone(),
            version: "1.0.0".to_string(),
            distribution_kind: ProtoAppDistributionKind::HostedUrl,
            status: "changes_requested".to_string(),
            trust_tier: ProtoAppTrustTier::Community,
            content_sha256: "a".repeat(64),
            review_score: 72,
            rubric_version: "fabushi.moderation.v1".to_string(),
            deep_link: "fabushi://apps/example-com".to_string(),
            audit_id: "aud_1".to_string(),
            published_at: "2026-12-09T08:00:00Z".to_string(),
            message: "AI review requested fixes".to_string(),
        };
        card.apply_store_published(&rejected_resp);
        assert_eq!(card.phase, MiniAppReviewCardPhase::NeedsFixes);
        assert_eq!(card.status(), AssistCardStatus::Denied);

        let private_resp = SubmitStoreAppResponse {
            status: "private_exempt".to_string(),
            ..rejected_resp.clone()
        };
        card.apply_store_published(&private_resp);
        assert_eq!(card.phase, MiniAppReviewCardPhase::PrivatePublished);
        assert_eq!(card.status(), AssistCardStatus::Completed);

        let live_resp = SubmitStoreAppResponse {
            status: "published".to_string(),
            review_score: 94,
            ..rejected_resp
        };
        card.apply_store_published(&live_resp);
        assert_eq!(card.phase, MiniAppReviewCardPhase::Published);
        assert_eq!(card.status(), AssistCardStatus::Completed);
    }

    #[std::prelude::v1::test]
    fn apply_domain_challenge_sets_pending_domain_verification_phase() {
        let draft = sample_web_draft();
        let provider = ReviewQuotaProviderInfo {
            ready: true,
            provider_name: "anthropic".to_string(),
            model_id: "claude-sonnet".to_string(),
            message: None,
        };
        let mut card = MiniAppReviewAuthCard::from_draft_for_consent(&draft, &provider, true);
        let chg = DomainChallengeDto {
            challenge_id: "chg_0123456789abcdef".to_string(),
            normalized_host: "example.com".to_string(),
            token: "fabushi-site-verification=v1.chg_0123456789abcdef.mac".to_string(),
            status: "pending".to_string(),
            method: None,
            expires_at: "2026-12-12T00:00:00Z".to_string(),
            verified_at: None,
            reverify_due_at: None,
            instructions: DomainChallengeProofInstructionsDto {
                well_known_txt_url:
                    "https://example.com/.well-known/fabushi-site-verification.txt".to_string(),
                well_known_json_url:
                    "https://example.com/.well-known/fabushi-site-verification.json".to_string(),
                dns_txt_host: "_fabushi-verify.example.com".to_string(),
                dns_txt_apex_host: "example.com".to_string(),
                html_meta_tag: r#"<meta name="fabushi-site-verification" content="tok">"#
                    .to_string(),
            },
        };
        card.apply_domain_challenge(&chg);
        assert_eq!(
            card.phase,
            MiniAppReviewCardPhase::PendingDomainVerification
        );
        assert_eq!(
            card.domain_challenge_id.as_deref(),
            Some("chg_0123456789abcdef")
        );
        assert!(!card.domain_verified);
    }
}

