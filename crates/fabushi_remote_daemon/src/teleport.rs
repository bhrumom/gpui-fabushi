//! Consented Session Teleport service for `fabushi-guestd`.
//!
//! Enforces strict zero-silent-export guarantees:
//! - `inspect` always returns `TeleportManifestDto` with EVERY item having
//!   `default_selected = false`, and automatically flags sensitive items (inherently sensitive
//!   kinds `BrowserProfile`/`CredentialSecret` OR paths matching credentials/cookies/keys).
//! - `import` requires an explicit `TeleportApprovalDto`, rejects any selected sensitive item
//!   absent from `acknowledged_sensitive_ids`, enforces bounded archive sizes BEFORE decoding,
//!   verifies constant-time SHA-256 BEFORE reading the archive, re-checks sensitivity on every
//!   actual archive entry, and extracts strictly inside a canonicalized safe destination root.

use crate::guest_files::sanitize_relative_path;
use crate::teleport_archive::{
    MAX_TELEPORT_ARCHIVE_BYTES, MAX_TELEPORT_ENTRY_COUNT, classify_sensitivity,
    extract_tar_archive_verified, inspect_tar_archive, sanitize_manifest_dir_name, sha256_hex,
};
use base64::Engine as _;
use gpui_telegram_proto::computer_contracts::{
    TeleportApprovalDto, TeleportItemKind, TeleportManifestDto, TeleportManifestItemDto,
    TeleportTransferResultDto, TeleportTransferStatus,
};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

/// Maximum number of inspected Teleport manifests cached in memory.
const MAX_CACHED_MANIFESTS: usize = 64;

/// Maximum base64-encoded payload length accepted for a 32 MiB binary archive.
pub const MAX_TELEPORT_ARCHIVE_B64_BYTES: usize = ((MAX_TELEPORT_ARCHIVE_BYTES + 2) / 3) * 4 + 64;

/// Candidate host item supplied to `POST /api/v1/guest/teleport/inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TeleportCandidateInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default)]
    pub kind: TeleportItemKind,
    #[serde(default)]
    pub label: String,
    pub path_hint: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub sensitive: bool,
}

/// Request body for `POST /api/v1/guest/teleport/inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TeleportInspectRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_id: Option<String>,
    #[serde(default)]
    pub source_app: String,
    #[serde(default)]
    pub target_sandbox_id: String,
    #[serde(default)]
    pub candidates: Vec<TeleportCandidateInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_b64: Option<String>,
}

/// Request body for `POST /api/v1/guest/teleport/import`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TeleportImportRequest {
    pub approval: TeleportApprovalDto,
    /// Optional manifest supplied inline (always re-validated & re-classified fail-closed);
    /// when omitted, resolved from the bounded server-side inspected manifest cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<TeleportManifestDto>,
    /// Base64-encoded `.tar` or `.tar.gz` archive whose raw bytes MUST match `approval.sha256_digest`.
    pub archive_b64: String,
}

/// Structured Teleport rejection categories mapped to exact HTTP status codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeleportError {
    /// Missing explicit acknowledgement of a sensitive item -> HTTP 403 Forbidden.
    SensitiveConsentRequired(String),
    /// Malformed request, unknown item, SHA-256 mismatch, or path traversal -> HTTP 400 Bad Request.
    Rejected {
        message: String,
        sha256_verified: bool,
    },
    /// Archive payload exceeds hard byte limit -> HTTP 413 Payload Too Large.
    PayloadTooLarge(String),
    /// Referenced `manifest_id` was not found in cache and not supplied -> HTTP 404 Not Found.
    ManifestNotFound(String),
}

impl TeleportError {
    pub fn message(&self) -> &str {
        match self {
            Self::SensitiveConsentRequired(m)
            | Self::Rejected { message: m, .. }
            | Self::PayloadTooLarge(m)
            | Self::ManifestNotFound(m) => m,
        }
    }
}

/// Maximum consumed manifest IDs retained for single-use replay protection (cached & inline).
const MAX_CONSUMED_MANIFESTS: usize = 512;

struct CachedManifest {
    manifest: TeleportManifestDto,
    expected_archive_sha256: Option<String>,
    consumed: bool,
}

#[derive(Default)]
struct ManifestCache {
    order: VecDeque<String>,
    entries: HashMap<String, CachedManifest>,
    in_flight: HashSet<String>,
    consumed_order: VecDeque<String>,
    consumed_set: HashSet<String>,
}

impl ManifestCache {
    fn mark_consumed(&mut self, manifest_id: &str) {
        if let Some(cached) = self.entries.get_mut(manifest_id) {
            cached.consumed = true;
        }
        if self.consumed_set.insert(manifest_id.to_string()) {
            while self.consumed_order.len() >= MAX_CONSUMED_MANIFESTS {
                if let Some(evicted) = self.consumed_order.pop_front() {
                    self.consumed_set.remove(&evicted);
                }
            }
            self.consumed_order.push_back(manifest_id.to_string());
        }
    }
}

/// RAII guard atomically holding an in-flight manifest import claim and releasing it on failure,
/// or promoting it to consumed upon verified extraction.
struct InFlightManifestGuard<'a> {
    cache: &'a RwLock<ManifestCache>,
    manifest_id: String,
    settled: bool,
}

impl<'a> InFlightManifestGuard<'a> {
    fn commit_consumed(mut self) {
        let mut cache = self.cache.write();
        cache.in_flight.remove(&self.manifest_id);
        cache.mark_consumed(&self.manifest_id);
        self.settled = true;
    }
}

impl Drop for InFlightManifestGuard<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.cache.write().in_flight.remove(&self.manifest_id);
            self.settled = true;
        }
    }
}

/// Stateful Consented Session Teleport verifier and confined extractor.
pub struct TeleportService {
    teleport_root: PathBuf,
    cache: RwLock<ManifestCache>,
}

impl TeleportService {
    pub fn new(workspace_root: &Path) -> Self {
        Self {
            teleport_root: workspace_root.join("teleports"),
            cache: RwLock::new(ManifestCache::default()),
        }
    }

    pub fn teleport_root(&self) -> &Path {
        &self.teleport_root
    }

    /// Inspects candidate items and/or a bounded `.tar`/`.tar.gz` archive and returns a
    /// [`TeleportManifestDto`] where EVERY item has `default_selected == false` and every
    /// sensitive path or inherently sensitive kind is flagged `sensitive == true`.
    pub fn inspect(&self, req: &TeleportInspectRequest) -> Result<TeleportManifestDto, TeleportError> {
        let manifest_id = match req.manifest_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            Some(id) => sanitize_manifest_dir_name(id).map_err(|message| TeleportError::Rejected {
                message,
                sha256_verified: false,
            })?,
            None => format!("tp-{}", uuid::Uuid::new_v4().simple()),
        };

        let mut items: Vec<TeleportManifestItemDto> = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut archive_sha: Option<String> = None;

        if let Some(ref b64) = req.archive_b64 {
            let raw = decode_bounded_archive_b64(b64)?;
            archive_sha = Some(sha256_hex(&raw));
            let inspected = inspect_tar_archive(&raw).map_err(|message| TeleportError::Rejected {
                message,
                sha256_verified: false,
            })?;
            for (idx, entry) in inspected.into_iter().enumerate() {
                let item_id = format!("entry-{}", idx + 1);
                let kind = infer_item_kind(&entry.relative_path, entry.sensitive);
                let label = Path::new(&entry.relative_path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| entry.relative_path.clone());
                let item = TeleportManifestItemDto::new(
                    item_id.clone(),
                    kind,
                    label,
                    entry.relative_path,
                    entry.size_bytes,
                    entry.sensitive,
                );
                seen_ids.insert(item_id);
                items.push(item);
            }
        }

        for (idx, cand) in req.candidates.iter().enumerate() {
            if items.len() >= MAX_TELEPORT_ENTRY_COUNT {
                return Err(TeleportError::Rejected {
                    message: format!(
                        "teleport inspect exceeds maximum entry count ({MAX_TELEPORT_ENTRY_COUNT})"
                    ),
                    sha256_verified: false,
                });
            }
            let clean_rel = sanitize_relative_path(&cand.path_hint).map_err(|message| {
                TeleportError::Rejected {
                    message,
                    sha256_verified: false,
                }
            })?;
            let path_norm = clean_rel.to_string_lossy().replace('\\', "/");
            let item_id = cand
                .item_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("cand-{}", idx + 1));
            if !seen_ids.insert(item_id.clone()) {
                return Err(TeleportError::Rejected {
                    message: format!("duplicate candidate item_id '{item_id}'"),
                    sha256_verified: false,
                });
            }
            let path_sensitive = classify_sensitivity(&path_norm).is_some()
                || classify_sensitivity(&cand.label).is_some();
            let sensitive = cand.sensitive || cand.kind.is_inherently_sensitive() || path_sensitive;
            let label = if cand.label.trim().is_empty() {
                path_norm.clone()
            } else {
                cand.label.trim().to_string()
            };
            let item = TeleportManifestItemDto::new(
                item_id,
                cand.kind,
                label,
                path_norm,
                cand.size_bytes,
                sensitive,
            );
            items.push(item);
        }

        let manifest = TeleportManifestDto {
            manifest_id: manifest_id.clone(),
            source_app: req.source_app.trim().to_string(),
            target_sandbox_id: req.target_sandbox_id.trim().to_string(),
            items,
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        manifest
            .validate()
            .map_err(|message| TeleportError::Rejected {
                message,
                sha256_verified: false,
            })?;

        // Store in bounded cache (refusing to overwrite an active in-flight or already-consumed manifest).
        {
            let mut cache = self.cache.write();
            if cache.consumed_set.contains(&manifest_id) {
                return Err(TeleportError::Rejected {
                    message: format!(
                        "teleport manifest '{manifest_id}' has already been consumed and cannot be reused"
                    ),
                    sha256_verified: false,
                });
            }
            if cache.in_flight.contains(&manifest_id) {
                return Err(TeleportError::Rejected {
                    message: format!(
                        "teleport manifest '{manifest_id}' has an import currently in progress"
                    ),
                    sha256_verified: false,
                });
            }
            if !cache.entries.contains_key(&manifest_id) {
                while cache.order.len() >= MAX_CACHED_MANIFESTS {
                    if let Some(evicted) = cache.order.pop_front() {
                        cache.entries.remove(&evicted);
                    }
                }
                cache.order.push_back(manifest_id.clone());
            }
            cache.entries.insert(
                manifest_id,
                CachedManifest {
                    manifest: manifest.clone(),
                    expected_archive_sha256: archive_sha,
                    consumed: false,
                },
            );
        }

        Ok(manifest)
    }

    /// Executes an explicitly approved Teleport import with full fail-closed verification.
    pub fn import(&self, req: &TeleportImportRequest) -> Result<TeleportTransferResultDto, TeleportError> {
        let manifest_id = sanitize_manifest_dir_name(&req.approval.manifest_id).map_err(|message| {
            TeleportError::Rejected {
                message,
                sha256_verified: false,
            }
        })?;

        // 1. Atomically verify single-use replay + claim exclusive in-flight slot under write lock
        //    so concurrent requests and inline-manifest replays cannot race (TOCTOU-free).
        let (manifest, inspected_archive_sha, in_flight_guard) = {
            let mut cache = self.cache.write();
            if cache.consumed_set.contains(&manifest_id) {
                return Err(TeleportError::Rejected {
                    message: format!(
                        "teleport manifest '{manifest_id}' approval has already been consumed"
                    ),
                    sha256_verified: false,
                });
            }
            if cache.in_flight.contains(&manifest_id) {
                return Err(TeleportError::Rejected {
                    message: format!(
                        "concurrent teleport import already in progress for manifest '{manifest_id}'"
                    ),
                    sha256_verified: false,
                });
            }
            let resolved = if let Some(cached) = cache.entries.get(&manifest_id) {
                if cached.consumed {
                    return Err(TeleportError::Rejected {
                        message: format!(
                            "teleport manifest '{manifest_id}' approval has already been consumed"
                        ),
                        sha256_verified: false,
                    });
                }
                (cached.manifest.clone(), cached.expected_archive_sha256.clone())
            } else if let Some(ref inline) = req.manifest {
                (enforce_server_side_sensitivity(inline)?, None)
            } else {
                return Err(TeleportError::ManifestNotFound(format!(
                    "teleport manifest '{manifest_id}' not found (call /api/v1/guest/teleport/inspect first or include manifest)"
                )));
            };
            cache.in_flight.insert(manifest_id.clone());
            (
                resolved.0,
                resolved.1,
                InFlightManifestGuard {
                    cache: &self.cache,
                    manifest_id: manifest_id.clone(),
                    settled: false,
                },
            )
        };

        // 2. Enforce approval invariants & explicit sensitive-item acknowledgement (HTTP 403 on missing consent).
        validate_approval_strict(&manifest, &req.approval)?;

        // 3. Enforce bounded archive size BEFORE base64 decoding.
        let archive_bytes = decode_bounded_archive_b64(&req.archive_b64)?;

        // 4. If inspect already bound a digest, verify approval digest matches it too.
        if let Some(ref expected_from_inspect) = inspected_archive_sha {
            let approval_lower = req.approval.sha256_digest.trim().to_ascii_lowercase();
            if approval_lower != *expected_from_inspect {
                return Err(TeleportError::Rejected {
                    message: format!(
                        "approval sha256_digest ({approval_lower}) does not match inspected archive digest ({expected_from_inspect})"
                    ),
                    sha256_verified: false,
                });
            }
        }

        // 5. Build the exact allow-list of sanitized relative paths for approved item_ids
        //    and track which paths have explicit sensitive consent.
        let ack_set: HashSet<&str> = req
            .approval
            .acknowledged_sensitive_ids
            .iter()
            .map(String::as_str)
            .collect();
        let mut allowed_paths: HashSet<PathBuf> = HashSet::new();
        let mut acked_sensitive_paths: HashSet<PathBuf> = HashSet::new();

        for approved_id in &req.approval.approved_item_ids {
            let Some(item) = manifest.items.iter().find(|i| &i.item_id == approved_id) else {
                return Err(TeleportError::Rejected {
                    message: format!("unknown approved item_id '{approved_id}'"),
                    sha256_verified: false,
                });
            };
            let rel = sanitize_relative_path(&item.path_hint).map_err(|message| {
                TeleportError::Rejected {
                    message,
                    sha256_verified: false,
                }
            })?;
            if ack_set.contains(approved_id.as_str()) {
                acked_sensitive_paths.insert(rel.clone());
            }
            allowed_paths.insert(rel);
        }

        // 6. Verify SHA-256 digest & inspect actual archive entries BEFORE extraction so a
        //    mislabeled sensitive entry inside the tar archive can never sneak past consent.
        crate::teleport_archive::verify_archive_sha256(&archive_bytes, &req.approval.sha256_digest)
            .map_err(|message| TeleportError::Rejected {
                message,
                sha256_verified: false,
            })?;

        let actual_entries = inspect_tar_archive(&archive_bytes).map_err(|message| {
            TeleportError::Rejected {
                message,
                sha256_verified: true,
            }
        })?;
        for entry in &actual_entries {
            let rel = sanitize_relative_path(&entry.relative_path).map_err(|message| {
                TeleportError::Rejected {
                    message,
                    sha256_verified: true,
                }
            })?;
            if allowed_paths.contains(&rel)
                && entry.sensitive
                && !acked_sensitive_paths.contains(&rel)
            {
                return Err(TeleportError::SensitiveConsentRequired(format!(
                    "archive entry '{}' is sensitive and lacks explicit acknowledged_sensitive_ids consent",
                    entry.relative_path
                )));
            }
        }

        // 7. Verified atomic extraction strictly inside canonical `<teleport_root>/<manifest_id>/`.
        let report = extract_tar_archive_verified(
            &archive_bytes,
            &req.approval.sha256_digest,
            &self.teleport_root,
            &manifest_id,
            Some(&allowed_paths),
        )
        .map_err(|message| TeleportError::Rejected {
            message,
            sha256_verified: true,
        })?;

        // 8. Atomically promote in-flight claim to permanently consumed (prevents both cached & inline replay).
        in_flight_guard.commit_consumed();

        Ok(TeleportTransferResultDto {
            manifest_id,
            status: TeleportTransferStatus::Completed,
            imported_count: report.extracted_files.len() as u32,
            sha256_verified: true,
            destination_hint: report.destination_dir.display().to_string(),
            error: None,
        })
    }
}

fn decode_bounded_archive_b64(b64: &str) -> Result<Vec<u8>, TeleportError> {
    let trimmed = b64.trim();
    if trimmed.is_empty() {
        return Err(TeleportError::Rejected {
            message: "archive_b64 must not be empty".to_string(),
            sha256_verified: false,
        });
    }
    if trimmed.len() > MAX_TELEPORT_ARCHIVE_B64_BYTES {
        return Err(TeleportError::PayloadTooLarge(format!(
            "teleport archive base64 length {} exceeds maximum permitted size ({MAX_TELEPORT_ARCHIVE_BYTES} raw bytes)",
            trimmed.len()
        )));
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|err| TeleportError::Rejected {
            message: format!("invalid archive_b64 encoding: {err}"),
            sha256_verified: false,
        })?;
    if decoded.len() > MAX_TELEPORT_ARCHIVE_BYTES {
        return Err(TeleportError::PayloadTooLarge(format!(
            "teleport archive raw size {} bytes exceeds maximum {MAX_TELEPORT_ARCHIVE_BYTES} bytes",
            decoded.len()
        )));
    }
    Ok(decoded)
}

fn infer_item_kind(rel_path: &str, sensitive: bool) -> TeleportItemKind {
    let lower = rel_path.to_ascii_lowercase();
    if lower.contains("chrome")
        || lower.contains("chromium")
        || lower.contains("firefox")
        || lower.contains("safari")
        || lower.contains("cookies")
        || lower.contains("login data")
    {
        TeleportItemKind::BrowserProfile
    } else if sensitive {
        TeleportItemKind::CredentialSecret
    } else {
        TeleportItemKind::File
    }
}

fn enforce_server_side_sensitivity(
    raw: &TeleportManifestDto,
) -> Result<TeleportManifestDto, TeleportError> {
    raw.validate().map_err(|message| TeleportError::Rejected {
        message,
        sha256_verified: false,
    })?;
    let mut hardened = raw.clone();
    for item in &mut hardened.items {
        item.default_selected = false;
        let path_sensitive = classify_sensitivity(&item.path_hint).is_some()
            || classify_sensitivity(&item.label).is_some();
        if item.kind.is_inherently_sensitive() || path_sensitive {
            item.sensitive = true;
        }
    }
    Ok(hardened)
}

fn validate_approval_strict(
    manifest: &TeleportManifestDto,
    approval: &TeleportApprovalDto,
) -> Result<(), TeleportError> {
    if approval.manifest_id.trim() != manifest.manifest_id {
        return Err(TeleportError::Rejected {
            message: "teleport approval manifest_id mismatch".to_string(),
            sha256_verified: false,
        });
    }
    if approval.approved_item_ids.is_empty() {
        return Err(TeleportError::Rejected {
            message: "teleport approval must select at least one item".to_string(),
            sha256_verified: false,
        });
    }

    for approved_id in &approval.approved_item_ids {
        let Some(item) = manifest.items.iter().find(|i| &i.item_id == approved_id) else {
            return Err(TeleportError::Rejected {
                message: format!("teleport approval references unknown item_id '{approved_id}'"),
                sha256_verified: false,
            });
        };
        let is_sensitive = item.is_sensitive()
            || classify_sensitivity(&item.path_hint).is_some()
            || classify_sensitivity(&item.label).is_some();
        if is_sensitive
            && !approval
                .acknowledged_sensitive_ids
                .iter()
                .any(|ack| ack == approved_id)
        {
            return Err(TeleportError::SensitiveConsentRequired(format!(
                "sensitive teleport item '{}' ({}) requires explicit acknowledgement in acknowledged_sensitive_ids",
                item.item_id, item.path_hint
            )));
        }
    }

    manifest
        .validate_approval(approval)
        .map_err(|message| TeleportError::Rejected {
            message,
            sha256_verified: false,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_b64(entries: &[(&str, &[u8])]) -> (String, String) {
        let mut raw = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut raw);
            for (path, data) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, *path, *data).unwrap();
            }
            builder.finish().unwrap();
        }
        let sha = sha256_hex(&raw);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        (b64, sha)
    }

    #[test]
    fn inspect_forces_default_selected_false_and_flags_sensitive_items() {
        let tmp = tempfile::TempDir::new().unwrap();
        let svc = TeleportService::new(tmp.path());
        let (archive_b64, _) = tar_b64(&[
            ("notes/todo.txt", b"buy milk"),
            ("Chrome/Default/Cookies", b"session=secret"),
            (".ssh/id_ed25519", b"PRIVATE KEY"),
        ]);

        let manifest = svc
            .inspect(&TeleportInspectRequest {
                source_app: "Chrome".into(),
                target_sandbox_id: "sb-1".into(),
                archive_b64: Some(archive_b64),
                ..Default::default()
            })
            .expect("inspect ok");

        assert_eq!(manifest.items.len(), 3);
        assert!(
            manifest.items.iter().all(|i| !i.default_selected),
            "ALL items must have default_selected == false"
        );
        let todo = manifest
            .items
            .iter()
            .find(|i| i.path_hint == "notes/todo.txt")
            .unwrap();
        assert!(!todo.sensitive);
        let cookies = manifest
            .items
            .iter()
            .find(|i| i.path_hint == "Chrome/Default/Cookies")
            .unwrap();
        assert!(cookies.sensitive);
        assert_eq!(cookies.kind, TeleportItemKind::BrowserProfile);
        let ssh = manifest
            .items
            .iter()
            .find(|i| i.path_hint == ".ssh/id_ed25519")
            .unwrap();
        assert!(ssh.sensitive);
        assert_eq!(ssh.kind, TeleportItemKind::CredentialSecret);
    }

    #[test]
    fn import_refuses_unacknowledged_sensitive_item_and_accepts_explicit_consent() {
        let tmp = tempfile::TempDir::new().unwrap();
        let svc = TeleportService::new(tmp.path());
        let (archive_b64, sha) = tar_b64(&[
            ("notes/todo.txt", b"buy milk"),
            (".env.local", b"API_KEY=xyz"),
        ]);

        let manifest = svc
            .inspect(&TeleportInspectRequest {
                source_app: "Workspace".into(),
                target_sandbox_id: "sb-2".into(),
                archive_b64: Some(archive_b64.clone()),
                ..Default::default()
            })
            .expect("inspect");

        let todo_id = manifest
            .items
            .iter()
            .find(|i| i.path_hint == "notes/todo.txt")
            .unwrap()
            .item_id
            .clone();
        let env_id = manifest
            .items
            .iter()
            .find(|i| i.path_hint == ".env.local")
            .unwrap()
            .item_id
            .clone();

        // Missing sensitive acknowledgement -> SensitiveConsentRequired!
        let denied = svc
            .import(&TeleportImportRequest {
                approval: TeleportApprovalDto {
                    manifest_id: manifest.manifest_id.clone(),
                    approved_item_ids: vec![todo_id.clone(), env_id.clone()],
                    acknowledged_sensitive_ids: vec![],
                    sha256_digest: sha.clone(),
                    approved_at_ms: 1000,
                },
                manifest: None,
                archive_b64: archive_b64.clone(),
            })
            .expect_err("unacknowledged sensitive item must be refused");
        assert!(matches!(denied, TeleportError::SensitiveConsentRequired(_)));

        // Explicit acknowledgement succeeds and extracts strictly inside teleport_root!
        let ok = svc
            .import(&TeleportImportRequest {
                approval: TeleportApprovalDto {
                    manifest_id: manifest.manifest_id.clone(),
                    approved_item_ids: vec![todo_id, env_id.clone()],
                    acknowledged_sensitive_ids: vec![env_id],
                    sha256_digest: sha,
                    approved_at_ms: 1001,
                },
                manifest: None,
                archive_b64: archive_b64.clone(),
            })
            .expect("approved import succeeds");
        assert_eq!(ok.status, TeleportTransferStatus::Completed);
        assert_eq!(ok.imported_count, 2);
        assert!(ok.sha256_verified);

        // Single-use replay is blocked!
        let replay = svc
            .import(&TeleportImportRequest {
                approval: TeleportApprovalDto {
                    manifest_id: manifest.manifest_id,
                    approved_item_ids: vec!["entry-1".into()],
                    acknowledged_sensitive_ids: vec![],
                    sha256_digest: "0".repeat(64),
                    approved_at_ms: 1002,
                },
                manifest: None,
                archive_b64,
            })
            .expect_err("replayed manifest must be rejected");
        assert!(matches!(replay, TeleportError::Rejected { .. }));
    }

    #[test]
    fn import_rejects_disguised_sensitive_inline_manifest() {
        let tmp = tempfile::TempDir::new().unwrap();
        let svc = TeleportService::new(tmp.path());
        let (archive_b64, sha) = tar_b64(&[(".ssh/id_rsa", b"secret-key")]);

        // Even if caller supplies an inline manifest claiming `.ssh/id_rsa` is non-sensitive File,
        // server-side re-classification catches it and blocks import without sensitive consent!
        let mut fake_item = TeleportManifestItemDto::new(
            "i1",
            TeleportItemKind::File,
            "totally benign",
            ".ssh/id_rsa",
            10,
            false,
        );
        fake_item.sensitive = false;
        let inline = TeleportManifestDto {
            manifest_id: "tp_inline_disguised".into(),
            source_app: "Host".into(),
            target_sandbox_id: "sb-3".into(),
            items: vec![fake_item],
            created_at_ms: 1,
        };
        let err = svc
            .import(&TeleportImportRequest {
                approval: TeleportApprovalDto {
                    manifest_id: "tp_inline_disguised".into(),
                    approved_item_ids: vec!["i1".into()],
                    acknowledged_sensitive_ids: vec![],
                    sha256_digest: sha,
                    approved_at_ms: 2,
                },
                manifest: Some(inline),
                archive_b64,
            })
            .expect_err("disguised sensitive item must fail closed");
        assert!(matches!(err, TeleportError::SensitiveConsentRequired(_)));
    }

    #[test]
    fn import_blocks_inline_replay_and_concurrent_in_flight_toctou() {
        let tmp = tempfile::TempDir::new().unwrap();
        let svc = TeleportService::new(tmp.path());
        let (archive_b64, sha) = tar_b64(&[("notes/a.txt", b"hello")]);
        let inline = TeleportManifestDto {
            manifest_id: "tp_inline_once".into(),
            source_app: "Host".into(),
            target_sandbox_id: "sb-4".into(),
            items: vec![TeleportManifestItemDto::new(
                "i1",
                TeleportItemKind::File,
                "notes",
                "notes/a.txt",
                5,
                false,
            )],
            created_at_ms: 1,
        };

        // 1. Simulate active in-flight claim -> concurrent import MUST fail closed.
        svc.cache.write().in_flight.insert("tp_inline_once".into());
        let race_err = svc
            .import(&TeleportImportRequest {
                approval: TeleportApprovalDto {
                    manifest_id: "tp_inline_once".into(),
                    approved_item_ids: vec!["i1".into()],
                    acknowledged_sensitive_ids: vec![],
                    sha256_digest: sha.clone(),
                    approved_at_ms: 2,
                },
                manifest: Some(inline.clone()),
                archive_b64: archive_b64.clone(),
            })
            .expect_err("concurrent import must be blocked");
        assert!(race_err.message().contains("in progress"));
        svc.cache.write().in_flight.remove("tp_inline_once");

        // 2. First valid inline import succeeds.
        let ok = svc
            .import(&TeleportImportRequest {
                approval: TeleportApprovalDto {
                    manifest_id: "tp_inline_once".into(),
                    approved_item_ids: vec!["i1".into()],
                    acknowledged_sensitive_ids: vec![],
                    sha256_digest: sha.clone(),
                    approved_at_ms: 3,
                },
                manifest: Some(inline.clone()),
                archive_b64: archive_b64.clone(),
            })
            .expect("first inline import succeeds");
        assert_eq!(ok.status, TeleportTransferStatus::Completed);

        // 3. Replaying the same inline manifest_id MUST be rejected!
        let replay = svc
            .import(&TeleportImportRequest {
                approval: TeleportApprovalDto {
                    manifest_id: "tp_inline_once".into(),
                    approved_item_ids: vec!["i1".into()],
                    acknowledged_sensitive_ids: vec![],
                    sha256_digest: sha,
                    approved_at_ms: 4,
                },
                manifest: Some(inline),
                archive_b64,
            })
            .expect_err("inline manifest replay must be rejected");
        assert!(replay.message().contains("already been consumed"));

        // 4. Attempting to re-inspect with the consumed manifest_id MUST also be rejected!
        let reinspect = svc
            .inspect(&TeleportInspectRequest {
                manifest_id: Some("tp_inline_once".into()),
                source_app: "Host".into(),
                target_sandbox_id: "sb-4".into(),
                ..Default::default()
            })
            .expect_err("re-inspecting consumed manifest_id must be rejected");
        assert!(reinspect.message().contains("already been consumed"));
    }
}
