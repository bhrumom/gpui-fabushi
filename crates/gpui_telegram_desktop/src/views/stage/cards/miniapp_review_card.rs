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
    /// Stage-1 preflight passed; awaiting explicit 1-click user consent for local AI quota spend.
    AwaitingConsent,
    /// User authorized; isolated Official AI Reviewer and/or Store auto-publish is running live.
    Reviewing,
    /// Official AI Review approved and published (or queued for admin review) in Fabushi App Store.
    Published,
    /// Preflight blocked or Official AI Review requested changes / rejected with actionable items.
    NeedsFixes,
    /// Missing provider, network error, or upload failure (retryable; 0 extra tokens if approved).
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

/// Strictly-local chat timeline card driving the complete MiniApp / Website Official AI Review
/// and auto-publish workflow inline inside the conversation stream.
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
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        card.sync_issues_from_draft(draft);
        card
    }

    /// Maps card phase onto canonical [`AssistCardStatus`] for stage metadata & lifecycle helpers.
    pub fn status(&self) -> AssistCardStatus {
        match self.phase {
            MiniAppReviewCardPhase::AwaitingConsent | MiniAppReviewCardPhase::Reviewing => {
                AssistCardStatus::AwaitingUser
            }
            MiniAppReviewCardPhase::Published => AssistCardStatus::Completed,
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
            "已授权，官方 AI 审核官正在启动独立审查…".to_string()
        } else {
            "Authorized — starting isolated Official AI Review…".to_string()
        };
    }

    /// Transitions card cleanly into `Cancelled` state (0 AI tokens consumed).
    pub fn mark_cancelled(&mut self, is_zh: bool) {
        self.phase = MiniAppReviewCardPhase::Cancelled;
        self.is_publishing_step = false;
        self.error_message = None;
        self.live_step_label = if is_zh {
            "已取消本次审核，未消耗任何 AI 额度".to_string()
        } else {
            "Review cancelled — zero AI tokens spent".to_string()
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
                    self.live_step_label = if self.auto_publish {
                        if is_zh {
                            "审核证明已签发，正在自动上架应用商店…".to_string()
                        } else {
                            "Attestation signed — publishing to App Store…".to_string()
                        }
                    } else if is_zh {
                        "审核通过并已签发证明，等待完成上架…".to_string()
                    } else {
                        "Review approved & signed — finalizing publish…".to_string()
                    };
                }
            }
            ReviewProgressEvent::PublishingStarted { .. } => {
                self.phase = MiniAppReviewCardPhase::Reviewing;
                self.is_publishing_step = true;
                self.approved_awaiting_upload = true;
                self.error_message = None;
                self.live_step_label = if is_zh {
                    "已通过官方 AI 审核，正在上架至 Fabushi 应用商店…".to_string()
                } else {
                    "Official AI Review passed — publishing to Fabushi App Store…".to_string()
                };
            }
            ReviewProgressEvent::Published {
                app_id,
                slug,
                status,
                deep_link,
                review_score,
            } => {
                self.phase = MiniAppReviewCardPhase::Published;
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
                    if self.phase != MiniAppReviewCardPhase::Published {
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
                self.phase = MiniAppReviewCardPhase::Published;
                self.approved_awaiting_upload = false;
                self.store_status = Some("pending_admin_review".to_string());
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

    /// Applies a confirmed Official Fabushi App Store publish response.
    pub fn apply_store_published(&mut self, resp: &SubmitStoreAppResponse) {
        self.phase = MiniAppReviewCardPhase::Published;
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
            MiniAppReviewCardPhase::AwaitingConsent => 236.0,
            MiniAppReviewCardPhase::Reviewing => 206.0,
            MiniAppReviewCardPhase::Published => 210.0,
            MiniAppReviewCardPhase::NeedsFixes => {
                (190.0 + (self.issues.len() as f32 * 44.0)).min(400.0)
            }
            MiniAppReviewCardPhase::Failed => 200.0,
            MiniAppReviewCardPhase::Cancelled => 136.0,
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
                tr_str(lang_id, "自动上架中…", "Publishing…")
            } else {
                tr_str(lang_id, "官方 AI 审核中…", "AI Reviewing…")
            },
            accent,
        ),
        MiniAppReviewCardPhase::Published => (
            Rgba { a: 0.48, ..succ },
            IconName::SelectCheck,
            succ,
            if card
                .store_status
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("pending_admin_review"))
            {
                tr_str(lang_id, "审核通过 · 待复核", "Approved · Pending Review")
            } else {
                tr_str(lang_id, "已审核并上架", "Published")
            },
            succ,
        ),
        MiniAppReviewCardPhase::NeedsFixes => (
            Rgba { a: 0.48, ..warn },
            IconName::ShieldMod,
            warn,
            tr_str(lang_id, "需要调整", "Needs Fixes"),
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
                                .child(if card.phase == MiniAppReviewCardPhase::Published {
                                    if card.store_status.as_deref().is_some_and(|s| {
                                        s.eq_ignore_ascii_case("pending_admin_review")
                                    }) {
                                        tr_str(
                                            lang_id,
                                            "已通过官方 AI 审核，等待人工复核",
                                            "Official AI Review Passed · Pending Admin Review",
                                        )
                                    } else {
                                        tr_str(
                                            lang_id,
                                            "已通过官方审核并自动上架",
                                            "Official Review Passed & Published",
                                        )
                                    }
                                } else {
                                    tr_str(
                                        lang_id,
                                        "Fabushi 官方 AI 审核与上架",
                                        "Fabushi Official AI Review & Publish",
                                    )
                                }),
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
                            MiniAppReviewCardPhase::AwaitingConsent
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
                .child(if card.auto_publish {
                    tr_str(
                        lang_id,
                        "授权后将在本机独立隔离执行官方 AI 审核，通过后自动上架 Fabushi 应用商店，无需其他操作。",
                        "Runs an isolated Official AI Review using your local AI quota and automatically publishes to the Fabushi App Store once approved.",
                    )
                } else {
                    tr_str(
                        lang_id,
                        "授权后将在本机独立隔离执行官方 AI 审核并签发审核证明。",
                        "Runs an isolated Official AI Review using your local AI quota and signs a review attestation.",
                    )
                });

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
                let primary_label = if card.auto_publish {
                    tr_str(
                        lang_id,
                        "授权本机 AI 额度并自动审核上架",
                        "Authorize Local AI & Auto-Publish",
                    )
                } else {
                    tr_str(lang_id, "授权本机 AI 额度并开始审核", "Authorize Local AI Review")
                };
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
                        format!("官方 AI 独立审核已通过（{score}/100）")
                    } else {
                        format!("Official AI Review passed ({score}/100)")
                    }
                } else {
                    tr_str(lang_id, "官方 AI 独立审核已完成", "Official AI Review completed")
                        .to_string()
                }
            } else if card.dimensions_completed > 0 {
                if is_zh {
                    format!("官方 AI 独立审核中（{}/6 项）…", card.dimensions_completed)
                } else {
                    format!(
                        "Official AI Review in progress ({}/6)…",
                        card.dimensions_completed
                    )
                }
            } else {
                tr_str(
                    lang_id,
                    "官方 AI 独立审核官正在审查…",
                    "Official AI Reviewer auditing…",
                )
                .to_string()
            };

            let mut steps = div()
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
                ));

            if card.auto_publish || card.is_publishing_step {
                steps = steps.child(render_step_row(
                    if card.is_publishing_step { "●" } else { "○" },
                    if card.is_publishing_step {
                        tr_str(
                            lang_id,
                            "正在自动上架至 Fabushi 应用商店…",
                            "Publishing to Fabushi App Store…",
                        )
                        .to_string()
                    } else {
                        tr_str(
                            lang_id,
                            "审核通过后自动上架应用商店",
                            "Auto-publish to App Store upon approval",
                        )
                        .to_string()
                    },
                    card.is_publishing_step,
                    false,
                    palette,
                ));
            }

            root = root.child(steps).when(!card.live_step_label.is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(card.live_step_label.clone()),
                )
            });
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
                            .child(tr_str(lang_id, "重新审核上架", "Start Review")),
                    ),
            );
        }
    }

    root.into_any_element()
}
