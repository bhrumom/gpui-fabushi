//! Consented Session Teleport Coordinator (`TeleportCoordinator`).
//!
//! Enforces a non-invertible trust boundary between untrusted LLM proposals and host-authorized
//! state transfer into an isolated `fabushi-guestd` sandbox:
//! 1. **Propose (`prepare_manifest`)**: The LLM (or user UI) may ONLY construct an inspectable
//!    [`TeleportManifestDto`] where EVERY item has `default_selected = false` and every sensitive
//!    item (`BrowserProfile`, `CredentialSecret`, or sensitive path/filename match) is flagged
//!    `sensitive = true`. Zero Keyring or cookie reads ever happen during proposal.
//! 2. **Consent (`mint_host_approval`)**: Only trusted host UI code may mint a
//!    [`TeleportApprovalDto`] after explicit user checkbox confirmation, binding a single-use
//!    value-bound grant in [`ApprovalLedger`] to exact `(session_id, manifest_id, target_sandbox_id,
//!    approved_item_ids, acknowledged_sensitive_ids, sha256_digest)`.
//! 3. **Execute (`execute_teleport`)**: Verifies the host-stored manifest, rejects any
//!    unacknowledged sensitive item, verifies the archive's SHA-256 digest in constant time,
//!    atomically consumes the single-use `ApprovalLedger` grant (refusing replay and refusing
//!    session-wide generalization), and ships the bounded archive strictly over loopback
//!    `127.0.0.1` to `POST /api/v1/guest/teleport/import` with per-sandbox Bearer authentication.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Component, Path};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use chrono::Utc;
use flate2::Compression;
use flate2::write::GzEncoder;
use gpui_telegram_proto::computer_contracts::{
    TeleportApprovalDto, TeleportItemKind, TeleportManifestDto, TeleportManifestItemDto,
    TeleportTransferResultDto, TeleportTransferStatus,
};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;
use uuid::Uuid;

use super::sandbox_guest::GUESTD_TELEPORT_IMPORT_PATH;
use super::vm_sandbox::{
    LocalSandboxManager, SandboxError, SandboxReadinessProbe, validate_sandbox_name,
};
use super::vm_sandbox_runtime::{
    MAX_GUESTD_HTTP_RESPONSE_BYTES, build_loopback_guestd_client, redact_sandbox_secret,
};
use crate::engine::p0::bounded_diag_snippet;
use crate::security::approval::{ApprovalCheckResult, ApprovalLedger};
use crate::security::http_client::read_body_bounded;

/// Canonical `ApprovalLedger` tool identifier for single-use value-bound Teleport approvals.
pub const TELEPORT_APPROVAL_TOOL_NAME: &str = "fabushi_teleport_execute";
/// Hard cap on Teleport archive payload bytes (32 MiB, matching `fabushi-guestd`).
pub const MAX_TELEPORT_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum number of candidate items in a single [`TeleportManifestDto`].
pub const MAX_TELEPORT_MANIFEST_ITEMS: usize = 128;
/// Maximum number of pending manifests retained in host memory before FIFO eviction.
pub const MAX_PENDING_TELEPORT_MANIFESTS: usize = 64;
/// Maximum lifetime of an unconsumed Teleport manifest (30 minutes).
pub const TELEPORT_MANIFEST_TTL_MS: i64 = 30 * 60 * 1000;
const TELEPORT_HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Candidate item proposed for inclusion in an inspectable [`TeleportManifestDto`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeleportCandidateInput {
    pub kind: TeleportItemKind,
    pub label: String,
    pub path_hint: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub sensitive_hint: bool,
}

/// Untrusted proposal input accepted by [`TeleportCoordinator::prepare_manifest`].
///
/// Deliberately contains NO `approved`, `selected`, `bypass`, or `token` fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeleportManifestProposalRequest {
    pub source_app: String,
    pub target_sandbox_id: String,
    pub candidates: Vec<TeleportCandidateInput>,
}

/// Errors emitted by [`TeleportCoordinator`] (all fail-closed).
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TeleportError {
    #[error("invalid teleport proposal: {0}")]
    InvalidProposal(String),
    #[error("teleport manifest `{manifest_id}` not found or already consumed")]
    UnknownManifest { manifest_id: String },
    #[error("teleport manifest `{manifest_id}` has expired; prepare a fresh manifest")]
    ManifestExpired { manifest_id: String },
    #[error("teleport approval validation failed: {0}")]
    ApprovalRejected(String),
    #[error("teleport execution requires an unconsumed single-use value-bound ApprovalLedger grant (args_sha256={args_sha256})")]
    SingleUseApprovalRequired { args_sha256: String },
    #[error("teleport archive SHA-256 mismatch: expected `{expected}`, computed `{actual}`")]
    DigestMismatch { expected: String, actual: String },
    #[error("teleport archive size ({size_bytes} bytes) is invalid or exceeds {max_bytes} bytes")]
    InvalidArchiveSize { size_bytes: usize, max_bytes: usize },
    #[error("teleport manifest `{manifest_id}` is already being executed concurrently")]
    TransferInProgress { manifest_id: String },
    #[error("sandbox error during teleport: {0}")]
    Sandbox(String),
    #[error("guestd teleport import failed: {0}")]
    GuestImportFailed(String),
}

impl From<SandboxError> for TeleportError {
    fn from(err: SandboxError) -> Self {
        Self::Sandbox(err.to_string())
    }
}

const MAX_CONSUMED_TELEPORT_MANIFESTS: usize = 256;

#[derive(Debug, Clone, Default)]
struct PendingManifestStore {
    order: VecDeque<String>,
    entries: HashMap<String, TeleportManifestDto>,
    in_flight: HashSet<String>,
    consumed_order: VecDeque<String>,
    consumed_set: HashSet<String>,
}

struct InFlightTeleportGuard<'a> {
    store: &'a RwLock<PendingManifestStore>,
    manifest_id: String,
    committed: bool,
}

impl<'a> InFlightTeleportGuard<'a> {
    fn commit(mut self) {
        self.committed = true;
        let mut guard = self.store.write();
        guard.in_flight.remove(&self.manifest_id);
        guard.entries.remove(&self.manifest_id);
        guard.order.retain(|id| id != &self.manifest_id);
        if guard.consumed_set.insert(self.manifest_id.clone()) {
            while guard.consumed_order.len() >= MAX_CONSUMED_TELEPORT_MANIFESTS {
                if let Some(evicted) = guard.consumed_order.pop_front() {
                    guard.consumed_set.remove(&evicted);
                } else {
                    break;
                }
            }
            guard.consumed_order.push_back(self.manifest_id.clone());
        }
    }
}

impl Drop for InFlightTeleportGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.store.write().in_flight.remove(&self.manifest_id);
        }
    }
}

/// Host-authoritative coordinator governing Consented Session Teleport.
pub struct TeleportCoordinator {
    approvals: Arc<ApprovalLedger>,
    pending: RwLock<PendingManifestStore>,
}

impl TeleportCoordinator {
    /// Creates a new coordinator backed by the shared [`ApprovalLedger`].
    pub fn new(approvals: Arc<ApprovalLedger>) -> Self {
        Self {
            approvals,
            pending: RwLock::new(PendingManifestStore::default()),
        }
    }

    /// Returns the shared [`ApprovalLedger`].
    pub fn approvals(&self) -> &Arc<ApprovalLedger> {
        &self.approvals
    }

    /// Computes lowercase hex SHA-256 digest of `bytes`.
    pub fn sha256_hex(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    /// Builds the canonical [`ApprovalLedger`] argument object binding a single-use approval
    /// strictly to `(manifest_id, target_sandbox_id, sorted approved_item_ids, sorted
    /// acknowledged_sensitive_ids, lowercase sha256_digest)`.
    pub fn build_approval_ledger_args(
        manifest_id: &str,
        target_sandbox_id: &str,
        approved_item_ids: &[String],
        acknowledged_sensitive_ids: &[String],
        sha256_digest: &str,
    ) -> Value {
        let approved_sorted: Vec<&str> = approved_item_ids
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let ack_sorted: Vec<&str> = acknowledged_sensitive_ids
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        json!({
            "manifest_id": manifest_id.trim(),
            "target_sandbox_id": target_sandbox_id.trim(),
            "approved_item_ids": approved_sorted,
            "acknowledged_sensitive_ids": ack_sorted,
            "sha256_digest": sha256_digest.trim().to_ascii_lowercase(),
        })
    }

    /// Proposes an inspectable [`TeleportManifestDto`] where EVERY item is guaranteed to have
    /// `default_selected = false` and sensitive items are strictly flagged.
    ///
    /// Safe to expose to LLM tools (`computer_teleport_prepare`): performs ZERO secret reads,
    /// ZERO file copying, and NEVER approves or executes any transfer.
    pub fn prepare_manifest(
        &self,
        req: TeleportManifestProposalRequest,
    ) -> Result<TeleportManifestDto, TeleportError> {
        let source_app = req.source_app.trim();
        if source_app.is_empty() || source_app.len() > 128 || source_app.chars().any(char::is_control)
        {
            return Err(TeleportError::InvalidProposal(
                "source_app must be 1..=128 non-control characters".to_string(),
            ));
        }
        let target_sandbox_id = req.target_sandbox_id.trim();
        validate_sandbox_name(target_sandbox_id)
            .map_err(|err| TeleportError::InvalidProposal(err.to_string()))?;

        if req.candidates.is_empty() {
            return Err(TeleportError::InvalidProposal(
                "teleport proposal must include at least one candidate item".to_string(),
            ));
        }
        if req.candidates.len() > MAX_TELEPORT_MANIFEST_ITEMS {
            return Err(TeleportError::InvalidProposal(format!(
                "teleport proposal has {} items, exceeding maximum {MAX_TELEPORT_MANIFEST_ITEMS}",
                req.candidates.len()
            )));
        }

        let mut items = Vec::with_capacity(req.candidates.len());
        for (idx, cand) in req.candidates.iter().enumerate() {
            let label = cand.label.trim();
            let path_hint = cand.path_hint.trim();
            if label.is_empty() || label.len() > 256 || label.chars().any(char::is_control) {
                return Err(TeleportError::InvalidProposal(format!(
                    "candidate #{idx} has invalid label"
                )));
            }
            if path_hint.is_empty()
                || path_hint.len() > 512
                || path_hint.chars().any(char::is_control)
                || path_hint.contains('\0')
                || has_parent_dir_segment(path_hint)
            {
                return Err(TeleportError::InvalidProposal(format!(
                    "candidate #{idx} path_hint `{path_hint}` is invalid or contains parent traversal"
                )));
            }

            let sensitive = cand.sensitive_hint
                || cand.kind.is_inherently_sensitive()
                || is_sensitive_teleport_path(path_hint)
                || is_sensitive_teleport_path(label);
            let item_id = format!("tp_item_{}", idx + 1);
            let item = TeleportManifestItemDto::new(
                item_id,
                cand.kind,
                label,
                path_hint,
                cand.size_bytes.unwrap_or(0),
                sensitive,
            );
            item.validate().map_err(TeleportError::InvalidProposal)?;
            items.push(item);
        }

        let manifest_id = format!("tp_{}", Uuid::new_v4().simple());
        let manifest = TeleportManifestDto {
            manifest_id: manifest_id.clone(),
            source_app: source_app.to_string(),
            target_sandbox_id: target_sandbox_id.to_string(),
            items,
            created_at_ms: Utc::now().timestamp_millis(),
        };
        manifest.validate().map_err(TeleportError::InvalidProposal)?;

        let mut guard = self.pending.write();
        while guard.order.len() >= MAX_PENDING_TELEPORT_MANIFESTS {
            if let Some(evicted) = guard.order.pop_front() {
                guard.entries.remove(&evicted);
            } else {
                break;
            }
        }
        guard.order.push_back(manifest_id.clone());
        guard.entries.insert(manifest_id, manifest.clone());
        Ok(manifest)
    }

    /// Retrieves a pending host-stored [`TeleportManifestDto`] by ID.
    pub fn get_pending_manifest(&self, manifest_id: &str) -> Option<TeleportManifestDto> {
        self.pending.read().entries.get(manifest_id.trim()).cloned()
    }

    /// Lists all pending unconsumed manifests (newest first) for Desktop consent UI inspection.
    pub fn list_pending_manifests(&self) -> Vec<TeleportManifestDto> {
        let guard = self.pending.read();
        guard
            .order
            .iter()
            .rev()
            .filter_map(|id| guard.entries.get(id).cloned())
            .collect()
    }

    /// Host-trusted consent minting step invoked ONLY by Desktop UI / Host confirmation handlers.
    ///
    /// Validates every selected item and sensitive acknowledgement against the host-stored manifest,
    /// hashes `archive_bytes` with SHA-256, and registers an exact single-use grant in
    /// [`ApprovalLedger`]. NEVER expose this function to untrusted LLM tools.
    pub fn mint_host_approval(
        &self,
        session_id: &str,
        manifest_id: &str,
        approved_item_ids: Vec<String>,
        acknowledged_sensitive_ids: Vec<String>,
        archive_bytes: &[u8],
    ) -> Result<TeleportApprovalDto, TeleportError> {
        let session_clean = session_id.trim();
        if session_clean.is_empty() {
            return Err(TeleportError::ApprovalRejected(
                "session_id must not be empty".to_string(),
            ));
        }
        validate_archive_size(archive_bytes)?;

        let manifest = self.load_fresh_manifest(manifest_id)?;
        let digest = Self::sha256_hex(archive_bytes);
        let approval = TeleportApprovalDto {
            manifest_id: manifest.manifest_id.clone(),
            approved_item_ids,
            acknowledged_sensitive_ids,
            sha256_digest: digest,
            approved_at_ms: Utc::now().timestamp_millis(),
        };
        manifest
            .validate_approval(&approval)
            .map_err(TeleportError::ApprovalRejected)?;

        let ledger_args = Self::build_approval_ledger_args(
            &manifest.manifest_id,
            &manifest.target_sandbox_id,
            &approval.approved_item_ids,
            &approval.acknowledged_sensitive_ids,
            &approval.sha256_digest,
        );
        let _ = self
            .approvals
            .grant_once(session_clean, TELEPORT_APPROVAL_TOOL_NAME, &ledger_args);
        Ok(approval)
    }

    /// Executes a consented Teleport transfer after enforcing ALL four security gates:
    /// 1. Host-stored manifest existence, TTL, and `manifest.validate_approval(approval)`
    ///    (refusing any unacknowledged sensitive item).
    /// 2. Constant-time SHA-256 verification of `archive_bytes` against `approval.sha256_digest`.
    /// 3. Verified loopback `fabushi-guestd` binding for `manifest.target_sandbox_id`.
    /// 4. Atomic consumption of a single-use value-bound grant in [`ApprovalLedger`]
    ///    (`ApprovedOnceConsumed` ONLY — session/prefix approvals are rejected).
    pub async fn execute_teleport(
        &self,
        session_id: &str,
        approval: &TeleportApprovalDto,
        archive_bytes: &[u8],
        sandbox_manager: &LocalSandboxManager,
    ) -> Result<TeleportTransferResultDto, TeleportError> {
        let session_clean = session_id.trim();
        if session_clean.is_empty() {
            return Err(TeleportError::ApprovalRejected(
                "session_id must not be empty".to_string(),
            ));
        }
        validate_archive_size(archive_bytes)?;

        let (manifest, in_flight_guard) = self.claim_in_flight_manifest(&approval.manifest_id)?;
        manifest
            .validate_approval(approval)
            .map_err(TeleportError::ApprovalRejected)?;

        // Constant-time SHA-256 verification BEFORE consuming any single-use ledger token.
        let actual_digest = Self::sha256_hex(archive_bytes);
        let expected_digest = approval.sha256_digest.trim().to_ascii_lowercase();
        if !bool::from(actual_digest.as_bytes().ct_eq(expected_digest.as_bytes())) {
            return Err(TeleportError::DigestMismatch {
                expected: expected_digest,
                actual: actual_digest,
            });
        }

        // Verify loopback guestd binding exists before consuming single-use approval.
        let (_, host_port, token) =
            sandbox_manager.guest_endpoint_and_token(&manifest.target_sandbox_id)?;
        let import_url = SandboxReadinessProbe::build_loopback_http_url(
            host_port,
            GUESTD_TELEPORT_IMPORT_PATH,
        )?;

        // Atomically check and consume SINGLE-USE value-bound grant in ApprovalLedger.
        let ledger_args = Self::build_approval_ledger_args(
            &manifest.manifest_id,
            &manifest.target_sandbox_id,
            &approval.approved_item_ids,
            &approval.acknowledged_sensitive_ids,
            &expected_digest,
        );
        match self.approvals.check_and_consume(
            session_clean,
            TELEPORT_APPROVAL_TOOL_NAME,
            &ledger_args,
            None,
        ) {
            ApprovalCheckResult::ApprovedOnceConsumed { .. } => {}
            ApprovalCheckResult::RequiresApproval { args_sha256, .. }
            | ApprovalCheckResult::ApprovedSessionExact { args_sha256 } => {
                return Err(TeleportError::SingleUseApprovalRequired { args_sha256 });
            }
            ApprovalCheckResult::ApprovedSafeReadOnly { .. }
            | ApprovalCheckResult::ApprovedSessionPrefix { .. } => {
                return Err(TeleportError::SingleUseApprovalRequired {
                    args_sha256: expected_digest,
                });
            }
        }

        let archive_b64 = base64::engine::general_purpose::STANDARD.encode(archive_bytes);
        let payload = json!({
            "approval": approval,
            "manifest": &manifest,
            "archive_b64": archive_b64,
        });

        let client = build_loopback_guestd_client(TELEPORT_HTTP_TIMEOUT)?;
        let mut resp = client
            .post(import_url)
            .bearer_auth(token.as_str())
            .json(&payload)
            .send()
            .await
            .map_err(|err| {
                TeleportError::GuestImportFailed(redact_sandbox_secret(
                    &err.to_string(),
                    token.as_str(),
                ))
            })?;
        let status = resp.status();
        let body = read_body_bounded(&mut resp, MAX_GUESTD_HTTP_RESPONSE_BYTES)
            .await
            .map_err(|err| TeleportError::GuestImportFailed(err.to_string()))?;

        if !status.is_success() {
            if let Ok(rejected) = serde_json::from_slice::<TeleportTransferResultDto>(&body) {
                let err_msg = rejected
                    .error
                    .unwrap_or_else(|| format!("guestd rejected teleport (HTTP {})", status.as_u16()));
                return Err(TeleportError::GuestImportFailed(redact_sandbox_secret(
                    &err_msg,
                    token.as_str(),
                )));
            }
            let snippet = bounded_diag_snippet(
                &redact_sandbox_secret(&String::from_utf8_lossy(&body), token.as_str()),
                256,
            );
            return Err(TeleportError::GuestImportFailed(format!(
                "guestd /api/v1/guest/teleport/import returned HTTP {}: {snippet}",
                status.as_u16()
            )));
        }

        let result: TeleportTransferResultDto = serde_json::from_slice(&body).map_err(|err| {
            TeleportError::GuestImportFailed(format!(
                "invalid TeleportTransferResultDto JSON from guestd: {err}"
            ))
        })?;
        if !result.sha256_verified || result.status != TeleportTransferStatus::Completed {
            return Err(TeleportError::GuestImportFailed(format!(
                "guestd did not report verified completion (status={}, sha256_verified={}, error={:?})",
                result.status.as_str(),
                result.sha256_verified,
                result.error
            )));
        }

        in_flight_guard.commit();
        Ok(result)
    }

    fn claim_in_flight_manifest(
        &self,
        manifest_id: &str,
    ) -> Result<(TeleportManifestDto, InFlightTeleportGuard<'_>), TeleportError> {
        let key = manifest_id.trim();
        let mut guard = self.pending.write();
        if guard.consumed_set.contains(key) {
            return Err(TeleportError::UnknownManifest {
                manifest_id: key.to_string(),
            });
        }
        if guard.in_flight.contains(key) {
            return Err(TeleportError::TransferInProgress {
                manifest_id: key.to_string(),
            });
        }
        let manifest = guard.entries.get(key).cloned().ok_or_else(|| {
            TeleportError::UnknownManifest {
                manifest_id: key.to_string(),
            }
        })?;
        let age_ms = Utc::now()
            .timestamp_millis()
            .saturating_sub(manifest.created_at_ms);
        if age_ms > TELEPORT_MANIFEST_TTL_MS {
            guard.entries.remove(key);
            guard.order.retain(|id| id != key);
            return Err(TeleportError::ManifestExpired {
                manifest_id: key.to_string(),
            });
        }
        guard.in_flight.insert(key.to_string());
        drop(guard);
        Ok((
            manifest,
            InFlightTeleportGuard {
                store: &self.pending,
                manifest_id: key.to_string(),
                committed: false,
            },
        ))
    }

    fn load_fresh_manifest(&self, manifest_id: &str) -> Result<TeleportManifestDto, TeleportError> {
        let key = manifest_id.trim();
        let guard = self.pending.read();
        if guard.consumed_set.contains(key) {
            return Err(TeleportError::UnknownManifest {
                manifest_id: key.to_string(),
            });
        }
        let manifest = guard.entries.get(key).cloned().ok_or_else(|| {
            TeleportError::UnknownManifest {
                manifest_id: key.to_string(),
            }
        })?;
        drop(guard);
        let age_ms = Utc::now()
            .timestamp_millis()
            .saturating_sub(manifest.created_at_ms);
        if age_ms > TELEPORT_MANIFEST_TTL_MS {
            let mut w = self.pending.write();
            w.entries.remove(key);
            w.order.retain(|id| id != key);
            return Err(TeleportError::ManifestExpired {
                manifest_id: key.to_string(),
            });
        }
        Ok(manifest)
    }
}

/// Packages approved `(relative_path, content_bytes)` pairs into a bounded `.tar.gz` archive
/// and returns `(archive_bytes, sha256_hex)`.
///
/// Rejects absolute paths, `..` traversal, backslashes, NUL bytes, and archives exceeding
/// [`MAX_TELEPORT_ARCHIVE_BYTES`].
pub fn build_teleport_tar_gz_archive(
    files: &[(String, Vec<u8>)],
) -> Result<(Vec<u8>, String), TeleportError> {
    if files.is_empty() {
        return Err(TeleportError::InvalidProposal(
            "teleport archive must contain at least one approved file".to_string(),
        ));
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut builder = tar::Builder::new(&mut encoder);
        let mut total_uncompressed: usize = 0;
        for (rel_path, content) in files {
            validate_archive_relative_path(rel_path)?;
            total_uncompressed = total_uncompressed.saturating_add(content.len());
            if total_uncompressed > MAX_TELEPORT_ARCHIVE_BYTES {
                return Err(TeleportError::InvalidArchiveSize {
                    size_bytes: total_uncompressed,
                    max_bytes: MAX_TELEPORT_ARCHIVE_BYTES,
                });
            }
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o600);
            header.set_cksum();
            builder
                .append_data(&mut header, rel_path, content.as_slice())
                .map_err(|err| {
                    TeleportError::InvalidProposal(format!(
                        "failed writing tar entry `{rel_path}`: {err}"
                    ))
                })?;
        }
        builder.finish().map_err(|err| {
            TeleportError::InvalidProposal(format!("failed finalizing tar archive: {err}"))
        })?;
    }
    let archive_bytes = encoder.finish().map_err(|err| {
        TeleportError::InvalidProposal(format!("failed finalizing gzip stream: {err}"))
    })?;
    validate_archive_size(&archive_bytes)?;
    let digest = TeleportCoordinator::sha256_hex(&archive_bytes);
    Ok((archive_bytes, digest))
}

/// Returns `true` when `path_or_label` matches sensitive credential, keystore, dotenv, SSH,
/// or browser profile indicators requiring explicit per-item user acknowledgement.
pub fn is_sensitive_teleport_path(path_or_label: &str) -> bool {
    let lower = path_or_label.trim().to_ascii_lowercase().replace('\\', "/");
    for seg in lower.split('/').filter(|s| !s.is_empty()) {
        match seg {
            ".ssh" | ".gnupg" | ".aws" | ".kube" | ".docker" | ".netrc" | ".npmrc" | ".pypirc"
            | "keychain" | "keychains" | "key4.db" | "logins.json" | "cookies"
            | "cookies.sqlite" | "login data" | "web data" | "local state" | "credentials"
            | "credentials.json" | "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa"
            | "known_hosts" | "authorized_keys" => return true,
            _ => {}
        }
        if seg == ".env"
            || seg.starts_with(".env.")
            || seg.ends_with(".pem")
            || seg.ends_with(".key")
            || seg.ends_with(".p12")
            || seg.ends_with(".pfx")
            || seg.ends_with(".jks")
            || seg.ends_with(".kdbx")
            || seg.contains("secret")
            || seg.contains("token")
            || seg.contains("passwd")
            || seg.contains("password")
            || seg.contains("apikey")
            || seg.contains("api_key")
            || seg.contains("cookie")
            || seg.contains("keychain")
            || seg.contains("vault")
        {
            return true;
        }
    }
    lower.contains("google/chrome")
        || lower.contains("chromium")
        || lower.contains("firefox/profiles")
        || lower.contains("safari/")
        || lower.contains("application support/arc")
        || lower.contains("brave-browser")
        || lower.contains("microsoft edge")
}

fn validate_archive_size(archive_bytes: &[u8]) -> Result<(), TeleportError> {
    if archive_bytes.is_empty() || archive_bytes.len() > MAX_TELEPORT_ARCHIVE_BYTES {
        return Err(TeleportError::InvalidArchiveSize {
            size_bytes: archive_bytes.len(),
            max_bytes: MAX_TELEPORT_ARCHIVE_BYTES,
        });
    }
    Ok(())
}

fn has_parent_dir_segment(raw: &str) -> bool {
    raw.replace('\\', "/")
        .split('/')
        .any(|seg| seg == "..")
}

fn validate_archive_relative_path(raw: &str) -> Result<(), TeleportError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_control)
    {
        return Err(TeleportError::InvalidProposal(format!(
            "archive entry path `{raw}` must be a clean relative POSIX path"
        )));
    }
    let path = Path::new(trimmed);
    if path.is_absolute()
        || path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(TeleportError::InvalidProposal(format!(
            "archive entry path `{raw}` contains forbidden traversal or root component"
        )));
    }
    Ok(())
}
