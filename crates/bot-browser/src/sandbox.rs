//! Per-session role-segregated browser sandbox (`uploads/`, `references/`, `downloads/`).
//!
//! Security model:
//! - Each browser subagent session receives an isolated `0o700` sandbox rooted at
//!   `<data_dir>/browser-sandboxes/<sha256_prefix(session_id)>/`.
//! - `uploads/`: host-staged files destined for `<input type="file">`. The subagent never reads
//!   this directory directly and may only pass single-segment filenames; cleared automatically on
//!   cross-origin navigation and on turn/session completion.
//! - `references/`: host-staged read-only reference documents and screenshots.
//! - `downloads/`: isolated per-session browser download directory that never pollutes user
//!   `~/Downloads` by default, rejects dangerous executable downloads, and records SHA-256 digests.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use browser_policy::{
    MAX_UPLOAD_FILES_PER_CALL, SandboxPathError, SandboxRole, is_dangerous_download,
    resolve_sandbox_file, sanitize_download_name, validate_single_segment_filename,
    validate_upload_batch_count, validate_upload_file_size, verify_local_path, verify_within_root,
};
use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::types::{BotBrowserError, NormalizedOrigin};

const SANDBOX_PARENT_DIR: &str = "browser-sandboxes";
const SESSION_HASH_HEX_LEN: usize = 32;

/// Recorded file saved inside a session's isolated `downloads/` sandbox directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxDownloadRecord {
    pub file_name: String,
    pub sandbox_path: PathBuf,
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    pub downloaded_at_ms: i64,
}

/// Summary returned by sandbox cleanup and origin-change hooks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxCleanupReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_origin: Option<String>,
    pub origin_changed: bool,
    pub removed_files: usize,
    pub removed_bytes: u64,
}

/// Role-segregated temporary filesystem sandbox bound to one browser session.
pub struct SessionSandbox {
    session_id: String,
    root: PathBuf,
    active_origin: Mutex<Option<String>>,
    downloads: Mutex<Vec<SandboxDownloadRecord>>,
}

impl std::fmt::Debug for SessionSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionSandbox")
            .field("session_id", &self.session_id)
            .field("root", &self.root)
            .field("active_origin", &*self.active_origin.lock())
            .field("downloads_count", &self.downloads.lock().len())
            .finish()
    }
}

impl SessionSandbox {
    /// Creates (or opens) a role-segregated `0o700` sandbox under
    /// `<data_dir>/browser-sandboxes/<sha256_prefix(session_id)>/`.
    pub fn new(
        data_dir: impl AsRef<Path>,
        session_id: impl Into<String>,
    ) -> Result<Self, BotBrowserError> {
        let session_id = session_id.into();
        if session_id.trim().is_empty() {
            return Err(BotBrowserError::Sandbox(
                "session_id cannot be empty when creating SessionSandbox".to_string(),
            ));
        }
        let hash_prefix = sha256_prefix(&session_id);
        let parent = data_dir.as_ref().join(SANDBOX_PARENT_DIR);
        ensure_private_dir(&parent)?;
        let root = parent.join(hash_prefix);
        Self::from_root(root, session_id)
    }

    /// Creates (or opens) a role-segregated `0o700` sandbox at an explicit `root` directory.
    pub fn from_root(
        root: impl Into<PathBuf>,
        session_id: impl Into<String>,
    ) -> Result<Self, BotBrowserError> {
        let session_id = session_id.into();
        let root = root.into();
        ensure_private_dir(&root)?;
        for role in [
            SandboxRole::Uploads,
            SandboxRole::References,
            SandboxRole::Downloads,
        ] {
            ensure_private_dir(&root.join(role.dir_name()))?;
        }
        let canonical_root = fs::canonicalize(&root).unwrap_or(root);
        Ok(Self {
            session_id,
            root: canonical_root,
            active_origin: Mutex::new(None),
            downloads: Mutex::new(Vec::new()),
        })
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    pub fn uploads_dir(&self) -> PathBuf {
        self.root.join(SandboxRole::Uploads.dir_name())
    }

    pub fn references_dir(&self) -> PathBuf {
        self.root.join(SandboxRole::References.dir_name())
    }

    pub fn downloads_dir(&self) -> PathBuf {
        self.root.join(SandboxRole::Downloads.dir_name())
    }

    pub fn active_origin(&self) -> Option<String> {
        self.active_origin.lock().clone()
    }

    pub fn downloads(&self) -> Vec<SandboxDownloadRecord> {
        self.downloads.lock().clone()
    }

    /// Lists regular single-segment filenames currently staged inside `uploads/`.
    pub fn list_uploads(&self) -> Result<Vec<String>, BotBrowserError> {
        list_role_filenames(&self.root, SandboxRole::Uploads)
    }

    /// Lists regular single-segment filenames currently available inside `references/`.
    pub fn list_references(&self) -> Result<Vec<String>, BotBrowserError> {
        list_role_filenames(&self.root, SandboxRole::References)
    }

    /// Host-only API: stages raw bytes into `uploads/<filename>` after strict filename, size, and
    /// batch-count enforcement.
    pub fn stage_upload_bytes(
        &self,
        filename: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, BotBrowserError> {
        let clean_name = validate_single_segment_filename(filename)?;
        validate_upload_file_size(bytes.len() as u64)?;
        self.ensure_upload_capacity_for(&clean_name)?;
        self.write_role_bytes(SandboxRole::Uploads, &clean_name, bytes)
    }

    /// Host-only API: copies a verified local regular file into `uploads/`.
    pub fn stage_upload_from_path(
        &self,
        source_path: &Path,
        filename_override: Option<&str>,
    ) -> Result<PathBuf, BotBrowserError> {
        let verified_src = verify_source_regular_file(source_path)?;
        let meta = fs::symlink_metadata(&verified_src)?;
        validate_upload_file_size(meta.len())?;

        let target_name = match filename_override {
            Some(override_name) => validate_single_segment_filename(override_name)?,
            None => {
                let raw = Path::new(&verified_src)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or(SandboxPathError::InvalidFileName)?;
                validate_single_segment_filename(raw)?
            }
        };
        self.ensure_upload_capacity_for(&target_name)?;
        self.copy_role_file(SandboxRole::Uploads, Path::new(&verified_src), &target_name)
    }

    /// Host-only API: stages read-only reference bytes into `references/<filename>`.
    pub fn stage_reference_bytes(
        &self,
        filename: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, BotBrowserError> {
        let clean_name = validate_single_segment_filename(filename)?;
        self.write_role_bytes(SandboxRole::References, &clean_name, bytes)
    }

    /// Host-only API: copies a verified local regular file into `references/`.
    pub fn stage_reference_from_path(
        &self,
        source_path: &Path,
        filename_override: Option<&str>,
    ) -> Result<PathBuf, BotBrowserError> {
        let verified_src = verify_source_regular_file(source_path)?;
        let target_name = match filename_override {
            Some(override_name) => validate_single_segment_filename(override_name)?,
            None => {
                let raw = Path::new(&verified_src)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or(SandboxPathError::InvalidFileName)?;
                validate_single_segment_filename(raw)?
            }
        };
        self.copy_role_file(
            SandboxRole::References,
            Path::new(&verified_src),
            &target_name,
        )
    }

    /// Resolves and physically validates a single-segment filename in `uploads/` without following
    /// symlinks, also verifying the file size stays within policy bounds.
    pub fn resolve_upload_file(&self, single_filename: &str) -> Result<PathBuf, BotBrowserError> {
        let verified = resolve_sandbox_file(&self.root, SandboxRole::Uploads, single_filename)?;
        let path = PathBuf::from(&verified.path);
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(SandboxPathError::OutsideSandboxRoot.into());
        }
        validate_upload_file_size(meta.len())?;
        Ok(path)
    }

    /// Resolves and validates a non-empty batch of single-segment upload filenames.
    pub fn resolve_upload_batch(
        &self,
        single_filenames: &[String],
    ) -> Result<Vec<PathBuf>, BotBrowserError> {
        if single_filenames.is_empty() {
            return Err(BotBrowserError::Sandbox(
                "upload file list cannot be empty".to_string(),
            ));
        }
        validate_upload_batch_count(single_filenames.len())?;
        let mut out = Vec::with_capacity(single_filenames.len());
        for name in single_filenames {
            out.push(self.resolve_upload_file(name)?);
        }
        Ok(out)
    }

    /// Resolves and physically validates a single-segment read-only filename in `references/`.
    pub fn resolve_reference_file(
        &self,
        single_filename: &str,
    ) -> Result<PathBuf, BotBrowserError> {
        let verified = resolve_sandbox_file(&self.root, SandboxRole::References, single_filename)?;
        Ok(PathBuf::from(verified.path))
    }

    /// Strictly verifies that `candidate` is an existing regular non-symlink file physically
    /// contained inside this sandbox's `uploads/` directory and within policy size limits.
    pub fn verify_upload_path_contained(
        &self,
        candidate: &Path,
    ) -> Result<PathBuf, BotBrowserError> {
        let uploads_dir = verify_role_dir(&self.root, SandboxRole::Uploads)?;
        let uploads_dir_str = uploads_dir
            .to_str()
            .ok_or(SandboxPathError::OutsideSandboxRoot)?;
        let cand_str = candidate
            .to_str()
            .ok_or(SandboxPathError::OutsideSandboxRoot)?;
        let canonical = verify_within_root(cand_str, uploads_dir_str, true)
            .ok_or(SandboxPathError::OutsideSandboxRoot)?;
        let canon_path = PathBuf::from(&canonical);
        let file_name = canon_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(SandboxPathError::InvalidFileName)?;
        let _ = validate_single_segment_filename(file_name)?;
        // Reject files in subdirectories under uploads/ — only flat single-segment leaves allowed.
        if canon_path.parent() != Some(uploads_dir.as_path()) {
            return Err(SandboxPathError::OutsideSandboxRoot.into());
        }
        let meta = fs::symlink_metadata(&canon_path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(SandboxPathError::OutsideSandboxRoot.into());
        }
        validate_upload_file_size(meta.len())?;
        Ok(canon_path)
    }

    /// Scans `downloads/` for newly landed browser files (e.g. from Chrome CDP fallback),
    /// immediately deletes any dangerous executable/installer files matched by
    /// [`browser_policy::is_dangerous_download`], and hashes/records safe new files.
    pub fn ingest_downloads_dir(
        &self,
        source_origin: Option<&str>,
    ) -> Result<Vec<SandboxDownloadRecord>, BotBrowserError> {
        let downloads_dir = verify_role_dir(&self.root, SandboxRole::Downloads)?;
        let already_recorded: std::collections::HashSet<PathBuf> = self
            .downloads
            .lock()
            .iter()
            .map(|r| r.sandbox_path.clone())
            .collect();

        let mut newly_recorded = Vec::new();
        for entry in fs::read_dir(&downloads_dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                let _ = fs::remove_file(&path);
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let Some(raw_name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            // Skip in-progress Chromium partial downloads.
            if raw_name.ends_with(".crdownload")
                || raw_name.ends_with(".tmp")
                || raw_name.starts_with(".com.google.Chrome.")
            {
                continue;
            }
            let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if already_recorded.contains(&canonical) {
                continue;
            }
            if is_dangerous_download(&raw_name, "") {
                let _ = fs::remove_file(&path);
                continue;
            }
            if let Ok(rec) = self.record_download(&raw_name, &canonical, None, source_origin) {
                newly_recorded.push(rec);
            }
        }
        Ok(newly_recorded)
    }

    /// Validates, isolates, hashes (SHA-256), and records a downloaded file inside `downloads/`.
    ///
    /// Dangerous executables/scripts/installers matched by [`browser_policy::is_dangerous_download`]
    /// are strictly refused and never copied into the sandbox download directory.
    pub fn record_download(
        &self,
        suggested_name: &str,
        source_path: &Path,
        mime: Option<&str>,
        source_origin: Option<&str>,
    ) -> Result<SandboxDownloadRecord, BotBrowserError> {
        let clean_name = validate_download_target_name(suggested_name, mime)?;
        let verified_src = verify_source_regular_file(source_path)?;
        let src_path = PathBuf::from(&verified_src);

        let role_dir = verify_role_dir(&self.root, SandboxRole::Downloads)?;
        let (final_name, dest_path) =
            if src_path.parent().is_some_and(|p| p == role_dir.as_path()) {
                let existing_name = src_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or(SandboxPathError::InvalidFileName)?;
                let validated = validate_download_target_name(existing_name, mime)?;
                let verified = resolve_sandbox_file(&self.root, SandboxRole::Downloads, &validated)?;
                (validated, PathBuf::from(verified.path))
            } else {
                let (candidate_name, mut dest_file) =
                    allocate_unique_sandbox_download_file(&self.root, &clean_name)?;
                let mut reader = open_regular_file_nofollow(&src_path)?;
                if let Err(err) = std::io::copy(&mut reader, &mut dest_file)
                    .and_then(|_| dest_file.sync_all())
                {
                    let _ = fs::remove_file(role_dir.join(&candidate_name));
                    return Err(err.into());
                }
                drop(dest_file);
                let verified =
                    resolve_sandbox_file(&self.root, SandboxRole::Downloads, &candidate_name)?;
                (candidate_name, PathBuf::from(verified.path))
            };

        let (size_bytes, sha256) = hash_file_sha256(&dest_path)?;
        let normalized_origin = source_origin
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                NormalizedOrigin::parse(raw)
                    .map(|o| o.as_str().to_string())
                    .unwrap_or_else(|_| raw.to_string())
            });
        let record = SandboxDownloadRecord {
            file_name: final_name,
            sandbox_path: dest_path,
            size_bytes,
            sha256,
            source_origin: normalized_origin,
            downloaded_at_ms: Utc::now().timestamp_millis(),
        };
        {
            let mut guard = self.downloads.lock();
            if let Some(existing) = guard
                .iter_mut()
                .find(|r| r.sandbox_path == record.sandbox_path)
            {
                *existing = record.clone();
            } else {
                guard.push(record.clone());
            }
        }
        Ok(record)
    }

    /// Convenience helper for isolating and recording in-memory downloaded bytes into `downloads/`.
    pub fn record_download_bytes(
        &self,
        suggested_name: &str,
        bytes: &[u8],
        mime: Option<&str>,
        source_origin: Option<&str>,
    ) -> Result<SandboxDownloadRecord, BotBrowserError> {
        let clean_name = validate_download_target_name(suggested_name, mime)?;
        let role_dir = verify_role_dir(&self.root, SandboxRole::Downloads)?;
        let (final_name, mut dest_file) =
            allocate_unique_sandbox_download_file(&self.root, &clean_name)?;
        if let Err(err) = dest_file
            .write_all(bytes)
            .and_then(|_| dest_file.sync_all())
        {
            let _ = fs::remove_file(role_dir.join(&final_name));
            return Err(err.into());
        }
        drop(dest_file);
        let verified = resolve_sandbox_file(&self.root, SandboxRole::Downloads, &final_name)?;
        let dest_path = PathBuf::from(verified.path);
        let (size_bytes, sha256) = hash_file_sha256(&dest_path)?;
        let normalized_origin = source_origin
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                NormalizedOrigin::parse(raw)
                    .map(|o| o.as_str().to_string())
                    .unwrap_or_else(|_| raw.to_string())
            });
        let record = SandboxDownloadRecord {
            file_name: final_name,
            sandbox_path: dest_path,
            size_bytes,
            sha256,
            source_origin: normalized_origin,
            downloaded_at_ms: Utc::now().timestamp_millis(),
        };
        {
            let mut guard = self.downloads.lock();
            if let Some(existing) = guard
                .iter_mut()
                .find(|r| r.sandbox_path == record.sandbox_path)
            {
                *existing = record.clone();
            } else {
                guard.push(record.clone());
            }
        }
        Ok(record)
    }

    /// Removes all staged files from `uploads/` (never following symlinks).
    pub fn clear_uploads(&self) -> Result<SandboxCleanupReport, BotBrowserError> {
        let (removed_files, removed_bytes) = clear_directory_contents(&self.uploads_dir())?;
        let current_origin = self.active_origin.lock().clone();
        Ok(SandboxCleanupReport {
            previous_origin: current_origin.clone(),
            new_origin: current_origin,
            origin_changed: false,
            removed_files,
            removed_bytes,
        })
    }

    /// Tracks authoritative browser origin transitions and automatically wipes `uploads/` whenever
    /// the page navigates across origins (`previous != Some(new_origin)`).
    ///
    /// Recording the initial origin (`None -> Some(origin)`) does not wipe `uploads/`, allowing
    /// the host to stage user-selected upload files immediately prior to the first navigation.
    pub fn on_origin_changed(&self, new_origin: &str) -> Result<SandboxCleanupReport, BotBrowserError> {
        let normalized_new = normalize_origin_label(new_origin);
        let previous_origin = {
            let mut guard = self.active_origin.lock();
            match (&*guard, normalized_new.as_deref()) {
                (None, Some(new_val)) => {
                    *guard = Some(new_val.to_string());
                    return Ok(SandboxCleanupReport {
                        previous_origin: None,
                        new_origin: Some(new_val.to_string()),
                        origin_changed: false,
                        removed_files: 0,
                        removed_bytes: 0,
                    });
                }
                (Some(prev), Some(new_val)) if prev == new_val => {
                    return Ok(SandboxCleanupReport {
                        previous_origin: Some(prev.clone()),
                        new_origin: Some(new_val.to_string()),
                        origin_changed: false,
                        removed_files: 0,
                        removed_bytes: 0,
                    });
                }
                (prev, Some(new_val)) => {
                    let old = prev.clone();
                    *guard = Some(new_val.to_string());
                    old
                }
                (prev, None) => {
                    let old = prev.clone();
                    *guard = None;
                    old
                }
            }
        };

        let (removed_files, removed_bytes) = clear_directory_contents(&self.uploads_dir())?;
        Ok(SandboxCleanupReport {
            previous_origin,
            new_origin: normalized_new,
            origin_changed: true,
            removed_files,
            removed_bytes,
        })
    }

    /// Removes all files and directories under this session sandbox (`uploads/`, `references/`,
    /// `downloads/`, and the session root itself).
    pub fn cleanup_all(&self) -> Result<SandboxCleanupReport, BotBrowserError> {
        let mut removed_files = 0usize;
        let mut removed_bytes = 0u64;
        for role in [
            SandboxRole::Uploads,
            SandboxRole::References,
            SandboxRole::Downloads,
        ] {
            let dir = self.root.join(role.dir_name());
            if dir.exists() {
                let (files, bytes) = clear_directory_contents(&dir)?;
                removed_files = removed_files.saturating_add(files);
                removed_bytes = removed_bytes.saturating_add(bytes);
            }
        }
        if self.root.exists() {
            let _ = fs::remove_dir_all(&self.root);
        }
        let prev = self.active_origin.lock().take();
        self.downloads.lock().clear();
        Ok(SandboxCleanupReport {
            previous_origin: prev,
            new_origin: None,
            origin_changed: false,
            removed_files,
            removed_bytes,
        })
    }

    fn ensure_upload_capacity_for(&self, clean_name: &str) -> Result<(), BotBrowserError> {
        let existing = list_role_filenames(&self.root, SandboxRole::Uploads)?;
        if existing.iter().any(|name| name == clean_name) {
            return Ok(());
        }
        let next_count = existing.len().saturating_add(1);
        validate_upload_batch_count(next_count)?;
        if next_count > MAX_UPLOAD_FILES_PER_CALL {
            return Err(SandboxPathError::TooManyFiles {
                max: MAX_UPLOAD_FILES_PER_CALL,
            }
            .into());
        }
        Ok(())
    }

    fn write_role_bytes(
        &self,
        role: SandboxRole,
        clean_name: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, BotBrowserError> {
        let role_dir = verify_role_dir(&self.root, role)?;
        let target = role_dir.join(clean_name);
        refuse_existing_symlink(&target)?;
        write_bytes_private(&target, bytes)?;
        let verified = resolve_sandbox_file(&self.root, role, clean_name)?;
        Ok(PathBuf::from(verified.path))
    }

    fn copy_role_file(
        &self,
        role: SandboxRole,
        src_path: &Path,
        clean_name: &str,
    ) -> Result<PathBuf, BotBrowserError> {
        let role_dir = verify_role_dir(&self.root, role)?;
        let target = role_dir.join(clean_name);
        refuse_existing_symlink(&target)?;
        copy_regular_file_private(src_path, &target)?;
        let verified = resolve_sandbox_file(&self.root, role, clean_name)?;
        Ok(PathBuf::from(verified.path))
    }
}

pub fn sha256_prefix(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hex::encode(hasher.finalize());
    digest[..SESSION_HASH_HEX_LEN.min(digest.len())].to_string()
}

fn normalize_origin_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return None;
    }
    if let Ok(norm) = NormalizedOrigin::parse(trimmed) {
        return Some(norm.as_str().to_string());
    }
    Some(trimmed.to_ascii_lowercase())
}

fn ensure_private_dir(path: &Path) -> Result<(), BotBrowserError> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(SandboxPathError::OutsideSandboxRoot.into());
        }
    } else {
        fs::create_dir_all(path)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn verify_role_dir(root: &Path, role: SandboxRole) -> Result<PathBuf, BotBrowserError> {
    let root_str = root.to_str().ok_or(SandboxPathError::OutsideSandboxRoot)?;
    let verified_root = verify_local_path(root_str).map_err(|_| SandboxPathError::OutsideSandboxRoot)?;
    if !verified_root.is_dir {
        return Err(SandboxPathError::OutsideSandboxRoot.into());
    }
    let role_path = Path::new(&verified_root.path).join(role.dir_name());
    let role_str = role_path
        .to_str()
        .ok_or(SandboxPathError::OutsideSandboxRoot)?;
    let verified_role = verify_within_root(role_str, &verified_root.path, false)
        .ok_or(SandboxPathError::OutsideSandboxRoot)?;
    let meta = verify_local_path(&verified_role).map_err(|_| SandboxPathError::OutsideSandboxRoot)?;
    if !meta.is_dir {
        return Err(SandboxPathError::OutsideSandboxRoot.into());
    }
    Ok(PathBuf::from(meta.path))
}

fn verify_source_regular_file(source_path: &Path) -> Result<String, BotBrowserError> {
    let src_str = source_path
        .to_str()
        .ok_or(SandboxPathError::OutsideSandboxRoot)?;
    let verified = verify_local_path(src_str).map_err(|err| {
        BotBrowserError::Sandbox(format!(
            "source file '{}' failed local path verification: {err:?}",
            source_path.display()
        ))
    })?;
    if !verified.is_file {
        return Err(BotBrowserError::Sandbox(format!(
            "source path '{}' is not a regular file",
            source_path.display()
        )));
    }
    Ok(verified.path)
}

fn refuse_existing_symlink(path: &Path) -> Result<(), BotBrowserError> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || meta.is_dir() {
            return Err(SandboxPathError::OutsideSandboxRoot.into());
        }
    }
    Ok(())
}

fn open_regular_file_nofollow(path: &Path) -> Result<File, BotBrowserError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|err| {
                if err.raw_os_error() == Some(libc::ELOOP) {
                    BotBrowserError::from(SandboxPathError::OutsideSandboxRoot)
                } else {
                    BotBrowserError::from(err)
                }
            })?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(SandboxPathError::OutsideSandboxRoot.into());
        }
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(SandboxPathError::OutsideSandboxRoot.into());
        }
        Ok(File::open(path)?)
    }
}

fn open_write_file_nofollow(path: &Path, create_new: bool) -> Result<File, std::io::Error> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true);
    if create_new {
        opts.create_new(true);
    } else {
        opts.create(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

fn map_nofollow_open_err(err: std::io::Error) -> BotBrowserError {
    #[cfg(unix)]
    if err.raw_os_error() == Some(libc::ELOOP) {
        return SandboxPathError::OutsideSandboxRoot.into();
    }
    err.into()
}

fn write_bytes_private(path: &Path, bytes: &[u8]) -> Result<(), BotBrowserError> {
    let mut file = open_write_file_nofollow(path, false).map_err(map_nofollow_open_err)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn copy_regular_file_private(src: &Path, dst: &Path) -> Result<(), BotBrowserError> {
    let mut reader = open_regular_file_nofollow(src)?;
    let mut writer = open_write_file_nofollow(dst, false).map_err(map_nofollow_open_err)?;
    std::io::copy(&mut reader, &mut writer)?;
    writer.sync_all()?;
    Ok(())
}

fn validate_download_target_name(
    suggested_name: &str,
    mime: Option<&str>,
) -> Result<String, BotBrowserError> {
    let mime_str = mime.unwrap_or("");
    if is_dangerous_download(suggested_name, mime_str) {
        return Err(SandboxPathError::DangerousDownloadBlocked.into());
    }
    let sanitized = sanitize_download_name(suggested_name);
    if is_dangerous_download(&sanitized, mime_str) {
        return Err(SandboxPathError::DangerousDownloadBlocked.into());
    }
    let clean = validate_single_segment_filename(&sanitized)?;
    Ok(clean)
}

/// Atomically allocates and creates a collision-free file inside `downloads/` using
/// `create_new(true)` + `O_NOFOLLOW` to eliminate check-then-create TOCTOU races.
fn allocate_unique_sandbox_download_file(
    sandbox_root: &Path,
    base_name: &str,
) -> Result<(String, File), BotBrowserError> {
    let (stem, ext) = match base_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s.to_string(), Some(e.to_string())),
        _ => (base_name.to_string(), None),
    };
    let downloads_dir = verify_role_dir(sandbox_root, SandboxRole::Downloads)?;
    for idx in 0..10_000u32 {
        let candidate = if idx == 0 {
            base_name.to_string()
        } else if let Some(ref ext) = ext {
            format!("{stem} ({idx}).{ext}")
        } else {
            format!("{stem} ({idx})")
        };
        let clean = validate_single_segment_filename(&candidate)?;
        let path = downloads_dir.join(&clean);
        match open_write_file_nofollow(&path, true) {
            Ok(file) => return Ok((clean, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(map_nofollow_open_err(err)),
        }
    }
    Err(BotBrowserError::Sandbox(format!(
        "exhausted unique download filenames for '{base_name}'"
    )))
}

fn hash_file_sha256(path: &Path) -> Result<(u64, String), BotBrowserError> {
    let mut file = open_regular_file_nofollow(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        total = total.saturating_add(read as u64);
    }
    Ok((total, hex::encode(hasher.finalize())))
}

fn list_role_filenames(root: &Path, role: SandboxRole) -> Result<Vec<String>, BotBrowserError> {
    let role_dir = verify_role_dir(root, role)?;
    let mut names = Vec::new();
    for entry in fs::read_dir(&role_dir)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            if validate_single_segment_filename(name).is_ok() {
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    Ok(names)
}

fn clear_directory_contents(dir: &Path) -> Result<(usize, u64), BotBrowserError> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(err) => return Err(err.into()),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(SandboxPathError::OutsideSandboxRoot.into());
    }

    let mut removed_files = 0usize;
    let mut removed_bytes = 0u64;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let entry_meta = fs::symlink_metadata(&path)?;
        if entry_meta.file_type().is_symlink() || entry_meta.is_file() {
            let size = if entry_meta.is_file() {
                entry_meta.len()
            } else {
                0
            };
            fs::remove_file(&path)?;
            removed_files = removed_files.saturating_add(1);
            removed_bytes = removed_bytes.saturating_add(size);
        } else if entry_meta.is_dir() {
            let (nested_files, nested_bytes) = clear_directory_contents(&path)?;
            fs::remove_dir(&path)?;
            removed_files = removed_files.saturating_add(nested_files);
            removed_bytes = removed_bytes.saturating_add(nested_bytes);
        }
    }
    Ok((removed_files, removed_bytes))
}
