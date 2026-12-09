//! Unified MiniApp Submission Pipeline, SQLite Draft Persistence, and Value-Bound Quota Consent
//! (`fabushi_harness::apps::submission`).
//!
//! Single Layer-1 state machine driving both Chat Bots and Desktop Store Studio:
//! `Draft -> PreflightFailed | ReadyForReview -> AiReviewing -> ReviewChangesRequested | ReviewApproved -> Published | PendingAdminReview | ServerRejected | Unpublished`.
//!
//! Anti-spoofing invariant: `get_approved_submission_payload` reads ONLY the kernel-persisted
//! SQLite attestation matching the draft's `content_sha256` and independently re-verifies the
//! Ed25519 signature & rubric thresholds — LLM tool calls can never forge or inject a verdict.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use thiserror::Error;
use uuid::Uuid;

use super::category::normalize_miniapp_category;
use super::manifest::{
    AppDistributionKind, AppReviewBadgeSpec, AppSourceTrack, AppStoreListingSpec,
    FabushiAppManifestV1, ManifestError,
};
use super::package::{FappVerificationPolicy, PackageError};
use super::preflight::{
    PreflightAnalysis, PreflightError, PreflightReport, run_preflight_fapp,
    run_preflight_hosted_url,
};
use super::reviewer::{
    AppReviewAiDriver, LocalAiReviewAttestation, OFFICIAL_REVIEW_MAX_ATTESTATION_AGE_SECS,
    OFFICIAL_REVIEW_RUBRIC_VERSION, ReviewDecision, ReviewProgressEvent, ReviewerError,
    run_official_local_ai_review_with_progress, verify_review_attestation,
};
pub use super::submission_scaffold::{
    MiniAppScaffoldRequest, MiniAppTemplateKind, ScaffoldedMiniAppProject,
    default_miniapp_studio_root, pack_miniapp_project_for_preview, pack_miniapp_project_for_store,
    scaffold_miniapp_project,
};
pub use super::submission_store::SubmissionDraftStore;
use super::web_inspect::WebsiteInspectionReport;
use crate::security::approval::{ApprovalCheckResult, ApprovalLedger, canonical_args_sha256};
use crate::storage::{FabushiStateDb, StorageError};

/// ApprovalLedger tool identifier for explicit single-use AI review quota consent.
pub const REVIEW_CONSENT_TOOL_NAME: &str = "miniapp.official_ai_review";

/// Lifecycle states for a MiniApp submission draft persisted in `FabushiStateDb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubmissionStatus {
    Draft,
    PreflightFailed,
    ReadyForReview,
    AiReviewing,
    ReviewChangesRequested,
    ReviewApproved,
    Published,
    PendingAdminReview,
    ServerRejected,
    Unpublished,
}

impl SubmissionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::PreflightFailed => "preflightFailed",
            Self::ReadyForReview => "readyForReview",
            Self::AiReviewing => "aiReviewing",
            Self::ReviewChangesRequested => "reviewChangesRequested",
            Self::ReviewApproved => "reviewApproved",
            Self::Published => "published",
            Self::PendingAdminReview => "pendingAdminReview",
            Self::ServerRejected => "serverRejected",
            Self::Unpublished => "unpublished",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "draft" => Some(Self::Draft),
            "preflightFailed" => Some(Self::PreflightFailed),
            "readyForReview" => Some(Self::ReadyForReview),
            "aiReviewing" => Some(Self::AiReviewing),
            "reviewChangesRequested" => Some(Self::ReviewChangesRequested),
            "reviewApproved" => Some(Self::ReviewApproved),
            "published" => Some(Self::Published),
            "pendingAdminReview" => Some(Self::PendingAdminReview),
            "serverRejected" => Some(Self::ServerRejected),
            "unpublished" => Some(Self::Unpublished),
            _ => None,
        }
    }
}

/// Errors produced by [`SubmissionDraftStore`] and [`SubmissionService`].
#[derive(Debug, Error)]
pub enum SubmissionError {
    #[error("invalid submission input: {0}")]
    InvalidInput(String),
    #[error("workspace confinement violation: {0}")]
    WorkspaceConfinement(String),
    #[error("submission draft `{draft_id}` not found")]
    DraftNotFound { draft_id: String },
    #[error("draft `{draft_id}` is in status `{status:?}` and cannot execute `{action}`")]
    InvalidDraftState {
        draft_id: String,
        status: SubmissionStatus,
        action: &'static str,
    },
    #[error("draft `{draft_id}` has failing Stage-1 preflight ({blocker_count} blocker(s))")]
    PreflightBlocked {
        draft_id: String,
        blocker_count: usize,
    },
    #[error("explicit user ApproveOnce consent is required for draft `{draft_id}` (argsSha256={args_sha256})")]
    ConsentRequired {
        draft_id: String,
        args_sha256: String,
    },
    #[error("content SHA-256 mismatch for draft `{draft_id}`: artifact changed after preparation")]
    ContentHashMismatch { draft_id: String },
    #[error("draft `{draft_id}` does not have a verified approved official AI review attestation")]
    NotApproved { draft_id: String },
    #[error("manifest error: {0}")]
    Manifest(#[from] ManifestError),
    #[error("package error: {0}")]
    Package(#[from] PackageError),
    #[error("preflight error: {0}")]
    Preflight(#[from] PreflightError),
    #[error("reviewer error: {0}")]
    Reviewer(#[from] ReviewerError),
    #[error("state database error: {0}")]
    Storage(#[from] StorageError),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Optional metadata overrides applied when preparing a Track A website submission draft.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebsiteDraftOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy_disclosure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
}

/// Value-bound quota consent challenge surfaced to the user before running Official Local AI Review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewConsentChallenge {
    pub draft_id: String,
    pub session_id: String,
    pub content_sha256: String,
    pub rubric_version: String,
    pub args_sha256: String,
    pub estimated_input_tokens: u32,
    pub estimated_output_tokens: u32,
    pub prompt_summary: String,
}

/// Durable submission draft record persisted in `FabushiStateDb.fabushi_app_submission_drafts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionDraft {
    pub draft_id: String,
    pub app_id: String,
    pub slug: String,
    pub distribution_kind: AppDistributionKind,
    pub source_track: AppSourceTrack,
    pub status: SubmissionStatus,
    pub manifest: FabushiAppManifestV1,
    pub content_sha256: String,
    pub preflight_report: PreflightReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attestation: Option<LocalAiReviewAttestation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website_inspection: Option<WebsiteInspectionReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fapp_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_submission_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Verified, kernel-sourced submission payload ready to upload to `POST /api/v1/fabushi/apps/submissions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovedSubmissionPayload {
    pub draft_id: String,
    pub app_id: String,
    pub slug: String,
    pub distribution_kind: AppDistributionKind,
    pub source_track: AppSourceTrack,
    pub manifest: FabushiAppManifestV1,
    pub content_sha256: String,
    pub preflight_report: PreflightReport,
    pub attestation: LocalAiReviewAttestation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fapp_path: Option<PathBuf>,
}

/// High-level Layer-1 MiniApp submission orchestrator enforcing Stage-1 preflight,
/// value-bound `ApproveOnce` quota consent, isolated Official AI Review, and tamper-resistant handoff.
#[derive(Clone)]
pub struct SubmissionService {
    store: SubmissionDraftStore,
    approvals: Arc<ApprovalLedger>,
}

impl SubmissionService {
    pub fn new(db: Arc<FabushiStateDb>, approvals: Arc<ApprovalLedger>) -> Self {
        Self {
            store: SubmissionDraftStore::new(db),
            approvals,
        }
    }

    pub fn store(&self) -> &SubmissionDraftStore {
        &self.store
    }

    pub fn approvals(&self) -> &Arc<ApprovalLedger> {
        &self.approvals
    }

    /// Prepares a Track A (`hostedUrl`) draft from a [`WebsiteInspectionReport`] and runs Stage-1 preflight.
    pub fn prepare_website_draft(
        &self,
        inspection: &WebsiteInspectionReport,
        overrides: Option<WebsiteDraftOverrides>,
    ) -> Result<SubmissionDraft, SubmissionError> {
        let mut manifest = inspection.suggested_manifest.clone();
        if let Some(ov) = overrides {
            apply_website_overrides(&mut manifest, ov);
        }
        manifest.category = normalize_miniapp_category(&manifest.category);
        let analysis = run_preflight_hosted_url(&manifest, Some(inspection))?;
        let now_ms = Utc::now().timestamp_millis();
        let status = if analysis.report.passed {
            SubmissionStatus::ReadyForReview
        } else {
            SubmissionStatus::PreflightFailed
        };
        let draft = SubmissionDraft {
            draft_id: format!("draft-{}", Uuid::new_v4().simple()),
            app_id: manifest.id.clone(),
            slug: manifest.slug.clone(),
            distribution_kind: AppDistributionKind::HostedUrl,
            source_track: manifest
                .listing
                .as_ref()
                .map_or(AppSourceTrack::ThirdPartyUrl, |l| l.source_track),
            status,
            manifest,
            content_sha256: analysis.report.content_sha256.clone(),
            preflight_report: analysis.report,
            attestation: None,
            website_inspection: Some(inspection.clone()),
            project_dir: None,
            fapp_path: None,
            server_submission_id: None,
            last_error: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        self.store.upsert(&draft)?;
        Ok(draft)
    }

    /// Prepares a Track B (`fappBundle`) draft from verified `.fapp` bytes and runs Stage-1 preflight.
    pub fn prepare_fapp_draft(
        &self,
        fapp_bytes: &[u8],
        project_dir: Option<PathBuf>,
        fapp_path: Option<PathBuf>,
        source_track: AppSourceTrack,
        policy: &FappVerificationPolicy,
    ) -> Result<SubmissionDraft, SubmissionError> {
        let analysis = run_preflight_fapp(fapp_bytes, policy)?;
        let now_ms = Utc::now().timestamp_millis();
        let status = if analysis.report.passed {
            SubmissionStatus::ReadyForReview
        } else {
            SubmissionStatus::PreflightFailed
        };
        let mut manifest = analysis.manifest;
        let listing = manifest
            .listing
            .get_or_insert_with(AppStoreListingSpec::default);
        listing.source_track = source_track;

        let draft = SubmissionDraft {
            draft_id: format!("draft-{}", Uuid::new_v4().simple()),
            app_id: manifest.id.clone(),
            slug: manifest.slug.clone(),
            distribution_kind: AppDistributionKind::FappBundle,
            source_track,
            status,
            manifest,
            content_sha256: analysis.report.content_sha256.clone(),
            preflight_report: analysis.report,
            attestation: None,
            website_inspection: None,
            project_dir,
            fapp_path,
            server_submission_id: None,
            last_error: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        self.store.upsert(&draft)?;
        Ok(draft)
    }

    /// Recovers a draft stuck in `AiReviewing` (e.g., after an app restart or cancelled task)
    /// back to `ReadyForReview` (or `PreflightFailed`), preserving idempotency for other states.
    pub fn recover_interrupted_review(
        &self,
        draft_id: &str,
    ) -> Result<SubmissionDraft, SubmissionError> {
        let mut draft = self.require_draft(draft_id)?;
        if draft.status == SubmissionStatus::AiReviewing {
            draft.status = if draft.preflight_report.passed {
                SubmissionStatus::ReadyForReview
            } else {
                SubmissionStatus::PreflightFailed
            };
            draft.last_error = None;
            draft.updated_at_ms = Utc::now().timestamp_millis();
            self.store.upsert(&draft)?;
        }
        Ok(draft)
    }

    /// Updates metadata overrides on an existing Track A (`hostedUrl`) draft in-place, re-runs
    /// Stage-1 preflight, recomputes `content_sha256`, clears any stale attestation/review badge,
    /// and forces fresh explicit user consent before the next Official AI Review.
    pub fn update_website_draft_overrides(
        &self,
        draft_id: &str,
        overrides: WebsiteDraftOverrides,
        live_inspection: Option<&WebsiteInspectionReport>,
    ) -> Result<SubmissionDraft, SubmissionError> {
        let mut draft = self.require_draft(draft_id)?;
        if draft.distribution_kind != AppDistributionKind::HostedUrl {
            return Err(SubmissionError::InvalidInput(format!(
                "draft `{draft_id}` is not a hostedUrl website submission"
            )));
        }
        if matches!(
            draft.status,
            SubmissionStatus::Published | SubmissionStatus::PendingAdminReview
        ) {
            return Err(SubmissionError::InvalidDraftState {
                draft_id: draft.draft_id,
                status: draft.status,
                action: "update_website_draft_overrides",
            });
        }

        apply_website_overrides(&mut draft.manifest, overrides);
        if let Some(listing) = draft.manifest.listing.as_mut() {
            listing.review_badge = None;
        }
        let effective_inspection = live_inspection.or(draft.website_inspection.as_ref());
        let analysis = run_preflight_hosted_url(&draft.manifest, effective_inspection)?;

        if let Some(fresh) = live_inspection {
            draft.website_inspection = Some(fresh.clone());
        }
        draft.content_sha256 = analysis.report.content_sha256.clone();
        draft.status = if analysis.report.passed {
            SubmissionStatus::ReadyForReview
        } else {
            SubmissionStatus::PreflightFailed
        };
        draft.preflight_report = analysis.report;
        draft.attestation = None;
        draft.last_error = None;
        draft.updated_at_ms = Utc::now().timestamp_millis();
        self.store.upsert(&draft)?;
        Ok(draft)
    }

    /// Issues a deterministic, value-bound quota consent challenge for running Official AI Review on `draft_id`.
    pub fn issue_review_consent_request(
        &self,
        session_id: &str,
        draft_id: &str,
    ) -> Result<ReviewConsentChallenge, SubmissionError> {
        let mut draft = self.require_draft(draft_id)?;
        if draft.status == SubmissionStatus::AiReviewing {
            draft = self.recover_interrupted_review(&draft.draft_id)?;
        }
        if !draft.preflight_report.passed {
            return Err(SubmissionError::PreflightBlocked {
                draft_id: draft.draft_id,
                blocker_count: draft.preflight_report.blockers.len().max(1),
            });
        }
        if !matches!(
            draft.status,
            SubmissionStatus::ReadyForReview | SubmissionStatus::ReviewChangesRequested
        ) {
            return Err(SubmissionError::InvalidDraftState {
                draft_id: draft.draft_id,
                status: draft.status,
                action: "issue_review_consent_request",
            });
        }
        let consent_args = build_review_consent_args(&draft.draft_id, &draft.content_sha256);
        let args_sha256 = canonical_args_sha256(&consent_args);
        let prompt_summary = format!(
            "Approve one isolated Official Fabushi AI Review ({}) for `{}` (`{}`) using your configured AI provider (~{} input / ~{} output tokens).",
            OFFICIAL_REVIEW_RUBRIC_VERSION,
            draft.manifest.name,
            draft.app_id,
            draft.preflight_report.estimated_input_tokens,
            draft.preflight_report.estimated_output_tokens,
        );
        Ok(ReviewConsentChallenge {
            draft_id: draft.draft_id,
            session_id: session_id.to_string(),
            content_sha256: draft.content_sha256,
            rubric_version: OFFICIAL_REVIEW_RUBRIC_VERSION.to_string(),
            args_sha256,
            estimated_input_tokens: draft.preflight_report.estimated_input_tokens,
            estimated_output_tokens: draft.preflight_report.estimated_output_tokens,
            prompt_summary,
        })
    }

    /// Records explicit single-use `ApproveOnce` user consent bound strictly to `(draft_id, content_sha256, rubric_version)`.
    pub fn confirm_review_consent(
        &self,
        session_id: &str,
        draft_id: &str,
        expected_content_sha256: &str,
    ) -> Result<String, SubmissionError> {
        let draft = self.require_draft(draft_id)?;
        if !draft.preflight_report.passed {
            return Err(SubmissionError::PreflightBlocked {
                draft_id: draft.draft_id,
                blocker_count: draft.preflight_report.blockers.len().max(1),
            });
        }
        if !ct_eq_str(&draft.content_sha256, expected_content_sha256) {
            return Err(SubmissionError::ContentHashMismatch {
                draft_id: draft.draft_id,
            });
        }
        let consent_args = build_review_consent_args(&draft.draft_id, &draft.content_sha256);
        let digest = self
            .approvals
            .grant_once(session_id, REVIEW_CONSENT_TOOL_NAME, &consent_args);
        Ok(digest)
    }

    /// Consumes value-bound `ApproveOnce` consent, executes the isolated Official Local AI Reviewer Bot,
    /// signs the Ed25519 attestation, and persists the updated draft state in SQLite.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_official_review_for_draft(
        &self,
        session_id: &str,
        draft_id: &str,
        driver: &dyn AppReviewAiDriver,
        signing_key: &SigningKey,
        client_version: &str,
        fapp_bytes: Option<&[u8]>,
        policy: Option<&FappVerificationPolicy>,
        live_inspection: Option<&WebsiteInspectionReport>,
    ) -> Result<SubmissionDraft, SubmissionError> {
        self.run_official_review_for_draft_with_progress(
            session_id,
            draft_id,
            driver,
            signing_key,
            client_version,
            fapp_bytes,
            policy,
            live_inspection,
            |_| {},
        )
        .await
    }

    /// Same as [`Self::run_official_review_for_draft`], forwarding live [`ReviewProgressEvent`]
    /// notifications (such as [`ReviewProgressEvent::RepairRetryStarted`]) to `on_progress`.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_official_review_for_draft_with_progress<F>(
        &self,
        session_id: &str,
        draft_id: &str,
        driver: &dyn AppReviewAiDriver,
        signing_key: &SigningKey,
        client_version: &str,
        fapp_bytes: Option<&[u8]>,
        policy: Option<&FappVerificationPolicy>,
        live_inspection: Option<&WebsiteInspectionReport>,
        on_progress: F,
    ) -> Result<SubmissionDraft, SubmissionError>
    where
        F: FnMut(ReviewProgressEvent) + Send,
    {
        let mut draft = self.require_draft(draft_id)?;
        if draft.status == SubmissionStatus::AiReviewing {
            draft = self.recover_interrupted_review(&draft.draft_id)?;
        }
        if !draft.preflight_report.passed {
            return Err(SubmissionError::PreflightBlocked {
                draft_id: draft.draft_id,
                blocker_count: draft.preflight_report.blockers.len().max(1),
            });
        }
        if !matches!(
            draft.status,
            SubmissionStatus::ReadyForReview | SubmissionStatus::ReviewChangesRequested
        ) {
            return Err(SubmissionError::InvalidDraftState {
                draft_id: draft.draft_id,
                status: draft.status,
                action: "run_official_review_for_draft",
            });
        }

        // Recompute Stage-1 PreflightAnalysis so excerpts are fresh and artifact tampering is detected.
        let analysis: PreflightAnalysis = match draft.distribution_kind {
            AppDistributionKind::FappBundle => {
                let bytes = fapp_bytes.ok_or_else(|| {
                    SubmissionError::InvalidInput(
                        "fapp_bytes must be supplied when reviewing a fappBundle draft".to_string(),
                    )
                })?;
                let default_policy = FappVerificationPolicy::default()
                    .allow_self_signed_community(true);
                run_preflight_fapp(bytes, policy.unwrap_or(&default_policy))?
            }
            AppDistributionKind::HostedUrl => {
                let effective_inspection = live_inspection.or(draft.website_inspection.as_ref());
                let res = run_preflight_hosted_url(&draft.manifest, effective_inspection)?;
                if let Some(fresh) = live_inspection {
                    draft.website_inspection = Some(fresh.clone());
                }
                res
            }
        };

        if !ct_eq_str(&analysis.report.content_sha256, &draft.content_sha256) {
            return Err(SubmissionError::ContentHashMismatch {
                draft_id: draft.draft_id,
            });
        }
        if !analysis.report.passed {
            draft.status = SubmissionStatus::PreflightFailed;
            draft.preflight_report = analysis.report;
            draft.updated_at_ms = Utc::now().timestamp_millis();
            self.store.upsert(&draft)?;
            return Err(SubmissionError::PreflightBlocked {
                draft_id: draft.draft_id,
                blocker_count: draft.preflight_report.blockers.len().max(1),
            });
        }

        // Atomically consume single-use ApproveOnce consent bound to (draft_id, content_sha256, rubric_version).
        let consent_args = build_review_consent_args(&draft.draft_id, &draft.content_sha256);
        match self.approvals.check_and_consume(
            session_id,
            REVIEW_CONSENT_TOOL_NAME,
            &consent_args,
            None,
        ) {
            ApprovalCheckResult::ApprovedOnceConsumed { .. } => {}
            ApprovalCheckResult::RequiresApproval { args_sha256, .. } => {
                return Err(SubmissionError::ConsentRequired {
                    draft_id: draft.draft_id,
                    args_sha256,
                });
            }
            _ => {
                // Only strict single-use ApproveOnce consent is valid for AI quota spend.
                return Err(SubmissionError::ConsentRequired {
                    draft_id: draft.draft_id,
                    args_sha256: canonical_args_sha256(&consent_args),
                });
            }
        }

        draft.status = SubmissionStatus::AiReviewing;
        draft.last_error = None;
        draft.updated_at_ms = Utc::now().timestamp_millis();
        self.store.upsert(&draft)?;

        match run_official_local_ai_review_with_progress(
            driver,
            &draft.manifest,
            &analysis,
            signing_key,
            client_version,
            on_progress,
        )
        .await
        {
            Ok(attestation) => {
                let approved = attestation.verdict.decision == ReviewDecision::Approve;
                draft.preflight_report = analysis.report;
                draft.status = if approved {
                    let listing = draft
                        .manifest
                        .listing
                        .get_or_insert_with(AppStoreListingSpec::default);
                    listing.review_badge = Some(AppReviewBadgeSpec {
                        rubric_version: attestation.rubric_version.clone(),
                        overall_score: attestation.verdict.overall_score,
                        reviewed_at: attestation.reviewed_at.clone(),
                        reviewer_model: attestation.model_id.clone(),
                    });
                    SubmissionStatus::ReviewApproved
                } else {
                    SubmissionStatus::ReviewChangesRequested
                };
                draft.attestation = Some(attestation);
                draft.last_error = None;
                draft.updated_at_ms = Utc::now().timestamp_millis();
                self.store.upsert(&draft)?;
                Ok(draft)
            }
            Err(err) => {
                draft.status = SubmissionStatus::ReadyForReview;
                draft.last_error = Some(err.to_string());
                draft.updated_at_ms = Utc::now().timestamp_millis();
                self.store.upsert(&draft)?;
                Err(SubmissionError::Reviewer(err))
            }
        }
    }

    /// Returns a verified submission payload read strictly from kernel-persisted SQLite state.
    ///
    /// Never accepts caller/LLM-supplied verdicts; re-verifies the Ed25519 attestation signature,
    /// freshness window, rubric hash, `content_sha256`, and approval thresholds before returning.
    pub fn get_approved_submission_payload(
        &self,
        draft_id: &str,
    ) -> Result<ApprovedSubmissionPayload, SubmissionError> {
        let draft = self.require_draft(draft_id)?;
        if draft.status != SubmissionStatus::ReviewApproved || !draft.preflight_report.passed {
            return Err(SubmissionError::NotApproved {
                draft_id: draft.draft_id,
            });
        }
        let attestation = draft
            .attestation
            .ok_or_else(|| SubmissionError::NotApproved {
                draft_id: draft.draft_id.clone(),
            })?;
        if attestation.verdict.decision != ReviewDecision::Approve {
            return Err(SubmissionError::NotApproved {
                draft_id: draft.draft_id,
            });
        }
        verify_review_attestation(
            &attestation,
            &draft.content_sha256,
            Some(OFFICIAL_REVIEW_MAX_ATTESTATION_AGE_SECS),
        )?;

        Ok(ApprovedSubmissionPayload {
            draft_id: draft.draft_id,
            app_id: draft.app_id,
            slug: draft.slug,
            distribution_kind: draft.distribution_kind,
            source_track: draft.source_track,
            manifest: draft.manifest,
            content_sha256: draft.content_sha256,
            preflight_report: draft.preflight_report,
            attestation,
            fapp_path: draft.fapp_path,
        })
    }

    /// Updates a draft with the server's final submission outcome (`Published`, `PendingAdminReview`, `ServerRejected`, `Unpublished`).
    pub fn mark_submission_outcome(
        &self,
        draft_id: &str,
        status: SubmissionStatus,
        server_submission_id: Option<String>,
        note: Option<String>,
    ) -> Result<SubmissionDraft, SubmissionError> {
        let mut draft = self.require_draft(draft_id)?;
        draft.status = status;
        if let Some(sub_id) = server_submission_id {
            draft.server_submission_id = Some(sub_id);
        }
        draft.last_error = note;
        draft.updated_at_ms = Utc::now().timestamp_millis();
        self.store.upsert(&draft)?;
        Ok(draft)
    }

    fn require_draft(&self, draft_id: &str) -> Result<SubmissionDraft, SubmissionError> {
        self.store
            .get(draft_id)?
            .ok_or_else(|| SubmissionError::DraftNotFound {
                draft_id: draft_id.to_string(),
            })
    }
}

fn build_review_consent_args(draft_id: &str, content_sha256: &str) -> serde_json::Value {
    serde_json::json!({
        "draftId": draft_id,
        "contentSha256": content_sha256,
        "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
    })
}

fn apply_website_overrides(manifest: &mut FabushiAppManifestV1, ov: WebsiteDraftOverrides) {
    if let Some(name) = ov.name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        manifest.name = name;
    }
    if let Some(desc) = ov
        .description
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        manifest.description = desc;
    }
    if let Some(cat) = ov.category.filter(|s| !s.trim().is_empty()) {
        manifest.category = normalize_miniapp_category(&cat);
    }
    let listing = manifest
        .listing
        .get_or_insert_with(AppStoreListingSpec::default);
    if let Some(tagline) = ov.tagline {
        let t = tagline.trim().to_string();
        listing.tagline = (!t.is_empty()).then_some(t);
    }
    if let Some(tags) = ov.tags {
        listing.tags = tags;
    }
    if let Some(privacy) = ov.privacy_disclosure {
        let p = privacy.trim().to_string();
        listing.privacy_disclosure = (!p.is_empty()).then_some(p);
    }
    if let Some(notes) = ov.release_notes {
        let n = notes.trim().to_string();
        listing.release_notes = (!n.is_empty()).then_some(n);
    }
}

fn ct_eq_str(a: &str, b: &str) -> bool {
    let al = a.trim().to_ascii_lowercase();
    let bl = b.trim().to_ascii_lowercase();
    al.len() == bl.len() && bool::from(al.as_bytes().ct_eq(bl.as_bytes()))
}
