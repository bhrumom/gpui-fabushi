//! Authoritative Layer-1 MiniApp Revision Tree, Diff Engine, SemVer Auto-Bump,
//! and Deterministic `.fapp` Packing (`fabushi_harness::apps::repo`).
//!
//! Pure Rust with zero `git` binary dependency — runs identically on Desktop,
//! Server, CLI, Web/Extension backends, and Mobile UniFFI (iOS & Android, Apple 3.3.2 safe).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::installer::infer_mime_type;
use super::manifest::{
    AppDistributionKind, AppStoreListingSpec, AppTrustTier, FabushiAppManifestV1, ManifestError,
    SemVer, validate_manifest, validate_safe_archive_rel_path,
};
use super::package::{
    FappPackageBuilder, INTEGRITY_PATH, MANIFEST_PATH, MAX_FAPP_FILES, MAX_FAPP_SINGLE_FILE_BYTES,
    MAX_FAPP_UNCOMPRESSED_BYTES, PackageError, SIGNATURE_PATH, extract_safe_zip_entries,
    is_excluded_package_entry, sha256_hex,
};
pub use super::repo_diff::{
    MiniAppFileChangeKind, MiniAppFileDiff, MiniAppUpgradeDiffReport, compute_tree_diff,
    draft_release_notes,
};
use super::reviewer::{ReviewerError, key_id_for_verifying_key};

/// Errors produced by MiniApp revision trees, diffing, SemVer bumping, local git checkpoints,
/// and developer signing key vault synchronization.
#[derive(Debug, Error)]
pub enum RepoError {
    #[error("invalid SemVer `{0}`")]
    InvalidSemVer(String),
    #[error("invalid SemVer bump kind `{0}` (expected patch, minor, or major)")]
    InvalidBumpKind(String),
    #[error("target version `{target}` must be strictly greater than current version `{current}`")]
    VersionRegression { current: String, target: String },
    #[error("invalid repository path `{path}`: {reason}")]
    InvalidPath { path: String, reason: String },
    #[error("revision tree is missing required `manifest.json`")]
    MissingManifest,
    #[error("invalid manifest JSON: {0}")]
    InvalidManifest(String),
    #[error("manifest validation error: {0}")]
    Manifest(#[from] ManifestError),
    #[error("package error: {0}")]
    Package(#[from] PackageError),
    #[error("workspace confinement violation: {0}")]
    WorkspaceConfinement(String),
    #[error("git binary is unavailable: {0}")]
    GitUnavailable(String),
    #[error("git command `{command}` failed: {stderr}")]
    GitCommandFailed { command: String, stderr: String },
    #[error("invalid git commit or ref `{0}`")]
    InvalidCommitRef(String),
    #[error("invalid GitHub remote URL `{0}`")]
    InvalidRemoteUrl(String),
    #[error("developer key vault sync error: {0}")]
    VaultSync(String),
    #[error("reviewer key error: {0}")]
    Reviewer(#[from] ReviewerError),
    #[error("JSON serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Semantic version increment level for MiniApp releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SemVerBumpKind {
    Patch,
    Minor,
    Major,
}

impl SemVerBumpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Patch => "patch",
            Self::Minor => "minor",
            Self::Major => "major",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "patch" => Some(Self::Patch),
            "minor" => Some(Self::Minor),
            "major" => Some(Self::Major),
            _ => None,
        }
    }
}

/// Computes the next strictly increasing SemVer string from `current` using `kind`.
pub fn bump_semver(current: &str, kind: SemVerBumpKind) -> Result<String, RepoError> {
    let parsed = SemVer::parse(current).ok_or_else(|| RepoError::InvalidSemVer(current.into()))?;
    let (major, minor, patch) = match kind {
        SemVerBumpKind::Patch => (
            parsed.major,
            parsed.minor,
            parsed
                .patch
                .checked_add(1)
                .ok_or_else(|| RepoError::InvalidSemVer("patch overflow".to_string()))?,
        ),
        SemVerBumpKind::Minor => (
            parsed.major,
            parsed
                .minor
                .checked_add(1)
                .ok_or_else(|| RepoError::InvalidSemVer("minor overflow".to_string()))?,
            0,
        ),
        SemVerBumpKind::Major => (
            parsed
                .major
                .checked_add(1)
                .ok_or_else(|| RepoError::InvalidSemVer("major overflow".to_string()))?,
            0,
            0,
        ),
    };
    Ok(format!("{major}.{minor}.{patch}"))
}

/// Rich file metadata entry for an item inside a [`MiniAppRevisionTree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppFileEntry {
    pub path: String,
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub is_binary: bool,
    pub mime_type: String,
}

/// Returns `true` if `path` / `bytes` represents a binary (non-UTF-8 text) asset.
pub fn is_likely_binary(path: &str, bytes: &[u8]) -> bool {
    let lower = path.to_ascii_lowercase();
    let binary_ext = [
        ".wasm", ".png", ".jpg", ".jpeg", ".webp", ".gif", ".ico", ".woff", ".woff2", ".ttf",
        ".otf", ".pdf", ".zip", ".fapp", ".mp3", ".mp4", ".ogg", ".wav",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext));
    binary_ext || bytes.contains(&0) || std::str::from_utf8(bytes).is_err()
}

/// Pure-Rust, content-addressable MiniApp revision tree.
///
/// Stores `manifest.json` and all source/asset files keyed by validated POSIX relative paths,
/// excluding auto-generated `integrity.sha256` and `signature.ed25519` metadata files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MiniAppRevisionTree {
    pub files: BTreeMap<String, Vec<u8>>,
}

impl MiniAppRevisionTree {
    /// Constructs a validated revision tree from an arbitrary path-to-bytes map.
    pub fn new(raw_files: BTreeMap<String, Vec<u8>>) -> Result<Self, RepoError> {
        let mut files = BTreeMap::new();
        let mut total_bytes = 0usize;
        for (raw_path, bytes) in raw_files {
            let clean = validate_tree_rel_path(&raw_path)?;
            if clean == INTEGRITY_PATH || clean == SIGNATURE_PATH {
                return Err(RepoError::InvalidPath {
                    path: clean,
                    reason: "reserved .fapp metadata files cannot be stored in a revision tree"
                        .to_string(),
                });
            }
            if bytes.len() > MAX_FAPP_SINGLE_FILE_BYTES {
                return Err(PackageError::SingleFileTooLarge {
                    path: clean,
                    max: MAX_FAPP_SINGLE_FILE_BYTES,
                }
                .into());
            }
            total_bytes = total_bytes.saturating_add(bytes.len());
            if total_bytes > MAX_FAPP_UNCOMPRESSED_BYTES {
                return Err(PackageError::TotalUncompressedTooLarge {
                    max: MAX_FAPP_UNCOMPRESSED_BYTES,
                }
                .into());
            }
            files.insert(clean, bytes);
        }
        enforce_tree_file_count(files.len())?;
        Ok(Self { files })
    }

    /// Safely extracts a [`MiniAppRevisionTree`] from `.fapp` ZIP bytes, rejecting Zip-Slip,
    /// Zip-Bomb, Trojan-Zip, and symlink entries, and excluding `integrity.sha256` & `signature.ed25519`.
    pub fn from_fapp_bytes(fapp_bytes: &[u8]) -> Result<Self, RepoError> {
        let mut files = extract_safe_zip_entries(fapp_bytes)?;
        files.remove(INTEGRITY_PATH);
        files.remove(SIGNATURE_PATH);
        for path in files.keys() {
            validate_tree_rel_path(path)?;
        }
        if !files.contains_key(MANIFEST_PATH) {
            return Err(RepoError::MissingManifest);
        }
        enforce_tree_file_count(files.len())?;
        Ok(Self { files })
    }

    /// Reads a local MiniApp project directory into a [`MiniAppRevisionTree`].
    ///
    /// Respects [`is_excluded_package_entry`], skips `*.fapp`, `integrity.sha256`, and
    /// `signature.ed25519`, rejects symlinks, and enforces `.fapp` size/count limits.
    pub fn from_directory(dir: &Path) -> Result<Self, RepoError> {
        if !dir.is_dir() {
            return Err(RepoError::InvalidPath {
                path: dir.display().to_string(),
                reason: "path does not exist or is not a directory".to_string(),
            });
        }
        let mut files = BTreeMap::new();
        let mut total_bytes = 0usize;
        collect_tree_dir_files(dir, dir, &mut files, &mut total_bytes)?;
        enforce_tree_file_count(files.len())?;
        Ok(Self { files })
    }

    /// Returns a sorted list of [`MiniAppFileEntry`] records with SHA-256, binary flag, and MIME type.
    pub fn entries(&self) -> Vec<MiniAppFileEntry> {
        self.files
            .iter()
            .map(|(path, bytes)| MiniAppFileEntry {
                path: path.clone(),
                bytes: bytes.clone(),
                sha256: sha256_hex(bytes),
                is_binary: is_likely_binary(path, bytes),
                mime_type: infer_mime_type(path).to_string(),
            })
            .collect()
    }

    /// Produces a new [`MiniAppRevisionTree`] by applying validated `deletes` and `upserts`.
    pub fn apply_changes(
        &self,
        upserts: &[(String, Vec<u8>)],
        deletes: &[String],
    ) -> Result<Self, RepoError> {
        let mut next = self.files.clone();
        for raw_del in deletes {
            let clean = validate_tree_rel_path(raw_del)?;
            next.remove(&clean);
        }
        for (raw_path, bytes) in upserts {
            let clean = validate_tree_rel_path(raw_path)?;
            if clean == INTEGRITY_PATH || clean == SIGNATURE_PATH {
                return Err(RepoError::InvalidPath {
                    path: clean,
                    reason: "reserved .fapp metadata files cannot be committed".to_string(),
                });
            }
            if bytes.len() > MAX_FAPP_SINGLE_FILE_BYTES {
                return Err(PackageError::SingleFileTooLarge {
                    path: clean,
                    max: MAX_FAPP_SINGLE_FILE_BYTES,
                }
                .into());
            }
            next.insert(clean, bytes.clone());
        }
        enforce_tree_file_count(next.len())?;
        let mut total_bytes = 0usize;
        for bytes in next.values() {
            total_bytes = total_bytes.saturating_add(bytes.len());
            if total_bytes > MAX_FAPP_UNCOMPRESSED_BYTES {
                return Err(PackageError::TotalUncompressedTooLarge {
                    max: MAX_FAPP_UNCOMPRESSED_BYTES,
                }
                .into());
            }
        }
        Ok(Self { files: next })
    }

    /// Computes a deterministic SHA-256 content hash over sorted `path + sha256(bytes)`.
    pub fn tree_sha256(&self) -> String {
        let mut hasher = Sha256::new();
        for (path, bytes) in &self.files {
            hasher.update(path.as_bytes());
            hasher.update(b"\0");
            hasher.update(sha256_hex(bytes).as_bytes());
            hasher.update(b"\n");
        }
        hex::encode(hasher.finalize())
    }

    /// Parses `manifest.json` from this revision tree.
    pub fn manifest(&self) -> Result<FabushiAppManifestV1, RepoError> {
        let raw = self
            .files
            .get(MANIFEST_PATH)
            .ok_or(RepoError::MissingManifest)?;
        serde_json::from_slice(raw).map_err(|e| RepoError::InvalidManifest(e.to_string()))
    }

    /// Increments `manifest.json` version (using `explicit` if supplied or `kind`), updates
    /// `listing.releaseNotes`, re-validates the manifest, and returns `(old_ver, new_ver, final_release_notes)`.
    pub fn bump_version(
        &mut self,
        kind: SemVerBumpKind,
        explicit: Option<&str>,
        release_notes: Option<&str>,
    ) -> Result<(String, String, String), RepoError> {
        let mut manifest = self.manifest()?;
        let old_ver = manifest.version.clone();
        let new_ver = match explicit.map(str::trim).filter(|s| !s.is_empty()) {
            Some(target) => {
                let cur_sv = SemVer::parse(&old_ver)
                    .ok_or_else(|| RepoError::InvalidSemVer(old_ver.clone()))?;
                let next_sv = SemVer::parse(target)
                    .ok_or_else(|| RepoError::InvalidSemVer(target.to_string()))?;
                if next_sv <= cur_sv {
                    return Err(RepoError::VersionRegression {
                        current: old_ver,
                        target: target.to_string(),
                    });
                }
                target.to_string()
            }
            None => bump_semver(&old_ver, kind)?,
        };

        let final_release_notes = release_notes
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("Release v{new_ver} (updated from v{old_ver})."));

        manifest.version = new_ver.clone();
        let listing = manifest
            .listing
            .get_or_insert_with(AppStoreListingSpec::default);
        listing.release_notes = Some(final_release_notes.clone());
        validate_manifest(&manifest)?;

        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        self.files.insert(MANIFEST_PATH.to_string(), manifest_bytes);
        Ok((old_ver, new_ver, final_release_notes))
    }

    /// Packs this tree as an unsigned `LocalDev` `.fapp` archive for isolated live preview.
    pub fn pack_preview_fapp(&self) -> Result<(Vec<u8>, FabushiAppManifestV1), RepoError> {
        let mut manifest = self.manifest()?;
        manifest.trust_tier = AppTrustTier::LocalDev;
        manifest.distribution_kind = AppDistributionKind::FappBundle;
        validate_manifest(&manifest)?;

        let mut builder = FappPackageBuilder::new(manifest.clone())?;
        for (path, bytes) in &self.files {
            if matches!(
                path.as_str(),
                MANIFEST_PATH | INTEGRITY_PATH | SIGNATURE_PATH
            ) {
                continue;
            }
            builder.add_file(path, bytes.clone())?;
        }
        let fapp_bytes = builder.build_unsigned()?;
        Ok((fapp_bytes, manifest))
    }

    /// Packs this tree as an Ed25519-signed Store `.fapp` archive.
    ///
    /// Promotes `LocalDev` to `Community` while preserving admin-assigned `Verified` / `Official`
    /// tiers, disables `allow_localhost`, records `author.public_key_id`, and signs `integrity.sha256`.
    pub fn pack_signed_store_fapp(
        &self,
        signing_key: &SigningKey,
        key_id: Option<&str>,
    ) -> Result<(Vec<u8>, FabushiAppManifestV1), RepoError> {
        let mut manifest = self.manifest()?;
        if !matches!(
            manifest.trust_tier,
            AppTrustTier::Verified | AppTrustTier::Official
        ) {
            manifest.trust_tier = AppTrustTier::Community;
        }
        manifest.distribution_kind = AppDistributionKind::FappBundle;
        manifest.network.allow_localhost = false;

        let resolved_key_id = key_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| key_id_for_verifying_key(&signing_key.verifying_key()));
        manifest.author.public_key_id = Some(resolved_key_id.clone());
        validate_manifest(&manifest)?;

        let mut builder = FappPackageBuilder::new(manifest.clone())?;
        for (path, bytes) in &self.files {
            if matches!(
                path.as_str(),
                MANIFEST_PATH | INTEGRITY_PATH | SIGNATURE_PATH
            ) {
                continue;
            }
            builder.add_file(path, bytes.clone())?;
        }
        let fapp_bytes = builder.build_signed(signing_key, resolved_key_id)?;
        Ok((fapp_bytes, manifest))
    }
}

fn validate_tree_rel_path(raw: &str) -> Result<String, RepoError> {
    let clean = validate_safe_archive_rel_path(raw).map_err(|reason| RepoError::InvalidPath {
        path: raw.to_string(),
        reason,
    })?;
    if clean.split('/').any(is_excluded_package_entry) {
        return Err(RepoError::InvalidPath {
            path: clean,
            reason: "path contains VCS/editor/build-artifact excluded entry".to_string(),
        });
    }
    Ok(clean)
}

fn enforce_tree_file_count(count: usize) -> Result<(), RepoError> {
    let max_content = MAX_FAPP_FILES.saturating_sub(2);
    if count > max_content {
        return Err(PackageError::TooManyFiles {
            count,
            max: max_content,
        }
        .into());
    }
    Ok(())
}

fn collect_tree_dir_files(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
    total_bytes: &mut usize,
) -> Result<(), RepoError> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return Err(PackageError::UnsafeArchiveEntry {
                path: path.display().to_string(),
                reason: "symlinks are forbidden in MiniApp revision trees".to_string(),
            }
            .into());
        }
        if entry
            .file_name()
            .to_str()
            .is_some_and(is_excluded_package_entry)
        {
            continue;
        }
        if meta.is_dir() {
            collect_tree_dir_files(root, &path, out, total_bytes)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| RepoError::InvalidPath {
                    path: path.display().to_string(),
                    reason: e.to_string(),
                })?;
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if matches!(rel_str.as_str(), INTEGRITY_PATH | SIGNATURE_PATH) {
                continue;
            }
            if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("fapp"))
            {
                continue;
            }
            let clean = validate_tree_rel_path(&rel_str)?;
            if meta.len() > MAX_FAPP_SINGLE_FILE_BYTES as u64 {
                return Err(PackageError::SingleFileTooLarge {
                    path: clean,
                    max: MAX_FAPP_SINGLE_FILE_BYTES,
                }
                .into());
            }
            let bytes = fs::read(&path)?;
            if bytes.len() > MAX_FAPP_SINGLE_FILE_BYTES {
                return Err(PackageError::SingleFileTooLarge {
                    path: clean,
                    max: MAX_FAPP_SINGLE_FILE_BYTES,
                }
                .into());
            }
            *total_bytes = total_bytes.saturating_add(bytes.len());
            if *total_bytes > MAX_FAPP_UNCOMPRESSED_BYTES {
                return Err(PackageError::TotalUncompressedTooLarge {
                    max: MAX_FAPP_UNCOMPRESSED_BYTES,
                }
                .into());
            }
            out.insert(clean, bytes);
        }
    }
    Ok(())
}
