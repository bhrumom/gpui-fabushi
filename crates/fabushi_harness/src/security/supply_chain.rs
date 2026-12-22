//! Crash-recoverable atomic `OperationJournal`, Ed25519 JWS signed service-package manifest
//! verification (`SignedPackageVerifier`), cross-origin `Authorization` stripping on redirects,
//! and dedicated SSH `known_hosts` TOFU + out-of-band pre-pinning + algorithm pinning.
//!
//! Security & durability invariants:
//! - `OperationJournal::create` writes to a `0600` temp file, fsyncs, and publishes via
//!   atomic create-only `fs::hard_link` (never silently overwriting an existing intent);
//!   `update`/`remove` enforce CAS on `operation_id`, immutable `created_at`/`action`,
//!   non-regressing `updated_at`, and symlink/world-permission rejection.
//! - `SignedPackageVerifier` enforces `alg == "EdDSA"`, `typ == "fabushi-service-package-manifest+jws"`,
//!   exact `kid = "sha256:<hex(sha256(spki_der))>"`, canonical unpadded base64url round-trip,
//!   strict `#[serde(deny_unknown_fields)]`, Ed25519 signature over `protected.payload`, and
//!   exact streaming artifact size + SHA-256 verification.
//! - `SshHostKeyStore` enforces `0600` permissions, rejects wildcards/control chars, pins on
//!   TOFU or explicit `trust_host_key` (hard-failing on mismatch), and emits pinned algorithm
//!   lists that drop SHA-1 (`ssh-rsa` upgraded strictly to `rsa-sha2-256`/`rsa-sha2-512`).

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;
use url::Url;
use uuid::Uuid;

use crate::atomic_io::write_file_atomic;

/// Required JWS `typ` header for signed Fabushi service-package manifests.
pub const SIGNED_MANIFEST_JWS_TYP: &str = "fabushi-service-package-manifest+jws";
/// Maximum allowed bytes for a signed package manifest envelope (64 KiB).
pub const MAX_SIGNED_MANIFEST_BYTES: usize = 64 * 1024;
/// Standard DER SubjectPublicKeyInfo prefix for a 32-byte Ed25519 public key (RFC 8410).
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

/// Errors emitted by [`OperationJournal`], [`SignedPackageVerifier`], and [`SshHostKeyStore`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SupplyChainError {
    #[error("journal_conflict: operation journal already exists for `{resource_kind}/{resource_id}`")]
    JournalExists {
        resource_kind: String,
        resource_id: String,
    },
    #[error("journal_not_found: operation journal `{resource_kind}/{resource_id}` not found")]
    JournalNotFound {
        resource_kind: String,
        resource_id: String,
    },
    #[error("journal_cas_mismatch: expected operation_id `{expected}`, found `{found}`")]
    JournalCasMismatch { expected: String, found: String },
    #[error("journal_integrity_error: {reason}")]
    JournalIntegrity { reason: String },
    #[error("manifest_too_large: manifest exceeds {MAX_SIGNED_MANIFEST_BYTES} bytes")]
    ManifestTooLarge,
    #[error("manifest_invalid_format: {reason}")]
    ManifestInvalidFormat { reason: String },
    #[error("manifest_signature_invalid: {reason}")]
    ManifestSignatureInvalid { reason: String },
    #[error("manifest_artifact_mismatch: {reason}")]
    ManifestArtifactMismatch { reason: String },
    #[error("ssh_invalid_host: `{host}` contains forbidden characters")]
    SshInvalidHost { host: String },
    #[error("ssh_invalid_key: {reason}")]
    SshInvalidKey { reason: String },
    #[error("ssh_host_key_mismatch: pinned key for `{host_port}` differs from presented key")]
    SshHostKeyMismatch { host_port: String },
    #[error("io_error: {reason}")]
    Io { reason: String },
}

/// Crash-recoverable operation journal envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationJournalRecord {
    pub schema_version: u32,
    pub operation_id: String,
    pub resource_kind: String,
    pub resource_id: String,
    pub action: String,
    pub phase: String,
    pub status: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub payload: Value,
}

/// Atomic create-only (`hard_link`), CAS-protected, `0600` operation journal store.
pub struct OperationJournal {
    root_dir: PathBuf,
}

impl OperationJournal {
    pub fn new(root_dir: impl Into<PathBuf>) -> Result<Self, SupplyChainError> {
        let dir = root_dir.into();
        fs::create_dir_all(&dir).map_err(|e| SupplyChainError::Io {
            reason: e.to_string(),
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
        Ok(Self { root_dir: dir })
    }

    fn record_path(&self, resource_kind: &str, resource_id: &str) -> Result<PathBuf, SupplyChainError> {
        for seg in [resource_kind, resource_id] {
            if seg.is_empty()
                || seg.len() > 128
                || !seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                || seg.contains("..")
            {
                return Err(SupplyChainError::JournalIntegrity {
                    reason: format!("invalid journal identifier `{seg}`"),
                });
            }
        }
        Ok(self.root_dir.join(format!("{resource_kind}__{resource_id}.journal.json")))
    }

    fn verify_regular_private_file(path: &Path) -> Result<(), SupplyChainError> {
        let meta = fs::symlink_metadata(path).map_err(|e| SupplyChainError::Io {
            reason: e.to_string(),
        })?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(SupplyChainError::JournalIntegrity {
                reason: "journal path is a symlink or non-regular file".to_string(),
            });
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if (meta.permissions().mode() & 0o077) != 0 {
                return Err(SupplyChainError::JournalIntegrity {
                    reason: "journal permissions are broader than 0600".to_string(),
                });
            }
        }
        Ok(())
    }

    /// Atomically creates a new journal record via `temp(0600) + fsync + hard_link` (never overwrites).
    pub fn create(
        &self,
        resource_kind: &str,
        resource_id: &str,
        action: &str,
        phase: &str,
        payload: Value,
    ) -> Result<OperationJournalRecord, SupplyChainError> {
        let target = self.record_path(resource_kind, resource_id)?;
        let now = Utc::now().timestamp_millis();
        let rec = OperationJournalRecord {
            schema_version: 1,
            operation_id: Uuid::new_v4().simple().to_string(),
            resource_kind: resource_kind.to_string(),
            resource_id: resource_id.to_string(),
            action: action.to_string(),
            phase: phase.to_string(),
            status: "in_progress".to_string(),
            created_at_ms: now,
            updated_at_ms: now,
            payload,
        };
        let bytes = serde_json::to_vec_pretty(&rec).map_err(|e| SupplyChainError::Io {
            reason: e.to_string(),
        })?;
        let tmp = self.root_dir.join(format!(".tmp-{}.journal", rec.operation_id));
        {
            let mut f = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp)
                .map_err(|e| SupplyChainError::Io {
                    reason: e.to_string(),
                })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
            }
            f.write_all(&bytes)
                .and_then(|_| f.sync_all())
                .map_err(|e| SupplyChainError::Io {
                    reason: e.to_string(),
                })?;
        }
        let link_res = fs::hard_link(&tmp, &target);
        let _ = fs::remove_file(&tmp);
        if let Err(err) = link_res {
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(SupplyChainError::JournalExists {
                    resource_kind: resource_kind.to_string(),
                    resource_id: resource_id.to_string(),
                });
            }
            return Err(SupplyChainError::Io {
                reason: err.to_string(),
            });
        }
        Ok(rec)
    }

    pub fn load(
        &self,
        resource_kind: &str,
        resource_id: &str,
    ) -> Result<OperationJournalRecord, SupplyChainError> {
        let target = self.record_path(resource_kind, resource_id)?;
        if !target.exists() {
            return Err(SupplyChainError::JournalNotFound {
                resource_kind: resource_kind.to_string(),
                resource_id: resource_id.to_string(),
            });
        }
        Self::verify_regular_private_file(&target)?;
        let raw = fs::read(&target).map_err(|e| SupplyChainError::Io {
            reason: e.to_string(),
        })?;
        serde_json::from_slice(&raw).map_err(|e| SupplyChainError::JournalIntegrity {
            reason: e.to_string(),
        })
    }

    /// Updates an existing journal entry enforcing CAS on `expected_operation_id`, immutable
    /// `created_at_ms`/`action`, and monotonic `updated_at_ms`.
    pub fn update_phase(
        &self,
        resource_kind: &str,
        resource_id: &str,
        expected_operation_id: &str,
        next_phase: &str,
        next_status: &str,
        payload: Value,
    ) -> Result<OperationJournalRecord, SupplyChainError> {
        let mut current = self.load(resource_kind, resource_id)?;
        if current.operation_id != expected_operation_id {
            return Err(SupplyChainError::JournalCasMismatch {
                expected: expected_operation_id.to_string(),
                found: current.operation_id,
            });
        }
        current.phase = next_phase.to_string();
        current.status = next_status.to_string();
        current.updated_at_ms = Utc::now().timestamp_millis().max(current.updated_at_ms);
        current.payload = payload;
        let bytes = serde_json::to_vec_pretty(&current).map_err(|e| SupplyChainError::Io {
            reason: e.to_string(),
        })?;
        let target = self.record_path(resource_kind, resource_id)?;
        write_file_atomic(&target, &bytes, true).map_err(|e| SupplyChainError::Io {
            reason: e.to_string(),
        })?;
        Ok(current)
    }

    /// Removes a completed journal entry only if `expected_operation_id` still matches.
    pub fn remove(
        &self,
        resource_kind: &str,
        resource_id: &str,
        expected_operation_id: &str,
    ) -> Result<(), SupplyChainError> {
        let current = self.load(resource_kind, resource_id)?;
        if current.operation_id != expected_operation_id {
            return Err(SupplyChainError::JournalCasMismatch {
                expected: expected_operation_id.to_string(),
                found: current.operation_id,
            });
        }
        let target = self.record_path(resource_kind, resource_id)?;
        fs::remove_file(&target).map_err(|e| SupplyChainError::Io {
            reason: e.to_string(),
        })
    }
}

/// Flattened JWS envelope for signed Ed25519 service-package manifests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedPackageJwsEnvelope {
    pub protected: String,
    pub payload: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedManifestHeader {
    pub alg: String,
    pub kid: String,
    pub typ: String,
}

/// Verified artifact descriptor inside a signed package manifest payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedArtifactSpec {
    pub name: String,
    pub sha256: String,
    pub size: u64,
    pub version: String,
    pub platform: String,
    pub architecture: String,
    pub media_type: String,
}

/// Provenance payload signed inside [`SignedPackageJwsEnvelope`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedPackageManifestPayload {
    pub schema_version: u32,
    pub artifact: SignedArtifactSpec,
    pub source_ref: String,
}

/// Computes canonical key ID `sha256:<hex(sha256(RFC8410_SPKI_DER))>` for an Ed25519 verifying key.
pub fn ed25519_key_id(verifying_key: &VerifyingKey) -> String {
    let mut spki = Vec::with_capacity(44);
    spki.extend_from_slice(&ED25519_SPKI_PREFIX);
    spki.extend_from_slice(verifying_key.as_bytes());
    format!("sha256:{}", hex::encode(Sha256::digest(&spki)))
}

fn decode_canonical_b64url(segment: &str) -> Result<Vec<u8>, SupplyChainError> {
    let decoded = URL_SAFE_NO_PAD
        .decode(segment.as_bytes())
        .map_err(|e| SupplyChainError::ManifestInvalidFormat {
            reason: format!("invalid base64url segment: {e}"),
        })?;
    if URL_SAFE_NO_PAD.encode(&decoded) != segment {
        return Err(SupplyChainError::ManifestInvalidFormat {
            reason: "non-canonical base64url encoding rejected".to_string(),
        });
    }
    Ok(decoded)
}

/// Ed25519 JWS service-package manifest & streaming archive verifier.
pub struct SignedPackageVerifier {
    verifying_key: VerifyingKey,
    expected_kid: String,
}

impl SignedPackageVerifier {
    pub fn new(verifying_key: VerifyingKey) -> Self {
        let expected_kid = ed25519_key_id(&verifying_key);
        Self {
            verifying_key,
            expected_kid,
        }
    }

    pub fn expected_kid(&self) -> &str {
        &self.expected_kid
    }

    /// Verifies a signed JSON JWS envelope strictly (size cap, canonical base64url, header
    /// `alg`/`kid`/`typ`, Ed25519 signature, and schema version).
    pub fn verify_manifest_json(
        &self,
        raw_manifest: &[u8],
    ) -> Result<SignedPackageManifestPayload, SupplyChainError> {
        if raw_manifest.len() > MAX_SIGNED_MANIFEST_BYTES {
            return Err(SupplyChainError::ManifestTooLarge);
        }
        let env: SignedPackageJwsEnvelope =
            serde_json::from_slice(raw_manifest).map_err(|e| {
                SupplyChainError::ManifestInvalidFormat {
                    reason: e.to_string(),
                }
            })?;
        let protected_bytes = decode_canonical_b64url(&env.protected)?;
        let payload_bytes = decode_canonical_b64url(&env.payload)?;
        let sig_bytes = decode_canonical_b64url(&env.signature)?;

        let header: SignedManifestHeader =
            serde_json::from_slice(&protected_bytes).map_err(|e| {
                SupplyChainError::ManifestInvalidFormat {
                    reason: format!("invalid JWS protected header: {e}"),
                }
            })?;
        if header.alg != "EdDSA"
            || header.typ != SIGNED_MANIFEST_JWS_TYP
            || header.kid != self.expected_kid
        {
            return Err(SupplyChainError::ManifestSignatureInvalid {
                reason: format!(
                    "JWS header mismatch (alg={}, typ={}, kid={})",
                    header.alg, header.typ, header.kid
                ),
            });
        }

        let sig_arr: [u8; 64] = sig_bytes.try_into().map_err(|_| {
            SupplyChainError::ManifestSignatureInvalid {
                reason: "Ed25519 signature must be exactly 64 bytes".to_string(),
            }
        })?;
        let signature = Signature::from_bytes(&sig_arr);
        let signing_input = format!("{}.{}", env.protected, env.payload);
        self.verifying_key
            .verify(signing_input.as_bytes(), &signature)
            .map_err(|e| SupplyChainError::ManifestSignatureInvalid {
                reason: e.to_string(),
            })?;

        let payload: SignedPackageManifestPayload =
            serde_json::from_slice(&payload_bytes).map_err(|e| {
                SupplyChainError::ManifestInvalidFormat {
                    reason: format!("invalid manifest payload: {e}"),
                }
            })?;
        if payload.schema_version != 1 {
            return Err(SupplyChainError::ManifestInvalidFormat {
                reason: format!("unsupported manifest schema_version {}", payload.schema_version),
            });
        }
        Ok(payload)
    }

    /// Verifies both the JWS manifest AND the local artifact file's exact byte size & SHA-256.
    pub fn verify_manifest_and_file(
        &self,
        raw_manifest: &[u8],
        artifact_path: &Path,
    ) -> Result<SignedPackageManifestPayload, SupplyChainError> {
        let payload = self.verify_manifest_json(raw_manifest)?;
        let mut f = File::open(artifact_path).map_err(|e| SupplyChainError::Io {
            reason: e.to_string(),
        })?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total: u64 = 0;
        loop {
            let n = f.read(&mut buf).map_err(|e| SupplyChainError::Io {
                reason: e.to_string(),
            })?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            hasher.update(&buf[..n]);
        }
        let actual_sha = hex::encode(hasher.finalize());
        if total != payload.artifact.size || actual_sha != payload.artifact.sha256 {
            return Err(SupplyChainError::ManifestArtifactMismatch {
                reason: format!(
                    "size/sha256 mismatch (got {total}B / {actual_sha}, expected {}B / {})",
                    payload.artifact.size, payload.artifact.sha256
                ),
            });
        }
        Ok(payload)
    }
}

/// Returns `true` when an HTTP redirect crosses origins so `Authorization` headers MUST be stripped.
pub fn should_strip_auth_on_redirect(from_url: &str, to_url: &str) -> bool {
    let (Ok(a), Ok(b)) = (Url::parse(from_url), Url::parse(to_url)) else {
        return true;
    };
    !(a.scheme().eq_ignore_ascii_case(b.scheme())
        && a.host_str().map(str::to_ascii_lowercase) == b.host_str().map(str::to_ascii_lowercase)
        && a.port_or_known_default() == b.port_or_known_default())
}

/// Outcome of verifying an SSH host key against [`SshHostKeyStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshHostVerifyOutcome {
    MatchedPinned,
    TrustedOnFirstUse,
}

/// Dedicated `0600` SSH `known_hosts` store with TOFU, explicit out-of-band pre-pinning,
/// strict key-mismatch rejection, and SHA-1-free algorithm pinning.
pub struct SshHostKeyStore {
    path: PathBuf,
}

impl SshHostKeyStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn format_host_port(host: &str, port: u16) -> Result<String, SupplyChainError> {
        let h = host.trim();
        if h.is_empty()
            || h.chars().any(|c| {
                c.is_whitespace()
                    || c.is_control()
                    || matches!(c, ',' | '[' | ']' | '*' | '?' | '!' | '|' | '/' | '#')
            })
        {
            return Err(SupplyChainError::SshInvalidHost {
                host: host.to_string(),
            });
        }
        if port == 22 {
            Ok(h.to_ascii_lowercase())
        } else {
            Ok(format!("[{}]:{port}", h.to_ascii_lowercase()))
        }
    }

    fn parse_public_key_line(raw: &str) -> Result<(String, String), SupplyChainError> {
        let parts: Vec<&str> = raw.split_whitespace().collect();
        if parts.len() < 2 {
            return Err(SupplyChainError::SshInvalidKey {
                reason: "expected `<key-type> <base64-key>`".to_string(),
            });
        }
        let key_type = parts[0];
        if !matches!(
            key_type,
            "ssh-ed25519"
                | "ecdsa-sha2-nistp256"
                | "ecdsa-sha2-nistp384"
                | "ecdsa-sha2-nistp521"
                | "ssh-rsa"
                | "rsa-sha2-256"
                | "rsa-sha2-512"
        ) {
            return Err(SupplyChainError::SshInvalidKey {
                reason: format!("unsupported or unsafe SSH key type `{key_type}`"),
            });
        }
        Ok((key_type.to_string(), parts[1].to_string()))
    }

    fn load_entries(&self) -> Result<BTreeMap<String, (String, String)>, SupplyChainError> {
        let mut map = BTreeMap::new();
        if !self.path.exists() {
            return Ok(map);
        }
        let raw = fs::read_to_string(&self.path).map_err(|e| SupplyChainError::Io {
            reason: e.to_string(),
        })?;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if parts.len() >= 3 {
                map.insert(
                    parts[0].to_string(),
                    (parts[1].to_string(), parts[2].to_string()),
                );
            }
        }
        Ok(map)
    }

    fn save_entries(
        &self,
        entries: &BTreeMap<String, (String, String)>,
    ) -> Result<(), SupplyChainError> {
        let mut out = String::new();
        for (hp, (ty, key)) in entries {
            out.push_str(&format!("{hp} {ty} {key}\n"));
        }
        write_file_atomic(&self.path, out.as_bytes(), true).map_err(|e| SupplyChainError::Io {
            reason: e.to_string(),
        })?;
        Ok(())
    }

    /// Explicitly pre-pins a host key out-of-band (idempotent on exact match; rejects replacement).
    pub fn trust_host_key(
        &self,
        host: &str,
        port: u16,
        public_key: &str,
    ) -> Result<(), SupplyChainError> {
        let hp = Self::format_host_port(host, port)?;
        let (ty, key) = Self::parse_public_key_line(public_key)?;
        let mut entries = self.load_entries()?;
        if let Some((existing_ty, existing_key)) = entries.get(&hp) {
            if existing_ty == &ty && existing_key == &key {
                return Ok(());
            }
            return Err(SupplyChainError::SshHostKeyMismatch { host_port: hp });
        }
        entries.insert(hp, (ty, key));
        self.save_entries(&entries)
    }

    /// Verifies a presented host key using TOFU on first contact and hard-failing on mismatch.
    pub fn verify_or_tofu(
        &self,
        host: &str,
        port: u16,
        presented_public_key: &str,
    ) -> Result<SshHostVerifyOutcome, SupplyChainError> {
        let hp = Self::format_host_port(host, port)?;
        let (ty, key) = Self::parse_public_key_line(presented_public_key)?;
        let mut entries = self.load_entries()?;
        if let Some((existing_ty, existing_key)) = entries.get(&hp) {
            if existing_ty == &ty && existing_key == &key {
                return Ok(SshHostVerifyOutcome::MatchedPinned);
            }
            return Err(SupplyChainError::SshHostKeyMismatch { host_port: hp });
        }
        entries.insert(hp, (ty, key));
        self.save_entries(&entries)?;
        Ok(SshHostVerifyOutcome::TrustedOnFirstUse)
    }

    /// Returns negotiated SSH host-key algorithms pinned to the stored key type (upgrading legacy
    /// `ssh-rsa` strictly to `rsa-sha2-512` / `rsa-sha2-256` and dropping SHA-1!).
    pub fn pinned_host_key_algorithms(
        &self,
        host: &str,
        port: u16,
    ) -> Result<Vec<&'static str>, SupplyChainError> {
        let hp = Self::format_host_port(host, port)?;
        let entries = self.load_entries()?;
        let Some((ty, _)) = entries.get(&hp) else {
            return Ok(vec![
                "ssh-ed25519",
                "ecdsa-sha2-nistp256",
                "rsa-sha2-512",
                "rsa-sha2-256",
            ]);
        };
        Ok(match ty.as_str() {
            "ssh-ed25519" => vec!["ssh-ed25519"],
            "ecdsa-sha2-nistp256" => vec!["ecdsa-sha2-nistp256"],
            "ecdsa-sha2-nistp384" => vec!["ecdsa-sha2-nistp384"],
            "ecdsa-sha2-nistp521" => vec!["ecdsa-sha2-nistp521"],
            "ssh-rsa" | "rsa-sha2-256" | "rsa-sha2-512" => vec!["rsa-sha2-512", "rsa-sha2-256"],
            _ => vec!["ssh-ed25519"],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn operation_journal_enforces_atomic_create_and_cas() {
        let dir = TempDir::new().unwrap();
        let journal = OperationJournal::new(dir.path()).unwrap();
        let rec = journal
            .create("sandbox", "sb1", "destroy", "sandboxes", json!({"n": 1}))
            .unwrap();
        assert!(matches!(
            journal.create("sandbox", "sb1", "destroy", "sandboxes", json!({})),
            Err(SupplyChainError::JournalExists { .. })
        ));
        assert!(matches!(
            journal.update_phase("sandbox", "sb1", "wrong_op", "state", "in_progress", json!({})),
            Err(SupplyChainError::JournalCasMismatch { .. })
        ));
        let updated = journal
            .update_phase("sandbox", "sb1", &rec.operation_id, "state", "in_progress", json!({}))
            .unwrap();
        assert_eq!(updated.phase, "state");
        journal.remove("sandbox", "sb1", &rec.operation_id).unwrap();
    }

    #[test]
    fn signed_manifest_verifier_validates_ed25519_jws_and_artifact_digest() {
        let dir = TempDir::new().unwrap();
        let artifact_path = dir.path().join("pkg.tar.gz");
        let artifact_bytes = b"verified-fabushi-controller-archive";
        fs::write(&artifact_path, artifact_bytes).unwrap();

        let signing_key = SigningKey::from_bytes(&[7u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let verifier = SignedPackageVerifier::new(verifying_key);

        let header = SignedManifestHeader {
            alg: "EdDSA".into(),
            kid: verifier.expected_kid().to_string(),
            typ: SIGNED_MANIFEST_JWS_TYP.into(),
        };
        let payload = SignedPackageManifestPayload {
            schema_version: 1,
            artifact: SignedArtifactSpec {
                name: "pkg.tar.gz".into(),
                sha256: hex::encode(Sha256::digest(artifact_bytes)),
                size: artifact_bytes.len() as u64,
                version: "2.71.0".into(),
                platform: "linux".into(),
                architecture: "x86_64".into(),
                media_type: "application/gzip".into(),
            },
            source_ref: "v2.71.0".into(),
        };
        let protected = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
        let sig = signing_key.sign(format!("{protected}.{payload_b64}").as_bytes());
        let env = SignedPackageJwsEnvelope {
            protected,
            payload: payload_b64,
            signature: URL_SAFE_NO_PAD.encode(sig.to_bytes()),
        };
        let raw_manifest = serde_json::to_vec(&env).unwrap();

        let verified = verifier
            .verify_manifest_and_file(&raw_manifest, &artifact_path)
            .unwrap();
        assert_eq!(verified.artifact.version, "2.71.0");

        // Tampering artifact fails closed.
        fs::write(&artifact_path, b"tampered").unwrap();
        assert!(matches!(
            verifier.verify_manifest_and_file(&raw_manifest, &artifact_path),
            Err(SupplyChainError::ManifestArtifactMismatch { .. })
        ));
        assert!(should_strip_auth_on_redirect(
            "https://api.github.com/repos/a/b",
            "https://objects.githubusercontent.com/dl"
        ));
    }

    #[test]
    fn ssh_known_hosts_pins_tofu_rejects_mismatch_and_drops_sha1_rsa() {
        let dir = TempDir::new().unwrap();
        let store = SshHostKeyStore::new(dir.path().join("known_hosts"));

        assert_eq!(
            store.verify_or_tofu("vm.local", 22, "ssh-rsa AAAAB3Nza").unwrap(),
            SshHostVerifyOutcome::TrustedOnFirstUse
        );
        assert_eq!(
            store.verify_or_tofu("vm.local", 22, "ssh-rsa AAAAB3Nza").unwrap(),
            SshHostVerifyOutcome::MatchedPinned
        );
        assert!(matches!(
            store.verify_or_tofu("vm.local", 22, "ssh-rsa DIFFERENT_KEY"),
            Err(SupplyChainError::SshHostKeyMismatch { .. })
        ));
        let algos = store.pinned_host_key_algorithms("vm.local", 22).unwrap();
        assert_eq!(algos, vec!["rsa-sha2-512", "rsa-sha2-256"]);
        assert!(!algos.contains(&"ssh-rsa"));
    }
}
