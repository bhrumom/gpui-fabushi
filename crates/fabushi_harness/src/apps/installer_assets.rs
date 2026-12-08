//! Strict CSP generation, safe MIME detection, staging extraction, smoke checks,
//! and rollback slot on-disk integrity verification for [`super::installer::FabushiAppInstaller`].

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use super::installer::InstallerError;
use super::manifest::{
    FABUSHI_APP_URI_SCHEME, FabushiAppManifestV1, validate_safe_archive_rel_path,
};
use super::package::{INTEGRITY_PATH, MANIFEST_PATH, VerifiedFappPackage, verify_bytes_sha256_ct};

/// Validates and normalizes an extra HTTP(S) origin (`http(s)://host[:port]`) for dynamic
/// `fabushi-app://` CSP directives (`connect-src` / `img-src`), rejecting wildcards, credentials,
/// control characters, and CSP directive separators.
pub fn normalize_csp_connect_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.bytes().any(|b| {
            b <= 0x20 || b == 0x7f || matches!(b, b';' | b',' | b'\'' | b'"' | b'*' | b'\\')
        })
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?;
    if host.is_empty()
        || host.bytes().any(|b| {
            b <= 0x20 || b == 0x7f || matches!(b, b';' | b',' | b'\'' | b'"' | b'*' | b'\\')
        })
    {
        return None;
    }
    let serialized = parsed.origin().ascii_serialization();
    if serialized.is_empty()
        || serialized == "null"
        || serialized.bytes().any(|b| {
            b <= 0x20 || b == 0x7f || matches!(b, b';' | b',' | b'\'' | b'"' | b'*' | b'\\')
        })
    {
        return None;
    }
    Some(serialized)
}

/// Builds a strict Content-Security-Policy header derived from `manifest.network.allow_hosts`.
pub fn build_strict_csp(manifest: &FabushiAppManifestV1) -> String {
    build_strict_csp_with_extra_connect_origins(manifest, &[])
}

/// Builds a strict Content-Security-Policy header derived from `manifest.network.allow_hosts` plus
/// host-validated extra connected server origins (e.g. the active Fabushi server base URL so
/// `.fapp` WebViews can stream real file uploads and fetch authenticated avatars cleanly).
pub fn build_strict_csp_with_extra_connect_origins(
    manifest: &FabushiAppManifestV1,
    extra_origins: &[String],
) -> String {
    let origin = format!("{FABUSHI_APP_URI_SCHEME}://{}", manifest.id);
    let scheme_src = format!("{FABUSHI_APP_URI_SCHEME}:");
    let mut connect_sources = vec!["'self'".to_string(), scheme_src.clone(), origin.clone()];
    let mut img_sources = vec![
        "'self'".to_string(),
        scheme_src.clone(),
        origin.clone(),
        "data:".to_string(),
        "blob:".to_string(),
    ];
    for host in &manifest.network.allow_hosts {
        let clean = host.trim().to_ascii_lowercase();
        if !clean.is_empty() {
            if manifest.network.allow_localhost && (clean == "localhost" || clean == "127.0.0.1") {
                connect_sources.push(format!("http://{clean}"));
            }
            connect_sources.push(format!("https://{clean}"));
            if manifest.network.allow_subdomains {
                connect_sources.push(format!("https://*.{clean}"));
            }
        }
    }
    for extra in extra_origins {
        if let Some(norm) = normalize_csp_connect_origin(extra) {
            if !connect_sources.iter().any(|s| s == &norm) {
                connect_sources.push(norm.clone());
            }
            if !img_sources.iter().any(|s| s == &norm) {
                img_sources.push(norm);
            }
        }
    }
    format!(
        "default-src 'self' {scheme_src} {origin}; script-src 'self' {scheme_src} {origin} 'wasm-unsafe-eval'; style-src 'self' {scheme_src} {origin} 'unsafe-inline'; img-src {}; font-src 'self' {scheme_src} {origin} data:; connect-src {}; object-src 'none'; base-uri 'none'; frame-ancestors 'none';",
        img_sources.join(" "),
        connect_sources.join(" ")
    )
}

/// Infers a safe MIME type for verified `.fapp` offline assets.
pub fn infer_mime_type(rel_path: &str) -> &'static str {
    let lower = rel_path.to_ascii_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if lower.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if lower.ends_with(".wasm") {
        "application/wasm"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".csv") {
        "text/csv; charset=utf-8"
    } else if lower.ends_with(".md") || lower.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

pub(super) fn extract_verified_files(
    verified: &VerifiedFappPackage,
    dest_dir: &Path,
) -> Result<(), InstallerError> {
    for (rel_path, bytes) in &verified.files {
        let clean = validate_safe_archive_rel_path(rel_path).map_err(|reason| {
            InstallerError::InvalidAssetPath {
                rel_path: rel_path.clone(),
                reason,
            }
        })?;
        let target = dest_dir.join(&clean);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, bytes)?;
    }
    Ok(())
}

pub(super) fn run_staging_smoke_check(
    verified: &VerifiedFappPackage,
    staging_dir: &Path,
) -> Result<(), InstallerError> {
    let mut check_paths = vec![MANIFEST_PATH.to_string()];
    for opt in [
        &verified.manifest.entry.web_index,
        &verified.manifest.entry.ui_schema,
        &verified.manifest.entry.logic_wasm,
    ] {
        if let Some(p) = opt {
            check_paths.push(p.clone());
        }
    }
    for rel in check_paths {
        let expected = verified
            .file_hashes
            .get(&rel)
            .ok_or_else(|| InstallerError::SmokeCheckFailed {
                app_id: verified.manifest.id.clone(),
                reason: format!("missing integrity hash for `{rel}`"),
            })?;
        let disk_bytes = fs::read(staging_dir.join(&rel)).map_err(|e| {
            InstallerError::SmokeCheckFailed {
                app_id: verified.manifest.id.clone(),
                reason: format!("failed reading staged `{rel}`: {e}"),
            }
        })?;
        if !verify_bytes_sha256_ct(&disk_bytes, expected) {
            return Err(InstallerError::SmokeCheckFailed {
                app_id: verified.manifest.id.clone(),
                reason: format!("staged `{rel}` failed SHA-256 verification"),
            });
        }
    }
    Ok(())
}

fn read_regular_non_symlink(
    path: &Path,
    app_id: &str,
    rel_label: &str,
) -> Result<Vec<u8>, InstallerError> {
    let meta = fs::symlink_metadata(path).map_err(|_| InstallerError::AssetIntegrityFailed {
        app_id: app_id.to_string(),
        rel_path: rel_label.to_string(),
        reason: "expected rollback slot file missing".to_string(),
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(InstallerError::AssetIntegrityFailed {
            app_id: app_id.to_string(),
            rel_path: rel_label.to_string(),
            reason: "rollback slot entry is a symlink or non-regular file".to_string(),
        });
    }
    Ok(fs::read(path)?)
}

pub(super) fn verify_slot_on_disk(
    slot_dir: &Path,
    app_id: &str,
    expected_integrity_sha256: Option<&str>,
) -> Result<(FabushiAppManifestV1, BTreeMap<String, String>), InstallerError> {
    let expected_integrity = expected_integrity_sha256
        .filter(|s| s.len() == 64)
        .ok_or_else(|| InstallerError::AssetIntegrityFailed {
            app_id: app_id.to_string(),
            rel_path: INTEGRITY_PATH.to_string(),
            reason: "missing pinned integrity.sha256 digest for rollback slot".to_string(),
        })?;

    let integrity_bytes =
        read_regular_non_symlink(&slot_dir.join(INTEGRITY_PATH), app_id, INTEGRITY_PATH)?;
    if !verify_bytes_sha256_ct(&integrity_bytes, expected_integrity) {
        return Err(InstallerError::AssetIntegrityFailed {
            app_id: app_id.to_string(),
            rel_path: INTEGRITY_PATH.to_string(),
            reason: "rollback slot integrity.sha256 does not match trusted registry digest"
                .to_string(),
        });
    }
    let integrity_raw =
        String::from_utf8(integrity_bytes).map_err(|_| InstallerError::AssetIntegrityFailed {
            app_id: app_id.to_string(),
            rel_path: INTEGRITY_PATH.to_string(),
            reason: "rollback slot integrity.sha256 is not valid UTF-8".to_string(),
        })?;

    let mut hashes = BTreeMap::new();
    for line in integrity_raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Some((digest, rel)) = line.split_once("  ") else {
            return Err(InstallerError::AssetIntegrityFailed {
                app_id: app_id.to_string(),
                rel_path: INTEGRITY_PATH.to_string(),
                reason: "corrupt integrity.sha256 in rollback slot".to_string(),
            });
        };
        let clean = validate_safe_archive_rel_path(rel).map_err(|reason| {
            InstallerError::InvalidAssetPath {
                rel_path: rel.to_string(),
                reason,
            }
        })?;
        let disk_bytes = read_regular_non_symlink(&slot_dir.join(&clean), app_id, &clean)?;
        if !verify_bytes_sha256_ct(&disk_bytes, digest) {
            return Err(InstallerError::AssetIntegrityFailed {
                app_id: app_id.to_string(),
                rel_path: clean,
                reason: "rollback slot file tampered".to_string(),
            });
        }
        hashes.insert(clean, digest.to_ascii_lowercase());
    }
    if !hashes.contains_key(MANIFEST_PATH) {
        return Err(InstallerError::AssetIntegrityFailed {
            app_id: app_id.to_string(),
            rel_path: MANIFEST_PATH.to_string(),
            reason: "manifest.json is absent from rollback integrity.sha256".to_string(),
        });
    }

    let manifest_bytes =
        read_regular_non_symlink(&slot_dir.join(MANIFEST_PATH), app_id, MANIFEST_PATH)?;
    let manifest: FabushiAppManifestV1 = serde_json::from_slice(&manifest_bytes)?;
    if manifest.id != app_id {
        return Err(InstallerError::AssetIntegrityFailed {
            app_id: app_id.to_string(),
            rel_path: MANIFEST_PATH.to_string(),
            reason: format!(
                "rollback manifest.id `{}` does not match `{app_id}`",
                manifest.id
            ),
        });
    }
    super::manifest::validate_manifest(&manifest)?;
    Ok((manifest, hashes))
}

