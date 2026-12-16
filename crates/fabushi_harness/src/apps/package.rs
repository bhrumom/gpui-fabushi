//! Deterministic `.fapp` ZIP archive builder, hardened verifier, constant-time SHA-256
//! integrity checker, Ed25519 signing/verification, and static security scanner.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::Path;

use chrono::Utc;
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use super::manifest::{
    FABUSHI_HOST_API_VERSION, FabushiAppManifestV1, FappSignatureEnvelope,
    ManifestError, check_host_api_compatibility, validate_manifest, validate_safe_archive_rel_path,
};
use super::wasm_runtime::{WasmError, WasmSandboxLimits};
use crate::skills::SkillScanReport;
use super::package_verify::{
    parse_integrity_manifest, scan_verified_package_files, verify_integrity_manifest,
    verify_package_signature, verify_raw_zip_central_directory,
};
pub use super::package_verify::is_host_allowed_by_policy;

/// Hard `.fapp` archive limits matching the canonical ecosystem specification.
pub const MAX_FAPP_FILES: usize = 1024;
pub const MAX_FAPP_COMPRESSED_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_FAPP_UNCOMPRESSED_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_FAPP_SINGLE_FILE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_FAPP_RATIO_THRESHOLD_BYTES: u64 = 1024 * 1024;
pub const MAX_FAPP_COMPRESSION_RATIO: u64 = 100;

pub const MANIFEST_PATH: &str = "manifest.json";
pub const INTEGRITY_PATH: &str = "integrity.sha256";
pub const SIGNATURE_PATH: &str = "signature.ed25519";

/// Errors produced when building, unpacking, verifying, or scanning `.fapp` packages.
#[derive(Debug, Error)]
pub enum PackageError {
    #[error("archive exceeds maximum compressed size ({size} > {max} bytes)")]
    ArchiveTooLarge { size: usize, max: usize },
    #[error("archive exceeds maximum file count ({count} > {max})")]
    TooManyFiles { count: usize, max: usize },
    #[error("file `{path}` exceeds single-file uncompressed limit ({max} bytes)")]
    SingleFileTooLarge { path: String, max: usize },
    #[error("archive exceeds total uncompressed limit ({max} bytes)")]
    TotalUncompressedTooLarge { max: usize },
    #[error("suspicious compression ratio ({ratio}:1) for `{path}` (zip bomb rejected)")]
    ZipBombSuspected { path: String, ratio: u64 },
    #[error("unsafe zip entry `{path}`: {reason}")]
    UnsafeArchiveEntry { path: String, reason: String },
    #[error("duplicate archive entry `{path}`")]
    DuplicateArchiveEntry { path: String },
    #[error("required package file `{path}` is missing")]
    MissingRequiredFile { path: String },
    #[error("invalid manifest JSON: {0}")]
    InvalidManifestJson(String),
    #[error("manifest validation failed: {0}")]
    Manifest(#[from] ManifestError),
    #[error("integrity verification failed for `{path}`: {reason}")]
    IntegrityMismatch { path: String, reason: String },
    #[error("package signature missing for trust tier `{tier}`")]
    MissingSignature { tier: String },
    #[error("package signature verification failed: {0}")]
    InvalidSignature(String),
    #[error("untrusted publisher key `{key_id}` for trust tier `{tier}`")]
    UntrustedPublisherKey { key_id: String, tier: String },
    #[error("static security scan blocked package: {reasons:?}")]
    SecurityScanBlocked { reasons: Vec<String> },
    #[error("bundled WASM module `{path}` failed validation: {source}")]
    InvalidWasmModule {
        path: String,
        #[source]
        source: WasmError,
    },
    #[error("bundled workflow `{path}` is invalid: {reason}")]
    InvalidWorkflow { path: String, reason: String },
    #[error("bundled UI schema `{path}` is invalid: {reason}")]
    InvalidUiSchema { path: String, reason: String },
    #[error("key encoding error: {0}")]
    KeyEncoding(String),
    #[error("ZIP codec error: {0}")]
    Zip(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Static security scan finding for a `.fapp` archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageSecurityFinding {
    pub file: String,
    pub rule_id: String,
    pub blocked: bool,
    pub message: String,
}

/// Aggregate static security report produced during `.fapp` verification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageSecurityReport {
    pub passed: bool,
    pub findings: Vec<PackageSecurityFinding>,
    pub scanned_skills: BTreeMap<String, SkillScanReport>,
}

/// Policy controlling signature trust and compatibility checks during `.fapp` verification.
#[derive(Debug, Clone)]
pub struct FappVerificationPolicy {
    pub trusted_public_keys: BTreeMap<String, VerifyingKey>,
    pub allow_unsigned_local_dev: bool,
    pub allow_self_signed_community: bool,
    pub host_api_version: String,
    pub wasm_limits: WasmSandboxLimits,
}

impl Default for FappVerificationPolicy {
    fn default() -> Self {
        Self {
            trusted_public_keys: BTreeMap::new(),
            allow_unsigned_local_dev: false,
            allow_self_signed_community: false,
            host_api_version: FABUSHI_HOST_API_VERSION.to_string(),
            wasm_limits: WasmSandboxLimits::default(),
        }
    }
}

/// Epoch tag bumped whenever `.fapp` static security scan rules change.
pub const FAPP_VERIFICATION_POLICY_EPOCH: &str = "fapp-verify-v1";

impl FappVerificationPolicy {
    pub fn with_trusted_key(mut self, key_id: impl Into<String>, key: VerifyingKey) -> Self {
        self.trusted_public_keys.insert(key_id.into(), key);
        self
    }

    pub fn allow_local_dev(mut self, allow: bool) -> Self {
        self.allow_unsigned_local_dev = allow;
        self
    }

    pub fn allow_self_signed_community(mut self, allow: bool) -> Self {
        self.allow_self_signed_community = allow;
        self
    }

    /// Computes a deterministic SHA-256 fingerprint covering the active verification rules,
    /// trusted Ed25519 keys, host API version, WASM sandbox caps, and SAST rule epoch.
    pub fn policy_fingerprint(&self) -> String {
        let mut buf = Vec::with_capacity(256);
        buf.extend_from_slice(FAPP_VERIFICATION_POLICY_EPOCH.as_bytes());
        buf.push(0);
        buf.extend_from_slice(self.host_api_version.as_bytes());
        buf.push(0);
        buf.push(u8::from(self.allow_unsigned_local_dev));
        buf.push(u8::from(self.allow_self_signed_community));
        buf.extend_from_slice(&(self.wasm_limits.max_module_bytes as u64).to_le_bytes());
        buf.extend_from_slice(&self.wasm_limits.max_memory_pages.to_le_bytes());
        buf.extend_from_slice(&(self.wasm_limits.max_functions as u64).to_le_bytes());
        buf.extend_from_slice(&(self.wasm_limits.max_exports as u64).to_le_bytes());
        buf.extend_from_slice(&self.wasm_limits.fuel_budget.to_le_bytes());
        buf.extend_from_slice(&(self.wasm_limits.max_call_depth as u64).to_le_bytes());
        for mod_name in &self.wasm_limits.allowed_import_modules {
            buf.extend_from_slice(mod_name.as_bytes());
            buf.push(0);
        }
        buf.push(0xFF);
        for (kid, key) in &self.trusted_public_keys {
            buf.extend_from_slice(kid.as_bytes());
            buf.push(0);
            buf.extend_from_slice(key.as_bytes());
        }
        sha256_hex(&buf)
    }
}

/// Fully verified, integrity-checked, and security-scanned `.fapp` package in memory.
#[derive(Debug, Clone)]
pub struct VerifiedFappPackage {
    pub manifest: FabushiAppManifestV1,
    pub package_sha256: String,
    pub integrity_sha256_raw: String,
    pub file_hashes: BTreeMap<String, String>,
    pub files: BTreeMap<String, Vec<u8>>,
    pub signature: Option<FappSignatureEnvelope>,
    pub verified_key_id: Option<String>,
    pub security_scan: PackageSecurityReport,
}

/// Deterministic `.fapp` package builder.
#[derive(Debug, Clone)]
pub struct FappPackageBuilder {
    manifest: FabushiAppManifestV1,
    files: BTreeMap<String, Vec<u8>>,
}

impl FappPackageBuilder {
    pub fn new(manifest: FabushiAppManifestV1) -> Result<Self, PackageError> {
        validate_manifest(&manifest)?;
        Ok(Self {
            manifest,
            files: BTreeMap::new(),
        })
    }

    pub fn manifest(&self) -> &FabushiAppManifestV1 {
        &self.manifest
    }

    /// Adds a single regular file at `rel_path` (excluding auto-generated integrity/signature files).
    pub fn add_file(
        &mut self,
        rel_path: &str,
        bytes: impl Into<Vec<u8>>,
    ) -> Result<&mut Self, PackageError> {
        let clean = validate_safe_archive_rel_path(rel_path).map_err(|reason| {
            PackageError::UnsafeArchiveEntry {
                path: rel_path.to_string(),
                reason,
            }
        })?;
        if clean == INTEGRITY_PATH || clean == SIGNATURE_PATH || clean == MANIFEST_PATH {
            return Err(PackageError::UnsafeArchiveEntry {
                path: clean,
                reason: "reserved metadata file is managed automatically by FappPackageBuilder"
                    .to_string(),
            });
        }
        let data = bytes.into();
        if data.len() > MAX_FAPP_SINGLE_FILE_BYTES {
            return Err(PackageError::SingleFileTooLarge {
                path: clean,
                max: MAX_FAPP_SINGLE_FILE_BYTES,
            });
        }
        self.files.insert(clean, data);
        Ok(self)
    }

    /// Recursively imports files from `dir_path` into the package (skipping symlinks & reserved meta files).
    pub fn add_directory(&mut self, dir_path: &Path) -> Result<&mut Self, PackageError> {
        collect_dir_files(dir_path, dir_path, &mut self.files)?;
        Ok(self)
    }

    /// Builds a deterministic unsigned `.fapp` ZIP archive (suitable for `localDev`).
    pub fn build_unsigned(&self) -> Result<Vec<u8>, PackageError> {
        self.build_internal(None)
    }

    /// Builds a deterministic Ed25519-signed `.fapp` ZIP archive.
    pub fn build_signed(
        &self,
        signing_key: &SigningKey,
        key_id: impl Into<String>,
    ) -> Result<Vec<u8>, PackageError> {
        self.build_internal(Some((signing_key, key_id.into())))
    }

    fn build_internal(
        &self,
        signer: Option<(&SigningKey, String)>,
    ) -> Result<Vec<u8>, PackageError> {
        validate_manifest(&self.manifest)?;
        let mut all_files: BTreeMap<String, Vec<u8>> = self.files.clone();
        let manifest_bytes = serde_json::to_vec_pretty(&self.manifest)
            .map_err(|e| PackageError::InvalidManifestJson(e.to_string()))?;
        all_files.insert(MANIFEST_PATH.to_string(), manifest_bytes);

        let total_files = all_files.len() + 1 + usize::from(signer.is_some());
        if total_files > MAX_FAPP_FILES {
            return Err(PackageError::TooManyFiles {
                count: total_files,
                max: MAX_FAPP_FILES,
            });
        }

        let mut total_uncompressed = 0usize;
        for (path, data) in &all_files {
            if data.len() > MAX_FAPP_SINGLE_FILE_BYTES {
                return Err(PackageError::SingleFileTooLarge {
                    path: path.clone(),
                    max: MAX_FAPP_SINGLE_FILE_BYTES,
                });
            }
            total_uncompressed = total_uncompressed.saturating_add(data.len());
            if total_uncompressed > MAX_FAPP_UNCOMPRESSED_BYTES {
                return Err(PackageError::TotalUncompressedTooLarge {
                    max: MAX_FAPP_UNCOMPRESSED_BYTES,
                });
            }
        }

        let integrity_raw = build_integrity_manifest(&all_files);
        let integrity_bytes = integrity_raw.as_bytes().to_vec();

        let signature_bytes = if let Some((signing_key, key_id)) = signer {
            let envelope = sign_integrity_bytes(signing_key, &key_id, &integrity_bytes)?;
            Some(
                serde_json::to_vec_pretty(&envelope)
                    .map_err(|e| PackageError::InvalidSignature(e.to_string()))?,
            )
        } else {
            None
        };

        let mut archive_entries = all_files;
        archive_entries.insert(INTEGRITY_PATH.to_string(), integrity_bytes);
        if let Some(sig) = signature_bytes {
            archive_entries.insert(SIGNATURE_PATH.to_string(), sig);
        }

        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut cursor);
            let options = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .unix_permissions(0o644);
            for (rel_path, data) in &archive_entries {
                writer
                    .start_file(rel_path, options)
                    .map_err(|e| PackageError::Zip(e.to_string()))?;
                writer.write_all(data)?;
            }
            writer
                .finish()
                .map_err(|e| PackageError::Zip(e.to_string()))?;
        }
        let zip_bytes = cursor.into_inner();
        if zip_bytes.len() > MAX_FAPP_COMPRESSED_BYTES {
            return Err(PackageError::ArchiveTooLarge {
                size: zip_bytes.len(),
                max: MAX_FAPP_COMPRESSED_BYTES,
            });
        }
        Ok(zip_bytes)
    }
}

/// Returns `true` if a file or directory name is VCS metadata, editor state, build cache,
/// or OS junk that must never be bundled into `.fapp` packages or MiniApp revision trees.
pub fn is_excluded_package_entry(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".gitignore"
            | ".hg"
            | ".svn"
            | ".staged"
            | ".vscode"
            | ".idea"
            | "node_modules"
            | "target"
            | "__pycache__"
            | ".DS_Store"
            | "Thumbs.db"
    )
}

fn collect_dir_files(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), PackageError> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return Err(PackageError::UnsafeArchiveEntry {
                path: path.display().to_string(),
                reason: "symlinks are forbidden in .fapp packages".to_string(),
            });
        }
        if entry
            .file_name()
            .to_str()
            .is_some_and(is_excluded_package_entry)
        {
            continue;
        }
        if meta.is_dir() {
            collect_dir_files(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| PackageError::UnsafeArchiveEntry {
                    path: path.display().to_string(),
                    reason: e.to_string(),
                })?;
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if matches!(
                rel_str.as_str(),
                MANIFEST_PATH | INTEGRITY_PATH | SIGNATURE_PATH
            ) {
                continue;
            }
            // Defense-in-depth: never recursively bundle prior `.fapp` archives left in a project dir.
            if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("fapp"))
            {
                continue;
            }
            let clean = validate_safe_archive_rel_path(&rel_str).map_err(|reason| {
                PackageError::UnsafeArchiveEntry {
                    path: rel_str.clone(),
                    reason,
                }
            })?;
            if meta.len() > MAX_FAPP_SINGLE_FILE_BYTES as u64 {
                return Err(PackageError::SingleFileTooLarge {
                    path: clean,
                    max: MAX_FAPP_SINGLE_FILE_BYTES,
                });
            }
            let bytes = fs::read(&path)?;
            if bytes.len() > MAX_FAPP_SINGLE_FILE_BYTES {
                return Err(PackageError::SingleFileTooLarge {
                    path: clean,
                    max: MAX_FAPP_SINGLE_FILE_BYTES,
                });
            }
            out.insert(clean, bytes);
        }
    }
    Ok(())
}

/// Generates a fresh Ed25519 publisher keypair using OS CSPRNG (`getrandom`).
pub fn generate_ed25519_keypair() -> Result<(SigningKey, VerifyingKey), PackageError> {
    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed)
        .map_err(|e| PackageError::KeyEncoding(format!("CSPRNG failed: {e}")))?;
    let sk = SigningKey::from_bytes(&seed);
    let vk = sk.verifying_key();
    Ok((sk, vk))
}

/// Decodes a 64-char hex Ed25519 signing key seed.
pub fn signing_key_from_hex(raw_hex: &str) -> Result<SigningKey, PackageError> {
    let bytes = hex::decode(raw_hex.trim())
        .map_err(|e| PackageError::KeyEncoding(format!("invalid signing key hex: {e}")))?;
    let arr: [u8; 32] = bytes.try_into().map_err(|_| {
        PackageError::KeyEncoding("Ed25519 signing key seed must be 32 bytes".to_string())
    })?;
    Ok(SigningKey::from_bytes(&arr))
}

/// Decodes a 64-char hex Ed25519 verifying (public) key.
pub fn verifying_key_from_hex(raw_hex: &str) -> Result<VerifyingKey, PackageError> {
    let bytes = hex::decode(raw_hex.trim())
        .map_err(|e| PackageError::KeyEncoding(format!("invalid verifying key hex: {e}")))?;
    let arr: [u8; 32] = bytes.try_into().map_err(|_| {
        PackageError::KeyEncoding("Ed25519 public key must be 32 bytes".to_string())
    })?;
    VerifyingKey::from_bytes(&arr)
        .map_err(|e| PackageError::KeyEncoding(format!("invalid Ed25519 public key: {e}")))
}

/// Computes lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Constant-time verification that `bytes` matches `expected_sha256_hex`.
pub fn verify_bytes_sha256_ct(bytes: &[u8], expected_sha256_hex: &str) -> bool {
    let actual = sha256_hex(bytes);
    let expected = expected_sha256_hex.trim().to_ascii_lowercase();
    if actual.len() != expected.len() {
        return false;
    }
    bool::from(actual.as_bytes().ct_eq(expected.as_bytes()))
}

/// Builds the canonical sorted `integrity.sha256` payload (`<64-hex>  <rel_path>\n`).
pub fn build_integrity_manifest(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut out = String::new();
    for (path, bytes) in files {
        if path == INTEGRITY_PATH || path == SIGNATURE_PATH {
            continue;
        }
        out.push_str(&sha256_hex(bytes));
        out.push_str("  ");
        out.push_str(path);
        out.push('\n');
    }
    out
}

/// Signs the exact raw bytes of `integrity.sha256` into a [`FappSignatureEnvelope`].
pub fn sign_integrity_bytes(
    signing_key: &SigningKey,
    key_id: &str,
    integrity_bytes: &[u8],
) -> Result<FappSignatureEnvelope, PackageError> {
    if key_id.trim().is_empty() {
        return Err(PackageError::KeyEncoding(
            "key_id cannot be empty".to_string(),
        ));
    }
    let sig = signing_key.sign(integrity_bytes);
    Ok(FappSignatureEnvelope {
        algorithm: "ed25519".to_string(),
        key_id: key_id.trim().to_string(),
        public_key: hex::encode(signing_key.verifying_key().to_bytes()),
        signature: hex::encode(sig.to_bytes()),
        signed_target: INTEGRITY_PATH.to_string(),
        signed_at: Utc::now().to_rfc3339(),
    })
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
        if let Some(mode) = entry.unix_mode() {
            if (mode & 0o170000) == 0o120000 {
                return Err(PackageError::UnsafeArchiveEntry {
                    path: raw_name,
                    reason: "symlink entry rejected".to_string(),
                });
            }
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

/// Inspects, unpacks safely in memory, verifies integrity & Ed25519 signature, and statically
/// scans a `.fapp` archive before installation.
pub fn inspect_and_verify_fapp(
    bytes: &[u8],
    policy: &FappVerificationPolicy,
) -> Result<VerifiedFappPackage, PackageError> {
    let files = extract_safe_zip_entries(bytes)?;
    let package_sha256 = sha256_hex(bytes);

    let manifest_bytes = files
        .get(MANIFEST_PATH)
        .ok_or_else(|| PackageError::MissingRequiredFile {
            path: MANIFEST_PATH.to_string(),
        })?;
    let manifest: FabushiAppManifestV1 = serde_json::from_slice(manifest_bytes)
        .map_err(|e| PackageError::InvalidManifestJson(e.to_string()))?;
    validate_manifest(&manifest)?;
    check_host_api_compatibility(&manifest, &policy.host_api_version)?;

    let integrity_bytes = files
        .get(INTEGRITY_PATH)
        .ok_or_else(|| PackageError::MissingRequiredFile {
            path: INTEGRITY_PATH.to_string(),
        })?
        .clone();
    let integrity_raw =
        String::from_utf8(integrity_bytes.clone()).map_err(|_| PackageError::IntegrityMismatch {
            path: INTEGRITY_PATH.to_string(),
            reason: "integrity.sha256 is not valid UTF-8".to_string(),
        })?;
    let file_hashes = verify_integrity_manifest(&integrity_raw, &files)?;

    let (signature, verified_key_id) =
        verify_package_signature(&manifest, &integrity_bytes, files.get(SIGNATURE_PATH), policy)?;

    let security_scan = scan_verified_package_files(&manifest, &files, &policy.wasm_limits)?;
    if !security_scan.passed {
        let reasons = security_scan
            .findings
            .iter()
            .filter(|f| f.blocked)
            .map(|f| format!("{}: [{}] {}", f.file, f.rule_id, f.message))
            .collect();
        return Err(PackageError::SecurityScanBlocked { reasons });
    }

    Ok(VerifiedFappPackage {
        manifest,
        package_sha256,
        integrity_sha256_raw: integrity_raw,
        file_hashes,
        files,
        signature,
        verified_key_id,
        security_scan,
    })
}

/// Fast-unpacks a locally cached `.fapp` archive whose exact archive SHA-256 matches
/// `expected_package_sha256` and previously passed full [`inspect_and_verify_fapp`] under the
/// current [`FappVerificationPolicy::policy_fingerprint`].
///
/// Still enforces full Trojan-ZIP Central Directory checks, zip-slip/zip-bomb extraction limits,
/// `manifest.json` schema validation, and `integrity.sha256` completeness while skipping redundant
/// per-file hashing, Ed25519 signature verification, and full-HTML SAST re-scanning.
pub fn unpack_trusted_cached_fapp(
    bytes: &[u8],
    expected_package_sha256: &str,
) -> Result<VerifiedFappPackage, PackageError> {
    let expected = expected_package_sha256.trim();
    if expected.len() != 64 || !verify_bytes_sha256_ct(bytes, expected) {
        return Err(PackageError::IntegrityMismatch {
            path: "archive".to_string(),
            reason: "cached archive SHA-256 does not match expected package digest".to_string(),
        });
    }
    let files = extract_safe_zip_entries(bytes)?;
    let manifest_bytes = files
        .get(MANIFEST_PATH)
        .ok_or_else(|| PackageError::MissingRequiredFile {
            path: MANIFEST_PATH.to_string(),
        })?;
    let manifest: FabushiAppManifestV1 = serde_json::from_slice(manifest_bytes)
        .map_err(|e| PackageError::InvalidManifestJson(e.to_string()))?;
    validate_manifest(&manifest)?;

    let integrity_bytes = files
        .get(INTEGRITY_PATH)
        .ok_or_else(|| PackageError::MissingRequiredFile {
            path: INTEGRITY_PATH.to_string(),
        })?;
    let integrity_raw =
        String::from_utf8(integrity_bytes.clone()).map_err(|_| PackageError::IntegrityMismatch {
            path: INTEGRITY_PATH.to_string(),
            reason: "integrity.sha256 is not valid UTF-8".to_string(),
        })?;
    let file_hashes = parse_integrity_manifest(&integrity_raw, &files)?;

    Ok(VerifiedFappPackage {
        manifest,
        package_sha256: expected.to_ascii_lowercase(),
        integrity_sha256_raw: integrity_raw,
        file_hashes,
        files,
        signature: None,
        verified_key_id: None,
        security_scan: PackageSecurityReport {
            passed: true,
            findings: Vec::new(),
            scanned_skills: BTreeMap::new(),
        },
    })
}


