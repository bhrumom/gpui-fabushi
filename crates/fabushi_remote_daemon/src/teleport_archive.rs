//! Low-level Consented Session Teleport archive inspection, sensitivity classification,
//! constant-time SHA-256 verification, and bounded path-confined tar / tar.gz extraction.
//!
//! Security guarantees:
//! - Archive size capped BEFORE decompression (`MAX_TELEPORT_ARCHIVE_BYTES`).
//! - Total extracted bytes capped DURING streaming read (`MAX_TELEPORT_EXTRACTED_BYTES`),
//!   defeating gzip/tar bombs without any unbounded `read_to_end`.
//! - Rejects symlinks, hardlinks, FIFOs, device nodes, absolute paths, `..`, backslashes,
//!   Windows drive letters, and NUL bytes.
//! - Extracts into a staging directory inside a canonicalized destination root and verifies
//!   every target parent stays strictly inside the canonical root before committing.

use crate::auth::constant_time_eq_secret;
use crate::guest_files::{
    ensure_canonical_root, reject_symlinks_along_path, sanitize_relative_path,
};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

/// Hard cap on raw incoming Teleport archive bytes (32 MiB).
pub const MAX_TELEPORT_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;

/// Hard cap on total decompressed/extracted bytes across all entries in one Teleport import (64 MiB).
pub const MAX_TELEPORT_EXTRACTED_BYTES: u64 = 64 * 1024 * 1024;

/// Hard cap on total archive entries inspected or extracted in a single Teleport operation.
pub const MAX_TELEPORT_ENTRY_COUNT: usize = 512;

/// Entry metadata returned by bounded archive inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedArchiveEntry {
    pub relative_path: String,
    pub size_bytes: u64,
    pub sensitive: bool,
    pub sensitivity_reason: Option<String>,
}

/// Report returned after a verified, confined Teleport archive extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedArchiveReport {
    pub destination_dir: PathBuf,
    pub extracted_files: Vec<String>,
    pub total_bytes: u64,
    pub sha256_hex: String,
}

/// Classifies whether a path or label references sensitive session/credential/browser data
/// requiring explicit `acknowledged_sensitive_ids` consent before Teleport import.
pub fn classify_sensitivity(path_or_label: &str) -> Option<&'static str> {
    let lower = path_or_label.trim().to_ascii_lowercase().replace('\\', "/");
    let segments: Vec<&str> = lower.split('/').filter(|s| !s.is_empty()).collect();

    for seg in &segments {
        match *seg {
            ".ssh" | ".gnupg" | ".aws" | ".kube" | ".docker" | ".netrc" | ".npmrc" | ".pypirc"
            | "keychain" | "keychains" | "key4.db" | "logins.json" | "cookies"
            | "cookies.sqlite" | "login data" | "web data" | "local state" | "credentials"
            | "credentials.json" | "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa"
            | "known_hosts" | "authorized_keys" => {
                return Some("credential_or_browser_store");
            }
            _ => {}
        }
        if *seg == ".env" || seg.starts_with(".env.") {
            return Some("dotenv_secret");
        }
        if seg.ends_with(".pem")
            || seg.ends_with(".key")
            || seg.ends_with(".p12")
            || seg.ends_with(".pfx")
            || seg.ends_with(".jks")
            || seg.ends_with(".kdbx")
        {
            return Some("private_key_or_keystore");
        }
        if seg.contains("secret")
            || seg.contains("token")
            || seg.contains("passwd")
            || seg.contains("password")
            || seg.contains("apikey")
            || seg.contains("api_key")
            || seg.contains("cookie")
            || seg.contains("keychain")
            || seg.contains("vault")
        {
            return Some("sensitive_keyword_match");
        }
    }

    if lower.contains("google/chrome")
        || lower.contains("chromium")
        || lower.contains("firefox/profiles")
        || lower.contains("safari/")
        || lower.contains("application support/arc")
        || lower.contains("brave-browser")
        || lower.contains("microsoft edge")
    {
        return Some("browser_profile_path");
    }

    None
}

/// Computes lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Verifies `archive_bytes` against `expected_sha256_hex` in constant time, rejecting malformed
/// digests or mismatches.
pub fn verify_archive_sha256(
    archive_bytes: &[u8],
    expected_sha256_hex: &str,
) -> Result<String, String> {
    let trimmed = expected_sha256_hex.trim().to_ascii_lowercase();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(
            "invalid sha256_digest: expected 64 hexadecimal characters (SHA-256)".to_string(),
        );
    }
    let actual = sha256_hex(archive_bytes);
    if !constant_time_eq_secret(actual.as_bytes(), trimmed.as_bytes()) {
        return Err(format!(
            "SHA-256 digest mismatch: expected {trimmed}, computed {actual}"
        ));
    }
    Ok(actual)
}

fn is_gzip_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b
}

/// Sanitizes a manifest identifier into a single safe directory name (`[a-zA-Z0-9_-]{1,64}`).
pub fn sanitize_manifest_dir_name(manifest_id: &str) -> Result<String, String> {
    let trimmed = manifest_id.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("manifest_id must be 1..=64 characters".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!(
            "manifest_id '{trimmed}' contains forbidden characters (allowed: [A-Za-z0-9_-])"
        ));
    }
    Ok(trimmed.to_string())
}

fn open_tar_reader<'a>(archive_bytes: &'a [u8]) -> Box<dyn Read + 'a> {
    if is_gzip_magic(archive_bytes) {
        Box::new(GzDecoder::new(Cursor::new(archive_bytes)))
    } else {
        Box::new(Cursor::new(archive_bytes))
    }
}

/// Inspects a `.tar` or `.tar.gz` archive in memory with strict entry/size caps and path validation,
/// without touching disk.
pub fn inspect_tar_archive(archive_bytes: &[u8]) -> Result<Vec<InspectedArchiveEntry>, String> {
    if archive_bytes.is_empty() {
        return Err("teleport archive payload must not be empty".to_string());
    }
    if archive_bytes.len() > MAX_TELEPORT_ARCHIVE_BYTES {
        return Err(format!(
            "teleport archive size {} bytes exceeds maximum {MAX_TELEPORT_ARCHIVE_BYTES} bytes",
            archive_bytes.len()
        ));
    }

    let reader = open_tar_reader(archive_bytes);
    // Bound total stream bytes read from decompressor to defeat gzip bombs during inspection.
    let bounded_stream = reader.take(MAX_TELEPORT_EXTRACTED_BYTES.saturating_add(1024 * 1024));
    let mut archive = tar::Archive::new(bounded_stream);
    let entries = archive
        .entries()
        .map_err(|err| format!("failed to parse teleport tar archive: {err}"))?;

    let mut out = Vec::new();
    let mut total_bytes: u64 = 0;
    for entry_res in entries {
        if out.len() >= MAX_TELEPORT_ENTRY_COUNT {
            return Err(format!(
                "teleport archive exceeds maximum entry count ({MAX_TELEPORT_ENTRY_COUNT})"
            ));
        }
        let entry = entry_res.map_err(|err| format!("invalid tar entry: {err}"))?;
        let entry_type = entry.header().entry_type();
        if !(entry_type.is_file() || entry_type.is_dir()) {
            return Err(format!(
                "forbidden tar entry type '{entry_type:?}' (symlinks/hardlinks/devices blocked)"
            ));
        }
        let raw_path = entry
            .path()
            .map_err(|err| format!("invalid tar entry path: {err}"))?;
        let raw_str = raw_path.to_string_lossy().to_string();
        let clean_rel = sanitize_relative_path(&raw_str)?;
        if entry_type.is_dir() {
            continue;
        }
        let size = entry
            .header()
            .size()
            .map_err(|err| format!("invalid tar entry size: {err}"))?;
        total_bytes = total_bytes.saturating_add(size);
        if total_bytes > MAX_TELEPORT_EXTRACTED_BYTES {
            return Err(format!(
                "teleport archive total extracted size exceeds maximum {MAX_TELEPORT_EXTRACTED_BYTES} bytes"
            ));
        }
        let rel_str = clean_rel.to_string_lossy().replace('\\', "/");
        let reason = classify_sensitivity(&rel_str);
        out.push(InspectedArchiveEntry {
            relative_path: rel_str,
            size_bytes: size,
            sensitive: reason.is_some(),
            sensitivity_reason: reason.map(ToString::to_string),
        });
    }

    Ok(out)
}

/// Verifies archive size + SHA-256 digest and extracts ONLY allowed entries (or all regular files
/// when `allowed_paths` is `None`) strictly inside `<dest_root>/<manifest_id>/` via an atomic
/// staging directory that is cleaned up on any failure.
pub fn extract_tar_archive_verified(
    archive_bytes: &[u8],
    expected_sha256_hex: &str,
    dest_root: &Path,
    manifest_id: &str,
    allowed_paths: Option<&HashSet<PathBuf>>,
) -> Result<ExtractedArchiveReport, String> {
    if archive_bytes.is_empty() {
        return Err("teleport archive payload must not be empty".to_string());
    }
    if archive_bytes.len() > MAX_TELEPORT_ARCHIVE_BYTES {
        return Err(format!(
            "teleport archive size {} bytes exceeds maximum {MAX_TELEPORT_ARCHIVE_BYTES} bytes",
            archive_bytes.len()
        ));
    }

    // 1. Constant-time SHA-256 digest verification BEFORE touching the tar reader or filesystem!
    let verified_sha = verify_archive_sha256(archive_bytes, expected_sha256_hex)?;

    // 2. Canonicalize destination root and create isolated staging directory.
    let canonical_root = ensure_canonical_root(dest_root)?;
    let safe_manifest_dir = sanitize_manifest_dir_name(manifest_id)?;
    let staging_name = format!(".staging-{safe_manifest_dir}-{}", uuid::Uuid::new_v4());
    let staging_dir = canonical_root.join(&staging_name);
    let final_dir = canonical_root.join(&safe_manifest_dir);

    std::fs::create_dir_all(&staging_dir)
        .map_err(|err| format!("failed to create teleport staging directory: {err}"))?;

    let extract_res = (|| -> Result<(Vec<String>, u64), String> {
        let canonical_staging = ensure_canonical_root(&staging_dir)?;
        let reader = open_tar_reader(archive_bytes);
        // Bound total decompressed bytes read across ALL entries (including skipped unapproved entries)
        // so an oversized skipped entry cannot trigger an unbounded gzip bomb.
        let bounded_stream =
            reader.take(MAX_TELEPORT_EXTRACTED_BYTES.saturating_add(1024 * 1024));
        let mut archive = tar::Archive::new(bounded_stream);
        let entries = archive
            .entries()
            .map_err(|err| format!("failed to open teleport tar archive: {err}"))?;

        let mut extracted_files = Vec::new();
        let mut entry_count: usize = 0;
        let mut total_written: u64 = 0;

        for entry_res in entries {
            entry_count += 1;
            if entry_count > MAX_TELEPORT_ENTRY_COUNT {
                return Err(format!(
                    "teleport archive exceeds maximum entry count ({MAX_TELEPORT_ENTRY_COUNT})"
                ));
            }
            let entry = entry_res.map_err(|err| format!("corrupt tar entry: {err}"))?;
            let entry_type = entry.header().entry_type();
            if !(entry_type.is_file() || entry_type.is_dir()) {
                return Err(format!(
                    "path_safety_violation: forbidden tar entry type '{entry_type:?}' (symlinks/hardlinks/devices blocked)"
                ));
            }
            let raw_path = entry
                .path()
                .map_err(|err| format!("invalid tar entry path: {err}"))?;
            let raw_str = raw_path.to_string_lossy().to_string();
            let clean_rel = sanitize_relative_path(&raw_str)?;

            if entry_type.is_dir() {
                continue;
            }
            if let Some(allowed) = allowed_paths {
                if !allowed.contains(&clean_rel) {
                    continue;
                }
            }

            reject_symlinks_along_path(&canonical_staging, &clean_rel)?;
            let target = canonical_staging.join(&clean_rel);
            let parent = target
                .parent()
                .ok_or_else(|| "extracted file missing parent directory".to_string())?;
            if !parent.exists() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| format!("failed to create directory: {err}"))?;
            }
            reject_symlinks_along_path(&canonical_staging, &clean_rel)?;
            let canonical_parent = std::fs::canonicalize(parent)
                .map_err(|err| format!("failed to canonicalize parent: {err}"))?;
            if !canonical_parent.starts_with(&canonical_staging) {
                return Err(format!(
                    "path traversal blocked: '{}' escapes staging root",
                    clean_rel.display()
                ));
            }

            let mut out_file = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&target)
                .map_err(|err| format!("failed to create extracted file: {err}"))?;

            let remaining = MAX_TELEPORT_EXTRACTED_BYTES.saturating_sub(total_written);
            let mut limited = entry.take(remaining.saturating_add(1));
            let mut buf = [0u8; 8192];
            let mut file_written: u64 = 0;
            loop {
                let n = limited
                    .read(&mut buf)
                    .map_err(|err| format!("failed reading tar entry stream: {err}"))?;
                if n == 0 {
                    break;
                }
                file_written = file_written.saturating_add(n as u64);
                if total_written.saturating_add(file_written) > MAX_TELEPORT_EXTRACTED_BYTES {
                    return Err(format!(
                        "extracted archive size exceeds maximum {MAX_TELEPORT_EXTRACTED_BYTES} bytes"
                    ));
                }
                out_file
                    .write_all(&buf[..n])
                    .map_err(|err| format!("failed writing extracted file: {err}"))?;
            }
            out_file
                .sync_data()
                .map_err(|err| format!("failed syncing extracted file: {err}"))?;
            total_written = total_written.saturating_add(file_written);
            extracted_files.push(clean_rel.to_string_lossy().replace('\\', "/"));
        }

        Ok((extracted_files, total_written))
    })();

    match extract_res {
        Ok((extracted_files, total_bytes)) => {
            if final_dir.exists() {
                let meta = std::fs::symlink_metadata(&final_dir)
                    .map_err(|err| format!("failed to stat destination dir: {err}"))?;
                if meta.file_type().is_symlink() {
                    let _ = std::fs::remove_dir_all(&staging_dir);
                    return Err("refusing to replace symlink at teleport destination".to_string());
                }
                std::fs::remove_dir_all(&final_dir)
                    .map_err(|err| format!("failed to replace previous teleport destination: {err}"))?;
            }
            std::fs::rename(&staging_dir, &final_dir).map_err(|err| {
                let _ = std::fs::remove_dir_all(&staging_dir);
                format!("failed to commit teleport staging dir: {err}")
            })?;
            Ok(ExtractedArchiveReport {
                destination_dir: final_dir,
                extracted_files,
                total_bytes,
                sha256_hex: verified_sha,
            })
        }
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staging_dir);
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    fn build_tar_bytes(entries: &[(&str, &[u8])], gzip: bool) -> Vec<u8> {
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
        if gzip {
            let mut enc = GzEncoder::new(Vec::new(), Compression::default());
            enc.write_all(&raw).unwrap();
            enc.finish().unwrap()
        } else {
            raw
        }
    }

    fn build_raw_traversal_tar(raw_name: &[u8], data: &[u8]) -> Vec<u8> {
        // Craft a valid 512-byte ustar/gnu header directly to test malicious `../` or `/etc/passwd`
        // entries that `tar::Builder::append_data` itself refuses to generate.
        let mut block = [0u8; 512];
        block[..raw_name.len()].copy_from_slice(raw_name);
        block[100..107].copy_from_slice(b"0000644");
        block[108..115].copy_from_slice(b"0000000");
        block[116..123].copy_from_slice(b"0000000");
        let size_oct = format!("{:011o}", data.len());
        block[124..135].copy_from_slice(size_oct.as_bytes());
        block[136..147].copy_from_slice(b"00000000000");
        block[148..156].fill(b' ');
        block[156] = b'0'; // regular file
        block[257..263].copy_from_slice(b"ustar\0");
        block[263..265].copy_from_slice(b"00");
        let cksum: u32 = block.iter().map(|&b| b as u32).sum();
        let cksum_str = format!("{cksum:06o}\0 ");
        block[148..156].copy_from_slice(cksum_str.as_bytes());

        let mut out = Vec::new();
        out.extend_from_slice(&block);
        out.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        out.resize(out.len() + pad, 0);
        out.resize(out.len() + 1024, 0); // two EOF zero blocks
        out
    }

    #[test]
    fn sensitivity_classifier_flags_secrets_and_browser_profiles() {
        assert!(classify_sensitivity(".ssh/id_ed25519").is_some());
        assert!(classify_sensitivity("Chrome/Default/Cookies").is_some());
        assert!(classify_sensitivity("app/.env.production").is_some());
        assert!(classify_sensitivity("certs/server.pem").is_some());
        assert!(classify_sensitivity("workspace/notes.md").is_none());
    }

    #[test]
    fn extract_rejects_sha256_mismatch_and_leaves_zero_artifacts() {
        let tmp = tempfile::TempDir::new().unwrap();
        let archive = build_tar_bytes(&[("project/readme.txt", b"hello")], true);
        let wrong_sha = "a".repeat(64);

        let err = extract_tar_archive_verified(&archive, &wrong_sha, tmp.path(), "m1", None)
            .expect_err("sha mismatch must fail");
        assert!(err.contains("SHA-256 digest mismatch"));
        assert!(!tmp.path().join("m1").exists());
    }

    #[test]
    fn extract_rejects_path_traversal_and_symlinks() {
        let tmp = tempfile::TempDir::new().unwrap();

        let bad_tar = build_raw_traversal_tar(b"../../etc/evil.txt", b"pwned");
        let sha = sha256_hex(&bad_tar);
        let err = extract_tar_archive_verified(&bad_tar, &sha, tmp.path(), "m_trav", None)
            .expect_err("path traversal must be rejected");
        assert!(err.contains("traversal") || err.contains("forbidden"));
        assert!(!tmp.path().join("m_trav").exists());

        let abs_tar = build_raw_traversal_tar(b"/tmp/evil.txt", b"pwned");
        let abs_sha = sha256_hex(&abs_tar);
        assert!(
            extract_tar_archive_verified(&abs_tar, &abs_sha, tmp.path(), "m_abs", None).is_err()
        );

        let mut sym_tar = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut sym_tar);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            builder.append_link(&mut header, "link_out", "/etc/passwd").unwrap();
            builder.finish().unwrap();
        }
        let sym_sha = sha256_hex(&sym_tar);
        let sym_err = extract_tar_archive_verified(&sym_tar, &sym_sha, tmp.path(), "m_sym", None)
            .expect_err("symlink entry in tar must be rejected");
        assert!(sym_err.contains("symlinks"));
    }

    #[test]
    fn extract_verified_tar_gz_filters_allowed_paths_and_commits_cleanly() {
        let tmp = tempfile::TempDir::new().unwrap();
        let archive = build_tar_bytes(
            &[
                ("docs/keep.txt", b"allowed content"),
                ("docs/skip.txt", b"unselected content"),
            ],
            true,
        );
        let sha = sha256_hex(&archive);
        let mut allowed = HashSet::new();
        allowed.insert(PathBuf::from("docs/keep.txt"));

        let report =
            extract_tar_archive_verified(&archive, &sha, tmp.path(), "m_ok", Some(&allowed))
                .expect("verified extraction succeeds");
        assert_eq!(report.extracted_files, vec!["docs/keep.txt".to_string()]);
        assert_eq!(report.sha256_hex, sha);
        assert_eq!(
            std::fs::read(report.destination_dir.join("docs/keep.txt")).unwrap(),
            b"allowed content"
        );
        assert!(!report.destination_dir.join("docs/skip.txt").exists());
    }
}
