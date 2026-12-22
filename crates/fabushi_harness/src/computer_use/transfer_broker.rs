//! Staged, manifest-verified artifact transfer broker (`StagedTransferBroker`).
//!
//! Security & durability invariants:
//! - Hard ceilings: `256 KiB` chunk size, `1 GiB` total bytes, `10,000` entries per transfer.
//! - Path confinement (`validate_safe_transfer_path`): rejects leading `/`, `..`, `.stage-*`,
//!   `.backup-*`, control chars, trailing space/dot, component len > 200, path len > 1024,
//!   Windows forbidden chars `\:*?"<>|`, and Windows reserved device names (`CON`, `PRN`, `AUX`,
//!   `NUL`, `COM0..9`, `LPT0..9`).
//! - Manifest validation: entry 0 must be `"."`, topological parent-before-child ordering,
//!   case-insensitive collision rejection, exact lowercase 64-hex SHA-256, overflow-safe total cap.
//! - Idempotent chunk resumption: `offset == size` appends, `offset < size` verifies byte-for-byte
//!   equality (`transfer_chunk_conflict` on mismatch), `offset > size` fails (`transfer_offset_invalid`).
//! - **Mandatory explicit human approval on `overwrite == true`** — NEVER bypassed even when
//!   `approve_tools == true`.
//! - Pre-rename `.stage-<id>` SHA-256 re-verification + `.backup-<id>` swap + `publication.lock`
//!   crash detection (reporting `Unknown` instead of blind republish).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use fs2::FileExt;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::atomic_io::write_file_atomic;

/// Fixed chunk size for staged transfer writes (256 KiB).
pub const TRANSFER_CHUNK_BYTES: usize = 256 * 1024;
/// Hard ceiling on total bytes across a single staged transfer (1 GiB).
pub const TRANSFER_MAX_BYTES: u64 = 1024 * 1024 * 1024;
/// Hard ceiling on total manifest entries per transfer.
pub const TRANSFER_MAX_ENTRIES: usize = 10_000;
/// Maximum allowed concurrent remote publication slots.
pub const MAX_REMOTE_CONCURRENT_TRANSFERS: usize = 4;
/// Maximum path length for relative transfer entries.
pub const MAX_TRANSFER_PATH_LEN: usize = 1_024;
/// Maximum single path component length.
pub const MAX_TRANSFER_COMPONENT_LEN: usize = 200;

const WINDOWS_RESERVED_DEVICES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM2", "COM3", "COM4",
    "COM5", "COM6", "COM7", "COM8", "COM9", "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5",
    "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Entry kind inside a [`TransferManifestEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferEntryKind {
    Dir,
    File,
}

/// Single entry inside a topologically ordered transfer manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferManifestEntry {
    pub path: String,
    pub kind: TransferEntryKind,
    #[serde(default)]
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Lifecycle state of a staged transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    Staging,
    Publishing,
    Completed,
    Cancelled,
    Unknown,
}

/// Approval provenance recorded on a transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransferApprovalProvenance {
    Explicit { request_id: String, call_id: String },
    TaskPreApproved,
}

/// Durable transfer metadata record persisted alongside staged files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedTransferRecord {
    pub transfer_id: String,
    pub scope: String,
    pub call_id: String,
    pub destination_rel_path: String,
    pub overwrite: bool,
    pub state: TransferState,
    pub entries: Vec<TransferManifestEntry>,
    pub bytes_received: HashMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_rel_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<TransferApprovalProvenance>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Canonical transfer errors (scrubbed safe error codes).
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TransferBrokerError {
    #[error("transfer_invalid_path: {reason}")]
    InvalidPath { reason: String },
    #[error("transfer_invalid_manifest: {reason}")]
    InvalidManifest { reason: String },
    #[error("transfer_overwrite_approval_required: overwrite=true always requires explicit human approval even when approve_tools is enabled")]
    OverwriteApprovalRequired,
    #[error("transfer_destination_exists: destination `{path}` already exists and overwrite is false")]
    DestinationExists { path: String },
    #[error("transfer_path_conflict: overlapping active transfer on `{path}`")]
    PathConflict { path: String },
    #[error("transfer_not_found: unknown transfer `{transfer_id}`")]
    NotFound { transfer_id: String },
    #[error("transfer_arguments_changed: resume arguments mismatch for `{transfer_id}`")]
    ArgumentsChanged { transfer_id: String },
    #[error("transfer_offset_invalid: offset {offset} > current size {current_size}")]
    OffsetInvalid { offset: u64, current_size: u64 },
    #[error("transfer_chunk_conflict: duplicate chunk at offset {offset} bytes differ")]
    ChunkConflict { offset: u64 },
    #[error("transfer_chunk_too_large: chunk {len} exceeds {TRANSFER_CHUNK_BYTES}")]
    ChunkTooLarge { len: usize },
    #[error("transfer_digest_mismatch: file `{path}` failed SHA-256 verification")]
    DigestMismatch { path: String },
    #[error("transfer_outcome_unknown: transfer `{transfer_id}` crashed during publication and requires inspection")]
    OutcomeUnknown { transfer_id: String },
    #[error("transfer_io_error: {reason}")]
    Io { reason: String },
}

impl TransferBrokerError {
    pub fn safe_code(&self) -> &'static str {
        match self {
            Self::InvalidPath { .. } => "transfer_invalid_path",
            Self::InvalidManifest { .. } => "transfer_invalid_manifest",
            Self::OverwriteApprovalRequired => "transfer_overwrite_approval_required",
            Self::DestinationExists { .. } => "transfer_destination_exists",
            Self::PathConflict { .. } => "transfer_path_conflict",
            Self::NotFound { .. } => "transfer_not_found",
            Self::ArgumentsChanged { .. } => "transfer_arguments_changed",
            Self::OffsetInvalid { .. } => "transfer_offset_invalid",
            Self::ChunkConflict { .. } => "transfer_chunk_conflict",
            Self::ChunkTooLarge { .. } => "transfer_chunk_too_large",
            Self::DigestMismatch { .. } => "transfer_digest_mismatch",
            Self::OutcomeUnknown { .. } => "transfer_outcome_unknown",
            Self::Io { .. } => "transfer_io_error",
        }
    }
}

/// Validates a relative transfer path against POSIX & Windows confinement hazards.
pub fn validate_safe_transfer_path(rel_path: &str, allow_dot_root: bool) -> Result<(), TransferBrokerError> {
    if rel_path.is_empty() || rel_path.len() > MAX_TRANSFER_PATH_LEN {
        return Err(TransferBrokerError::InvalidPath {
            reason: format!("path length must be in 1..={MAX_TRANSFER_PATH_LEN}"),
        });
    }
    if rel_path == "." {
        if allow_dot_root {
            return Ok(());
        }
        return Err(TransferBrokerError::InvalidPath {
            reason: "destination path cannot be `.`".to_string(),
        });
    }
    if rel_path.starts_with('/') || rel_path.ends_with('/') || rel_path.contains("//") {
        return Err(TransferBrokerError::InvalidPath {
            reason: "path must be clean relative POSIX segments without leading/trailing/double slashes".to_string(),
        });
    }
    for part in rel_path.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.len() > MAX_TRANSFER_COMPONENT_LEN
            || part.starts_with(".stage-")
            || part.starts_with(".backup-")
            || part.ends_with(' ')
            || part.ends_with('.')
        {
            return Err(TransferBrokerError::InvalidPath {
                reason: format!("forbidden path component `{part}`"),
            });
        }
        if part.chars().any(|c| {
            (c as u32) < 32 || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        }) {
            return Err(TransferBrokerError::InvalidPath {
                reason: format!("path component `{part}` contains control or Windows-forbidden char"),
            });
        }
        let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
        if WINDOWS_RESERVED_DEVICES.contains(&stem.as_str()) {
            return Err(TransferBrokerError::InvalidPath {
                reason: format!("path component `{part}` matches Windows reserved device name"),
            });
        }
    }
    Ok(())
}

/// Validates manifest topological order, case-insensitive uniqueness, SHA-256 format, and caps.
pub fn validate_transfer_manifest(entries: &[TransferManifestEntry]) -> Result<u64, TransferBrokerError> {
    if entries.is_empty() || entries.len() > TRANSFER_MAX_ENTRIES {
        return Err(TransferBrokerError::InvalidManifest {
            reason: format!("manifest entry count ({}) must be in 1..={TRANSFER_MAX_ENTRIES}", entries.len()),
        });
    }
    if entries[0].path != "." || entries[0].kind != TransferEntryKind::Dir {
        return Err(TransferBrokerError::InvalidManifest {
            reason: "entry 0 must be directory `.`".to_string(),
        });
    }
    let mut seen_lower: HashSet<String> = HashSet::with_capacity(entries.len());
    let mut seen_dirs: HashSet<String> = HashSet::new();
    let mut total_bytes: u64 = 0;

    for (idx, e) in entries.iter().enumerate() {
        validate_safe_transfer_path(&e.path, idx == 0)?;
        let lower = e.path.to_ascii_lowercase();
        if !seen_lower.insert(lower) {
            return Err(TransferBrokerError::InvalidManifest {
                reason: format!("case-insensitive path collision on `{}`", e.path),
            });
        }
        if idx > 0 {
            let parent = match e.path.rsplit_once('/') {
                Some((p, _)) => p,
                None => ".",
            };
            if !seen_dirs.contains(parent) {
                return Err(TransferBrokerError::InvalidManifest {
                    reason: format!("parent directory `{parent}` must precede `{}`", e.path),
                });
            }
        }
        match e.kind {
            TransferEntryKind::Dir => {
                if e.size != 0 || e.sha256.is_some() {
                    return Err(TransferBrokerError::InvalidManifest {
                        reason: format!("directory `{}` must have size 0 and no sha256", e.path),
                    });
                }
                seen_dirs.insert(e.path.clone());
            }
            TransferEntryKind::File => {
                let Some(hex_digest) = e.sha256.as_deref() else {
                    return Err(TransferBrokerError::InvalidManifest {
                        reason: format!("file `{}` missing sha256", e.path),
                    });
                };
                if hex_digest.len() != 64
                    || !hex_digest
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(TransferBrokerError::InvalidManifest {
                        reason: format!("file `{}` sha256 must be 64 lowercase hex chars", e.path),
                    });
                }
                if e.size > TRANSFER_MAX_BYTES.saturating_sub(total_bytes) {
                    return Err(TransferBrokerError::InvalidManifest {
                        reason: format!("manifest total bytes exceed {TRANSFER_MAX_BYTES}"),
                    });
                }
                total_bytes += e.size;
            }
        }
    }
    Ok(total_bytes)
}

/// Computes deterministic `transfer_id = sha256(scope || "\0" || call_id)`.
pub fn deterministic_transfer_id(scope: &str, call_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(scope.as_bytes());
    hasher.update(b"\0");
    hasher.update(call_id.as_bytes());
    hex::encode(hasher.finalize())
}

/// Returns `true` when two case-folded relative paths overlap (identical, ancestor, or descendant).
pub fn transfer_paths_overlap(a: &str, b: &str) -> bool {
    let al = a.to_ascii_lowercase();
    let bl = b.to_ascii_lowercase();
    al == bl
        || al.starts_with(&format!("{bl}/"))
        || bl.starts_with(&format!("{al}/"))
}

/// Host-side staged file transfer broker with path-overlap locking, crash detection, and
/// mandatory explicit overwrite approval.
pub struct StagedTransferBroker {
    root_dir: PathBuf,
    active_paths: Mutex<HashMap<String, String>>,
}

impl StagedTransferBroker {
    pub fn new(root_dir: impl Into<PathBuf>) -> Result<Self, TransferBrokerError> {
        let root = root_dir.into();
        fs::create_dir_all(&root).map_err(|e| TransferBrokerError::Io {
            reason: e.to_string(),
        })?;
        Ok(Self {
            root_dir: root,
            active_paths: Mutex::new(HashMap::new()),
        })
    }

    fn scope_dir(&self, scope: &str) -> Result<PathBuf, TransferBrokerError> {
        validate_safe_transfer_path(scope, false)?;
        let dir = self.root_dir.join(scope);
        fs::create_dir_all(&dir).map_err(|e| TransferBrokerError::Io {
            reason: e.to_string(),
        })?;
        Ok(dir)
    }

    fn meta_path(&self, scope: &str, transfer_id: &str) -> Result<PathBuf, TransferBrokerError> {
        Ok(self.scope_dir(scope)?.join(format!(".meta-{transfer_id}.json")))
    }

    fn stage_dir(&self, scope: &str, transfer_id: &str) -> Result<PathBuf, TransferBrokerError> {
        Ok(self.scope_dir(scope)?.join(format!(".stage-{transfer_id}")))
    }

    fn pub_lock_path(&self, scope: &str, transfer_id: &str) -> Result<PathBuf, TransferBrokerError> {
        Ok(self.scope_dir(scope)?.join(format!(".publock-{transfer_id}.lock")))
    }

    fn save_record(&self, rec: &StagedTransferRecord) -> Result<(), TransferBrokerError> {
        let path = self.meta_path(&rec.scope, &rec.transfer_id)?;
        let raw = serde_json::to_vec_pretty(rec).map_err(|e| TransferBrokerError::Io {
            reason: e.to_string(),
        })?;
        write_file_atomic(&path, &raw, true).map_err(|e| TransferBrokerError::Io {
            reason: e.to_string(),
        })
    }

    fn load_record(&self, scope: &str, transfer_id: &str) -> Result<StagedTransferRecord, TransferBrokerError> {
        let path = self.meta_path(scope, transfer_id)?;
        let raw = fs::read(&path).map_err(|_| TransferBrokerError::NotFound {
            transfer_id: transfer_id.to_string(),
        })?;
        serde_json::from_slice(&raw).map_err(|e| TransferBrokerError::Io {
            reason: e.to_string(),
        })
    }

    /// Starts (or idempotently resumes) a staged transfer.
    ///
    /// **Security rule**: when `overwrite == true`, `explicit_approval` MUST be `Some(...)` even
    /// if `task_approve_tools` is `true`!
    #[allow(clippy::too_many_arguments)]
    pub fn begin_transfer(
        &self,
        scope: &str,
        call_id: &str,
        destination_rel_path: &str,
        overwrite: bool,
        task_approve_tools: bool,
        explicit_approval: Option<(String, String)>,
        entries: Vec<TransferManifestEntry>,
    ) -> Result<StagedTransferRecord, TransferBrokerError> {
        validate_safe_transfer_path(destination_rel_path, false)?;
        validate_transfer_manifest(&entries)?;

        let approval = if overwrite {
            let Some((req_id, cid)) = explicit_approval else {
                return Err(TransferBrokerError::OverwriteApprovalRequired);
            };
            Some(TransferApprovalProvenance::Explicit {
                request_id: req_id,
                call_id: cid,
            })
        } else if let Some((req_id, cid)) = explicit_approval {
            Some(TransferApprovalProvenance::Explicit {
                request_id: req_id,
                call_id: cid,
            })
        } else if task_approve_tools {
            Some(TransferApprovalProvenance::TaskPreApproved)
        } else {
            None
        };

        let transfer_id = deterministic_transfer_id(scope, call_id);
        if let Ok(existing) = self.load_record(scope, &transfer_id) {
            if existing.destination_rel_path != destination_rel_path
                || existing.overwrite != overwrite
                || existing.entries != entries
            {
                return Err(TransferBrokerError::ArgumentsChanged { transfer_id });
            }
            return Ok(existing);
        }

        let scope_key = format!("{scope}/{destination_rel_path}");
        {
            let mut active = self.active_paths.lock();
            if active
                .iter()
                .any(|(tid, p)| tid != &transfer_id && transfer_paths_overlap(p, &scope_key))
            {
                return Err(TransferBrokerError::PathConflict {
                    path: destination_rel_path.to_string(),
                });
            }
            active.insert(transfer_id.clone(), scope_key);
        }

        let stage = self.stage_dir(scope, &transfer_id)?;
        fs::create_dir_all(&stage).map_err(|e| TransferBrokerError::Io {
            reason: e.to_string(),
        })?;
        for e in &entries {
            if e.kind == TransferEntryKind::Dir && e.path != "." {
                fs::create_dir_all(stage.join(&e.path)).map_err(|err| TransferBrokerError::Io {
                    reason: err.to_string(),
                })?;
            }
        }

        let now = Utc::now().timestamp_millis();
        let rec = StagedTransferRecord {
            transfer_id,
            scope: scope.to_string(),
            call_id: call_id.to_string(),
            destination_rel_path: destination_rel_path.to_string(),
            overwrite,
            state: TransferState::Staging,
            entries,
            bytes_received: HashMap::new(),
            backup_rel_path: None,
            approval,
            created_at_ms: now,
            updated_at_ms: now,
        };
        self.save_record(&rec)?;
        Ok(rec)
    }

    /// Writes a chunk idempotently into the transfer's staging tree.
    pub fn write_chunk(
        &self,
        scope: &str,
        transfer_id: &str,
        entry_path: &str,
        offset: u64,
        data: &[u8],
    ) -> Result<u64, TransferBrokerError> {
        if data.len() > TRANSFER_CHUNK_BYTES {
            return Err(TransferBrokerError::ChunkTooLarge { len: data.len() });
        }
        validate_safe_transfer_path(entry_path, false)?;
        let mut rec = self.load_record(scope, transfer_id)?;
        if !rec
            .entries
            .iter()
            .any(|e| e.kind == TransferEntryKind::File && e.path == entry_path)
        {
            return Err(TransferBrokerError::InvalidPath {
                reason: format!("file `{entry_path}` not declared in transfer manifest"),
            });
        }
        let target = self.stage_dir(scope, transfer_id)?.join(entry_path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| TransferBrokerError::Io {
                reason: e.to_string(),
            })?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&target)
            .map_err(|e| TransferBrokerError::Io {
                reason: e.to_string(),
            })?;
        let current_size = file
            .metadata()
            .map_err(|e| TransferBrokerError::Io {
                reason: e.to_string(),
            })?
            .len();

        if offset > current_size {
            return Err(TransferBrokerError::OffsetInvalid {
                offset,
                current_size,
            });
        }
        if offset < current_size {
            let overlap = ((current_size - offset) as usize).min(data.len());
            let mut existing = vec![0u8; overlap];
            file.seek(SeekFrom::Start(offset))
                .and_then(|_| file.read_exact(&mut existing))
                .map_err(|e| TransferBrokerError::Io {
                    reason: e.to_string(),
                })?;
            if existing != data[..overlap] {
                return Err(TransferBrokerError::ChunkConflict { offset });
            }
            if overlap < data.len() {
                file.seek(SeekFrom::End(0))
                    .and_then(|_| file.write_all(&data[overlap..]))
                    .and_then(|_| file.sync_all())
                    .map_err(|e| TransferBrokerError::Io {
                        reason: e.to_string(),
                    })?;
            }
        } else {
            file.seek(SeekFrom::End(0))
                .and_then(|_| file.write_all(data))
                .and_then(|_| file.sync_all())
                .map_err(|e| TransferBrokerError::Io {
                    reason: e.to_string(),
                })?;
        }
        let new_size = file
            .metadata()
            .map_err(|e| TransferBrokerError::Io {
                reason: e.to_string(),
            })?
            .len();
        rec.bytes_received.insert(entry_path.to_string(), new_size);
        rec.updated_at_ms = Utc::now().timestamp_millis();
        self.save_record(&rec)?;
        Ok(new_size)
    }

    /// Re-verifies every staged file's SHA-256 and atomically publishes `.stage-<id>` into
    /// `destination_rel_path` (backing up existing destination to `.backup-<id>` when approved).
    pub fn finish_transfer(
        &self,
        scope: &str,
        transfer_id: &str,
    ) -> Result<StagedTransferRecord, TransferBrokerError> {
        let mut rec = self.observe_status(scope, transfer_id)?;
        if rec.state == TransferState::Completed {
            return Ok(rec);
        }
        if rec.state == TransferState::Unknown {
            return Err(TransferBrokerError::OutcomeUnknown {
                transfer_id: transfer_id.to_string(),
            });
        }

        let stage = self.stage_dir(scope, transfer_id)?;
        for e in &rec.entries {
            if e.kind == TransferEntryKind::File {
                let fpath = stage.join(&e.path);
                let digest = hash_file_sha256(&fpath)?;
                let meta_len = fs::metadata(&fpath)
                    .map_err(|err| TransferBrokerError::Io {
                        reason: err.to_string(),
                    })?
                    .len();
                if meta_len != e.size || e.sha256.as_deref() != Some(digest.as_str()) {
                    return Err(TransferBrokerError::DigestMismatch {
                        path: e.path.clone(),
                    });
                }
            }
        }

        let lock_file = OpenOptions::new()
            .create(true)
            .write(true)
            .open(self.pub_lock_path(scope, transfer_id)?)
            .map_err(|e| TransferBrokerError::Io {
                reason: e.to_string(),
            })?;
        lock_file
            .lock_exclusive()
            .map_err(|e| TransferBrokerError::Io {
                reason: e.to_string(),
            })?;

        let dest = self.scope_dir(scope)?.join(&rec.destination_rel_path);
        if dest.exists() {
            if !rec.overwrite {
                let _ = lock_file.unlock();
                return Err(TransferBrokerError::DestinationExists {
                    path: rec.destination_rel_path.clone(),
                });
            }
            if !matches!(rec.approval, Some(TransferApprovalProvenance::Explicit { .. })) {
                let _ = lock_file.unlock();
                return Err(TransferBrokerError::OverwriteApprovalRequired);
            }
            let backup_name = format!(".backup-{transfer_id}");
            let backup_path = self.scope_dir(scope)?.join(&backup_name);
            rec.backup_rel_path = Some(backup_name);
            rec.state = TransferState::Publishing;
            self.save_record(&rec)?;
            fs::rename(&dest, &backup_path).map_err(|e| TransferBrokerError::Io {
                reason: e.to_string(),
            })?;
        } else {
            rec.state = TransferState::Publishing;
            self.save_record(&rec)?;
        }

        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| TransferBrokerError::Io {
                reason: e.to_string(),
            })?;
        }
        fs::rename(&stage, &dest).map_err(|e| TransferBrokerError::Io {
            reason: e.to_string(),
        })?;
        rec.state = TransferState::Completed;
        rec.updated_at_ms = Utc::now().timestamp_millis();
        self.save_record(&rec)?;
        let _ = lock_file.unlock();
        self.active_paths.lock().remove(transfer_id);
        Ok(rec)
    }

    /// Inspects transfer status, detecting crashed mid-publication workers via non-blocking `flock`
    /// on `publication.lock` and transitioning abandoned `Publishing` transfers to `Unknown`.
    pub fn observe_status(
        &self,
        scope: &str,
        transfer_id: &str,
    ) -> Result<StagedTransferRecord, TransferBrokerError> {
        let mut rec = self.load_record(scope, transfer_id)?;
        if rec.state == TransferState::Publishing {
            let lock_path = self.pub_lock_path(scope, transfer_id)?;
            if let Ok(lock_file) = OpenOptions::new().create(true).write(true).open(&lock_path) {
                if lock_file.try_lock_exclusive().is_ok() {
                    let latest = self.load_record(scope, transfer_id)?;
                    let _ = lock_file.unlock();
                    if latest.state == TransferState::Publishing {
                        rec = latest;
                        rec.state = TransferState::Unknown;
                        rec.updated_at_ms = Utc::now().timestamp_millis();
                        self.save_record(&rec)?;
                        self.active_paths.lock().remove(transfer_id);
                    } else {
                        return Ok(latest);
                    }
                }
            }
        }
        Ok(rec)
    }
}

fn hash_file_sha256(path: &Path) -> Result<String, TransferBrokerError> {
    let mut f = File::open(path).map_err(|e| TransferBrokerError::Io {
        reason: e.to_string(),
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| TransferBrokerError::Io {
            reason: e.to_string(),
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}
