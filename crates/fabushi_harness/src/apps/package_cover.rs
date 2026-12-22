//! Single-hash `.fapp` proof type ([`PreHashedFappBytes`]), hardened ZIP archive entry
//! extraction, and single-entry fast cover extractors ([`extract_fapp_cover_fast`] and
//! [`extract_verified_fapp_cover_fast`]).

use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::sync::Arc;

use subtle::ConstantTimeEq;
use zip::ZipArchive;

use super::manifest::{
    FabushiAppManifestV1, check_host_api_compatibility, validate_manifest,
    validate_safe_archive_rel_path,
};
use super::package::{
    FappVerificationPolicy, INTEGRITY_PATH, MANIFEST_PATH, MAX_FAPP_COMPRESSED_BYTES,
    MAX_FAPP_COMPRESSION_RATIO, MAX_FAPP_FILES, MAX_FAPP_RATIO_THRESHOLD_BYTES,
    MAX_FAPP_SINGLE_FILE_BYTES, MAX_FAPP_UNCOMPRESSED_BYTES, PackageError, SIGNATURE_PATH,
    sha256_hex, verify_bytes_sha256_ct,
};
use super::package_verify::{verify_package_signature, verify_raw_zip_central_directory};

/// Hard uncompressed ceiling for fast single-entry cover image extraction (4 MiB).
pub const MAX_FAST_COVER_BYTES: usize = 4 * 1024 * 1024;
/// Hard uncompressed ceiling for metadata files read during fast cover extraction (512 KiB).
pub const MAX_FAST_COVER_META_BYTES: usize = 512 * 1024;

/// Immutable `.fapp` archive buffer paired with its verified lowercase 64-hex SHA-256 digest.
///
/// External callers must construct this via [`Self::from_vec`] or [`Self::from_shared`], which
/// computes the `ring::digest::SHA256` digest once. Crate-internal code (such as `SceneDiskCache`
/// immediately after constant-time blob verification) may construct via `from_verified_shared`
/// without rehashing.
#[derive(Debug, Clone)]
pub struct PreHashedFappBytes {
    bytes: Arc<Vec<u8>>,
    sha256: String,
}

impl PreHashedFappBytes {
    /// Computes the SHA-256 digest of `bytes` once and wraps it in a shareable proof.
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        let sha256 = sha256_hex(&bytes);
        Self {
            bytes: Arc::new(bytes),
            sha256,
        }
    }

    /// Computes the SHA-256 digest of shared `bytes` once.
    pub fn from_shared(bytes: Arc<Vec<u8>>) -> Self {
        let sha256 = sha256_hex(&bytes);
        Self { bytes, sha256 }
    }

    /// Crate-internal constructor for bytes already constant-time verified against `verified_sha256`.
    pub(crate) fn from_verified_shared(bytes: Arc<Vec<u8>>, verified_sha256: String) -> Self {
        let clean = verified_sha256.trim().to_ascii_lowercase();
        let sha256 = if clean.len() == 64 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
            clean
        } else {
            sha256_hex(&bytes)
        };
        Self { bytes, sha256 }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn shared_bytes(&self) -> Arc<Vec<u8>> {
        Arc::clone(&self.bytes)
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Constant-time comparison against `expected_hex` with zero hashing.
    pub fn matches_sha256_ct(&self, expected_hex: &str) -> bool {
        let expected = expected_hex.trim().to_ascii_lowercase();
        if self.sha256.len() != expected.len() {
            return false;
        }
        bool::from(self.sha256.as_bytes().ct_eq(expected.as_bytes()))
    }
}

/// Safely unpacks a `.fapp` ZIP archive into memory, enforcing size limits, raw PKZIP
/// central-directory Trojan-Zip checks, symlink rejection, zip-slip protection, and zip-bomb caps.
pub(super) fn extract_safe_zip_entries(
    bytes: &[u8],
) -> Result<BTreeMap<String, Vec<u8>>, PackageError> {
    if bytes.len() > MAX_FAPP_COMPRESSED_BYTES {
        return Err(PackageError::ArchiveTooLarge {
            size: bytes.len(),
            max: MAX_FAPP_COMPRESSED_BYTES,
        });
    }

    verify_raw_zip_central_directory(bytes)?;
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).map_err(|e| PackageError::Zip(e.to_string()))?;
    if archive.len() > MAX_FAPP_FILES {
        return Err(PackageError::TooManyFiles {
            count: archive.len(),
            max: MAX_FAPP_FILES,
        });
    }

    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_uncompressed = 0usize;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| PackageError::Zip(format!("entry #{i}: {e}")))?;
        let raw_name = entry
            .name()
            .map_err(|e| PackageError::UnsafeArchiveEntry {
                path: format!("entry#{i}"),
                reason: format!("invalid UTF-8 archive entry name: {e}"),
            })?
            .into_owned();
        if let Some(mode) = entry.unix_mode()
            && (mode & 0o170000) == 0o120000
        {
            return Err(PackageError::UnsafeArchiveEntry {
                path: raw_name,
                reason: "symlink entry rejected".to_string(),
            });
        }
        if entry.enclosed_name().is_none() {
            return Err(PackageError::UnsafeArchiveEntry {
                path: raw_name,
                reason: "zip-slip path traversal rejected".to_string(),
            });
        }
        if entry.is_dir() {
            let trimmed = raw_name.trim_end_matches('/');
            if !trimmed.is_empty() {
                validate_safe_archive_rel_path(trimmed).map_err(|reason| {
                    PackageError::UnsafeArchiveEntry {
                        path: raw_name,
                        reason,
                    }
                })?;
            }
            continue;
        }
        let clean_path = validate_safe_archive_rel_path(&raw_name).map_err(|reason| {
            PackageError::UnsafeArchiveEntry {
                path: raw_name,
                reason,
            }
        })?;
        if files.contains_key(&clean_path) {
            return Err(PackageError::DuplicateArchiveEntry { path: clean_path });
        }

        let compressed_size = entry.compressed_size();
        let remaining_total = MAX_FAPP_UNCOMPRESSED_BYTES.saturating_sub(total_uncompressed);
        let ratio_cap = MAX_FAPP_RATIO_THRESHOLD_BYTES
            .max(compressed_size.max(1).saturating_mul(MAX_FAPP_COMPRESSION_RATIO));
        let hard_cap = (MAX_FAPP_SINGLE_FILE_BYTES as u64)
            .min(remaining_total as u64)
            .min(ratio_cap);
        let mut buf = Vec::new();
        entry
            .by_ref()
            .take(hard_cap.saturating_add(1))
            .read_to_end(&mut buf)?;
        let uncompressed_len = buf.len() as u64;
        if buf.len() > MAX_FAPP_SINGLE_FILE_BYTES {
            return Err(PackageError::SingleFileTooLarge {
                path: clean_path,
                max: MAX_FAPP_SINGLE_FILE_BYTES,
            });
        }
        if total_uncompressed.saturating_add(buf.len()) > MAX_FAPP_UNCOMPRESSED_BYTES {
            return Err(PackageError::TotalUncompressedTooLarge {
                max: MAX_FAPP_UNCOMPRESSED_BYTES,
            });
        }
        let denom = compressed_size.max(1);
        if uncompressed_len > hard_cap
            || (uncompressed_len > MAX_FAPP_RATIO_THRESHOLD_BYTES
                && uncompressed_len > denom.saturating_mul(MAX_FAPP_COMPRESSION_RATIO))
        {
            return Err(PackageError::ZipBombSuspected {
                path: clean_path,
                ratio: uncompressed_len.div_ceil(denom),
            });
        }
        total_uncompressed = total_uncompressed.saturating_add(buf.len());
        files.insert(clean_path, buf);
    }

    Ok(files)
}

fn read_zip_entry_hardened(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    rel_path: &str,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, PackageError> {
    let clean_path = validate_safe_archive_rel_path(rel_path).map_err(|reason| {
        PackageError::UnsafeArchiveEntry {
            path: rel_path.to_string(),
            reason,
        }
    })?;
    let mut entry = match archive.by_name(&clean_path) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(err) => return Err(PackageError::Zip(format!("{clean_path}: {err}"))),
    };
    if let Some(mode) = entry.unix_mode()
        && (mode & 0o170000) == 0o120000
    {
        return Err(PackageError::UnsafeArchiveEntry {
            path: clean_path,
            reason: "symlink entry rejected".to_string(),
        });
    }
    if entry.enclosed_name().is_none() {
        return Err(PackageError::UnsafeArchiveEntry {
            path: clean_path,
            reason: "zip-slip path traversal rejected".to_string(),
        });
    }
    if entry.is_dir() {
        return Err(PackageError::UnsafeArchiveEntry {
            path: clean_path,
            reason: "expected regular file entry, found directory".to_string(),
        });
    }
    let compressed_size = entry.compressed_size();
    let ratio_cap = MAX_FAPP_RATIO_THRESHOLD_BYTES
        .max(compressed_size.max(1).saturating_mul(MAX_FAPP_COMPRESSION_RATIO));
    let hard_cap = (max_bytes as u64).min(ratio_cap);
    let mut buf = Vec::with_capacity((entry.size() as usize).min(max_bytes));
    entry
        .by_ref()
        .take(hard_cap.saturating_add(1))
        .read_to_end(&mut buf)?;
    let uncompressed_len = buf.len() as u64;
    if buf.len() > max_bytes {
        return Err(PackageError::SingleFileTooLarge {
            path: clean_path,
            max: max_bytes,
        });
    }
    let denom = compressed_size.max(1);
    if uncompressed_len > hard_cap
        || (uncompressed_len > MAX_FAPP_RATIO_THRESHOLD_BYTES
            && uncompressed_len > denom.saturating_mul(MAX_FAPP_COMPRESSION_RATIO))
    {
        return Err(PackageError::ZipBombSuspected {
            path: clean_path,
            ratio: uncompressed_len.div_ceil(denom),
        });
    }
    Ok(Some(buf))
}

fn parse_integrity_entries_only(integrity_raw: &str) -> Result<BTreeMap<String, String>, PackageError> {
    let mut declared = BTreeMap::new();
    for (idx, line) in integrity_raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let Some((hash_hex, rel_path)) = line.split_once("  ") else {
            return Err(PackageError::IntegrityMismatch {
                path: INTEGRITY_PATH.to_string(),
                reason: format!("malformed line {} in integrity.sha256", idx + 1),
            });
        };
        if hash_hex.len() != 64 || !hash_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(PackageError::IntegrityMismatch {
                path: rel_path.to_string(),
                reason: "invalid SHA-256 hex digest".to_string(),
            });
        }
        let clean = validate_safe_archive_rel_path(rel_path).map_err(|reason| {
            PackageError::IntegrityMismatch {
                path: rel_path.to_string(),
                reason,
            }
        })?;
        if clean == INTEGRITY_PATH || clean == SIGNATURE_PATH {
            return Err(PackageError::IntegrityMismatch {
                path: clean,
                reason: "integrity.sha256 must not list integrity/signature metadata files"
                    .to_string(),
            });
        }
        if declared
            .insert(clean.clone(), hash_hex.to_ascii_lowercase())
            .is_some()
        {
            return Err(PackageError::IntegrityMismatch {
                path: clean,
                reason: "duplicate entry in integrity.sha256".to_string(),
            });
        }
    }
    Ok(declared)
}

fn collect_cover_candidates(
    manifest: &FabushiAppManifestV1,
    preferred_cover_rel: Option<&str>,
) -> Result<Vec<String>, PackageError> {
    let mut out: Vec<String> = Vec::with_capacity(12);
    let mut push_unique = |cand: String| {
        if !out.contains(&cand) {
            out.push(cand);
        }
    };
    if let Some(pref) = preferred_cover_rel.map(str::trim).filter(|s| !s.is_empty()) {
        let clean = validate_safe_archive_rel_path(pref).map_err(|reason| {
            PackageError::UnsafeArchiveEntry {
                path: pref.to_string(),
                reason,
            }
        })?;
        push_unique(clean);
    }
    let web_parent = manifest
        .entry
        .web_index
        .as_deref()
        .and_then(|p| p.rsplit_once('/').map(|(parent, _)| parent))
        .filter(|p| !p.is_empty());

    let declared = [
        manifest
            .interactive
            .as_ref()
            .and_then(|i| i.cover_asset.as_deref()),
        manifest.icon.as_deref(),
    ];
    for raw in declared.into_iter().flatten() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let clean = validate_safe_archive_rel_path(trimmed).map_err(|reason| {
            PackageError::UnsafeArchiveEntry {
                path: trimmed.to_string(),
                reason,
            }
        })?;
        push_unique(clean.clone());
        if let Some(parent) = web_parent
            && !clean
                .strip_prefix(parent)
                .is_some_and(|rest| rest.starts_with('/'))
        {
            push_unique(format!("{parent}/{clean}"));
        }
        if !clean.starts_with("ui/web/") {
            push_unique(format!("ui/web/{clean}"));
        }
    }
    for fallback in [
        "assets/cover.png",
        "assets/cover.jpg",
        "assets/cover.jpeg",
        "assets/cover.webp",
        "ui/web/assets/cover.png",
        "ui/web/assets/cover.jpg",
        "ui/web/assets/cover.jpeg",
        "ui/web/assets/cover.webp",
    ] {
        push_unique(fallback.to_string());
    }
    Ok(out)
}

fn open_validated_zip(fapp_bytes: &[u8]) -> Result<ZipArchive<Cursor<&[u8]>>, PackageError> {
    if fapp_bytes.len() > MAX_FAPP_COMPRESSED_BYTES {
        return Err(PackageError::ArchiveTooLarge {
            size: fapp_bytes.len(),
            max: MAX_FAPP_COMPRESSED_BYTES,
        });
    }
    verify_raw_zip_central_directory(fapp_bytes)?;
    let archive =
        ZipArchive::new(Cursor::new(fapp_bytes)).map_err(|e| PackageError::Zip(e.to_string()))?;
    if archive.len() > MAX_FAPP_FILES {
        return Err(PackageError::TooManyFiles {
            count: archive.len(),
            max: MAX_FAPP_FILES,
        });
    }
    Ok(archive)
}

/// Fast single-entry cover extractor reading ONLY `manifest.json` and the single cover entry
/// without unpacking sibling files or running HTML SAST, while enforcing Trojan-Zip Central
/// Directory checks, symlink/zip-slip rejection, and zip-bomb ratio bounds.
pub fn extract_fapp_cover_fast(
    fapp_bytes: &[u8],
    preferred_cover_rel: Option<&str>,
) -> Result<Option<Vec<u8>>, PackageError> {
    let mut archive = open_validated_zip(fapp_bytes)?;
    let manifest_bytes = read_zip_entry_hardened(&mut archive, MANIFEST_PATH, MAX_FAST_COVER_META_BYTES)?
        .ok_or_else(|| PackageError::MissingRequiredFile {
            path: MANIFEST_PATH.to_string(),
        })?;
    let manifest: FabushiAppManifestV1 = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| PackageError::InvalidManifestJson(e.to_string()))?;
    let candidates = collect_cover_candidates(&manifest, preferred_cover_rel)?;
    for rel in candidates {
        if let Some(cover) = read_zip_entry_hardened(&mut archive, &rel, MAX_FAST_COVER_BYTES)? {
            return Ok(Some(cover));
        }
    }
    Ok(None)
}

/// Cryptographically verified single-entry cover extractor: opens the `.fapp` ZIP once, verifies
/// Trojan-Zip Central Directory structure, validates `manifest.json`, verifies the Ed25519
/// signature over `integrity.sha256` against `policy`, and constant-time checks SHA-256 of BOTH
/// `manifest.json` and the single extracted cover entry — without unpacking sibling files or
/// running full HTML SAST.
pub fn extract_verified_fapp_cover_fast(
    fapp_bytes: &[u8],
    policy: &FappVerificationPolicy,
    preferred_cover_rel: Option<&str>,
) -> Result<Option<Vec<u8>>, PackageError> {
    let mut archive = open_validated_zip(fapp_bytes)?;
    let manifest_bytes =
        read_zip_entry_hardened(&mut archive, MANIFEST_PATH, MAX_FAST_COVER_META_BYTES)?
            .ok_or_else(|| PackageError::MissingRequiredFile {
                path: MANIFEST_PATH.to_string(),
            })?;
    let manifest: FabushiAppManifestV1 = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| PackageError::InvalidManifestJson(e.to_string()))?;
    validate_manifest(&manifest)?;
    check_host_api_compatibility(&manifest, &policy.host_api_version)?;

    let integrity_bytes =
        read_zip_entry_hardened(&mut archive, INTEGRITY_PATH, MAX_FAST_COVER_META_BYTES)?
            .ok_or_else(|| PackageError::MissingRequiredFile {
                path: INTEGRITY_PATH.to_string(),
            })?;
    let integrity_raw = String::from_utf8(integrity_bytes.clone()).map_err(|_| {
        PackageError::IntegrityMismatch {
            path: INTEGRITY_PATH.to_string(),
            reason: "integrity.sha256 is not valid UTF-8".to_string(),
        }
    })?;
    let declared = parse_integrity_entries_only(&integrity_raw)?;

    let sig_bytes = read_zip_entry_hardened(&mut archive, SIGNATURE_PATH, MAX_FAST_COVER_META_BYTES)?;
    let _ = verify_package_signature(&manifest, &integrity_bytes, sig_bytes.as_ref(), policy)?;

    let expected_manifest_sha = declared.get(MANIFEST_PATH).ok_or_else(|| {
        PackageError::IntegrityMismatch {
            path: MANIFEST_PATH.to_string(),
            reason: "manifest.json missing from integrity.sha256".to_string(),
        }
    })?;
    if !verify_bytes_sha256_ct(&manifest_bytes, expected_manifest_sha) {
        return Err(PackageError::IntegrityMismatch {
            path: MANIFEST_PATH.to_string(),
            reason: "SHA-256 digest mismatch (tampered manifest)".to_string(),
        });
    }

    let candidates = collect_cover_candidates(&manifest, preferred_cover_rel)?;
    for rel in candidates {
        if let Some(cover) = read_zip_entry_hardened(&mut archive, &rel, MAX_FAST_COVER_BYTES)? {
            let expected_cover_sha = declared.get(&rel).ok_or_else(|| {
                PackageError::IntegrityMismatch {
                    path: rel.clone(),
                    reason: "cover entry missing from integrity.sha256".to_string(),
                }
            })?;
            if !verify_bytes_sha256_ct(&cover, expected_cover_sha) {
                return Err(PackageError::IntegrityMismatch {
                    path: rel,
                    reason: "SHA-256 digest mismatch (tampered cover)".to_string(),
                });
            }
            return Ok(Some(cover));
        }
    }
    Ok(None)
}
