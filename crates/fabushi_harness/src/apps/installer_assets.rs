//! Strict CSP generation, safe MIME detection, staging extraction, smoke checks,
//! and rollback slot on-disk integrity verification for [`super::installer::FabushiAppInstaller`].

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use chrono::Utc;
use parking_lot::Mutex;
use uuid::Uuid;

use super::installer::{
    ActiveSlotPointer, AppSlot, InstalledAppRecord, InstalledAppStatus, InstallerError,
    VerifiedAsset,
};
use super::manifest::{
    FABUSHI_APP_URI_SCHEME, FabushiAppManifestV1, validate_safe_archive_rel_path,
};
use super::package::{INTEGRITY_PATH, MANIFEST_PATH, VerifiedFappPackage, verify_bytes_sha256_ct};
use crate::atomic_io::write_file_atomic;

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
        "default-src 'self' {scheme_src} {origin}; script-src 'self' {scheme_src} {origin} 'wasm-unsafe-eval'; style-src 'self' {scheme_src} {origin} 'unsafe-inline'; img-src {}; font-src 'self' {scheme_src} {origin} data:; connect-src {}; worker-src 'self' {scheme_src} blob: data:; media-src 'self' {scheme_src} blob: data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none';",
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
    } else if lower.ends_with(".glsl") || lower.ends_with(".wgsl") {
        "text/plain; charset=utf-8"
    } else if lower.ends_with(".glb") {
        "model/gltf-binary"
    } else if lower.ends_with(".gltf") {
        "model/gltf+json"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".m4a") {
        "audio/mp4"
    } else if lower.ends_with(".ogg") {
        "audio/ogg"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else if lower.ends_with(".mp4") {
        "video/mp4"
    } else if lower.ends_with(".webm") {
        "video/webm"
    } else if lower.ends_with(".woff2") {
        "font/woff2"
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

/// Extracts, smoke-checks, renames into `target_slot`, and writes `active.json` atomically
/// completely outside the in-memory registry mutex.
pub(super) fn stage_verified_slot(
    app_dir: &Path,
    verified: &VerifiedFappPackage,
    target_slot: AppSlot,
    active_pointer_file_name: &str,
) -> Result<(PathBuf, ActiveSlotPointer), InstallerError> {
    let tx_id = Uuid::new_v4().simple().to_string();
    let staging_dir = app_dir.join("staging").join(&tx_id);
    let target_dir = app_dir.join(target_slot.dir_name());

    let stage_res = (|| -> Result<ActiveSlotPointer, InstallerError> {
        fs::create_dir_all(&staging_dir)?;
        fs::create_dir_all(app_dir.join("data"))?;
        extract_verified_files(verified, &staging_dir)?;
        run_staging_smoke_check(verified, &staging_dir)?;
        if target_dir.exists() {
            fs::remove_dir_all(&target_dir)?;
        }
        fs::rename(&staging_dir, &target_dir)?;
        let pointer = ActiveSlotPointer {
            slot: target_slot,
            version: verified.manifest.version.clone(),
            package_sha256: verified.package_sha256.clone(),
            activated_at_ms: Utc::now().timestamp_millis(),
        };
        let pointer_bytes = serde_json::to_vec(&pointer)?;
        write_file_atomic(&app_dir.join(active_pointer_file_name), &pointer_bytes, true)?;
        Ok(pointer)
    })();

    if stage_res.is_err() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    stage_res.map(|pointer| (target_dir, pointer))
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

const MAX_VERIFIED_ASSET_CACHE_ENTRIES: usize = 1024;
const MAX_VERIFIED_ASSET_CACHE_TOTAL_BYTES: usize = 96 * 1024 * 1024;
const MAX_SINGLE_CACHED_ASSET_BYTES: usize = 16 * 1024 * 1024;
const MAX_WARM_BYTES_PER_INSTALL: usize = 24 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AssetFileFingerprint {
    file_len: u64,
    mtime_nanos: u128,
    #[cfg(unix)]
    inode: u64,
}

fn file_metadata_fingerprint(meta: &fs::Metadata) -> Option<AssetFileFingerprint> {
    let modified = meta.modified().ok()?;
    let mtime_nanos = modified.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    #[cfg(unix)]
    let inode = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    Some(AssetFileFingerprint {
        file_len: meta.len(),
        mtime_nanos,
        #[cfg(unix)]
        inode,
    })
}

type AssetCacheKey = (String, String, String);
type CspCacheKey = (String, String, String);

struct SharedVerifiedAssetOwner(Arc<VerifiedAsset>);

impl AsRef<[u8]> for SharedVerifiedAssetOwner {
    fn as_ref(&self) -> &[u8] {
        &self.0.bytes
    }
}

/// Converts a shared `Arc<VerifiedAsset>` into zero-copy `axum::body::Bytes` without cloning
/// the underlying payload buffer.
pub fn verified_asset_arc_to_bytes(asset: &Arc<VerifiedAsset>) -> axum::body::Bytes {
    axum::body::Bytes::from_owner(SharedVerifiedAssetOwner(Arc::clone(asset)))
}

struct CachedVerifiedAsset {
    expected_sha256: String,
    fingerprint: AssetFileFingerprint,
    asset: Arc<VerifiedAsset>,
    last_access_tick: u64,
}

#[derive(Default)]
struct VerifiedAssetCacheInner {
    entries: HashMap<AssetCacheKey, CachedVerifiedAsset>,
    csp_headers: HashMap<CspCacheKey, String>,
    total_bytes: usize,
    access_tick: u64,
}

/// Bounded LRU cache of SHA-256 verified offline `.fapp` assets keyed by
/// `(app_id, slot_dir, rel_path)` and validated against on-disk metadata (`len`, `mtime`, `ino`)
/// plus signed `expected_sha256` on every lookup.
#[derive(Default)]
pub(super) struct VerifiedAssetCache {
    inner: Mutex<VerifiedAssetCacheInner>,
}

impl VerifiedAssetCache {
    pub(super) fn get(
        &self,
        key: &AssetCacheKey,
        expected_sha256: &str,
        fingerprint: AssetFileFingerprint,
    ) -> Option<Arc<VerifiedAsset>> {
        let mut guard = self.inner.lock();
        let next_tick = guard.access_tick.wrapping_add(1);
        guard.access_tick = next_tick;
        let entry = guard.entries.get_mut(key)?;
        if entry.expected_sha256 == expected_sha256 && entry.fingerprint == fingerprint {
            entry.last_access_tick = next_tick;
            return Some(Arc::clone(&entry.asset));
        }
        None
    }

    pub(super) fn get_or_build_csp(&self, rec: &InstalledAppRecord) -> String {
        let key: CspCacheKey = (
            rec.app_id.clone(),
            rec.active_slot.dir_name().to_string(),
            rec.integrity_sha256.clone(),
        );
        {
            let guard = self.inner.lock();
            if let Some(cached) = guard.csp_headers.get(&key) {
                return cached.clone();
            }
        }
        let built = build_strict_csp(&rec.manifest);
        let mut guard = self.inner.lock();
        if guard.csp_headers.len() >= 256 {
            guard.csp_headers.clear();
        }
        guard.csp_headers.insert(key, built.clone());
        built
    }

    pub(super) fn insert(
        &self,
        key: AssetCacheKey,
        expected_sha256: String,
        fingerprint: AssetFileFingerprint,
        asset: Arc<VerifiedAsset>,
    ) {
        let asset_bytes = asset.bytes.len();
        if asset_bytes > MAX_SINGLE_CACHED_ASSET_BYTES {
            return;
        }
        let mut guard = self.inner.lock();
        if let Some(prev) = guard.entries.remove(&key) {
            guard.total_bytes = guard.total_bytes.saturating_sub(prev.asset.bytes.len());
        }
        while !guard.entries.is_empty()
            && (guard.entries.len() >= MAX_VERIFIED_ASSET_CACHE_ENTRIES
                || guard.total_bytes.saturating_add(asset_bytes)
                    > MAX_VERIFIED_ASSET_CACHE_TOTAL_BYTES)
        {
            let Some(oldest_key) = guard
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_access_tick)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(evicted) = guard.entries.remove(&oldest_key) {
                guard.total_bytes = guard.total_bytes.saturating_sub(evicted.asset.bytes.len());
            }
        }
        let next_tick = guard.access_tick.wrapping_add(1);
        guard.access_tick = next_tick;
        guard.total_bytes = guard.total_bytes.saturating_add(asset_bytes);
        guard.entries.insert(
            key,
            CachedVerifiedAsset {
                expected_sha256,
                fingerprint,
                asset,
                last_access_tick: next_tick,
            },
        );
    }

    pub(super) fn remove(&self, key: &AssetCacheKey) {
        let mut guard = self.inner.lock();
        if let Some(prev) = guard.entries.remove(key) {
            guard.total_bytes = guard.total_bytes.saturating_sub(prev.asset.bytes.len());
        }
    }

    pub(super) fn invalidate_app(&self, app_id: &str) {
        let mut guard = self.inner.lock();
        let mut removed_bytes = 0usize;
        guard.entries.retain(|k, v| {
            if k.0 == app_id {
                removed_bytes = removed_bytes.saturating_add(v.asset.bytes.len());
                false
            } else {
                true
            }
        });
        guard.csp_headers.retain(|k, _| k.0 != app_id);
        guard.total_bytes = guard.total_bytes.saturating_sub(removed_bytes);
    }
}

/// Immediately pre-warms freshly installed & verified files into [`VerifiedAssetCache`] using the
/// post-rename on-disk metadata fingerprint so the first loopback HTTP GET is an instant RAM hit
/// while still failing closed on any subsequent on-disk tampering.
pub(super) fn warm_installed_assets_into_cache(
    cache: &VerifiedAssetCache,
    slot_dir: &Path,
    rec: &InstalledAppRecord,
    files: &BTreeMap<String, Vec<u8>>,
) {
    let slot_name = rec.active_slot.dir_name();
    let csp_header = cache.get_or_build_csp(rec);
    let mut warmed_bytes = 0usize;

    let web_index = rec.manifest.entry.web_index.as_deref();
    let mut ordered_paths: Vec<&String> = Vec::with_capacity(files.len());
    if let Some(idx) = web_index
        && let Some((k, _)) = files.get_key_value(idx)
    {
        ordered_paths.push(k);
    }
    for k in files.keys() {
        if web_index == Some(k.as_str())
            || matches!(k.as_str(), MANIFEST_PATH | INTEGRITY_PATH | "signature.ed25519")
        {
            continue;
        }
        ordered_paths.push(k);
    }

    for rel in ordered_paths {
        let Some(bytes) = files.get(rel) else {
            continue;
        };
        if bytes.len() > MAX_SINGLE_CACHED_ASSET_BYTES
            || warmed_bytes.saturating_add(bytes.len()) > MAX_WARM_BYTES_PER_INSTALL
        {
            continue;
        }
        let Some(expected_sha) = rec.file_hashes.get(rel) else {
            continue;
        };
        let file_path = slot_dir.join(rel);
        let Ok(meta) = fs::symlink_metadata(&file_path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Some(fp) = file_metadata_fingerprint(&meta) else {
            continue;
        };
        let asset = Arc::new(VerifiedAsset {
            app_id: rec.app_id.clone(),
            mime_type: infer_mime_type(rel).to_string(),
            csp_header: csp_header.clone(),
            rel_path: rel.clone(),
            bytes: bytes.clone(),
            sha256: expected_sha.clone(),
        });
        let key: AssetCacheKey = (rec.app_id.clone(), slot_name.to_string(), rel.clone());
        cache.insert(key, expected_sha.clone(), fp, asset);
        warmed_bytes = warmed_bytes.saturating_add(bytes.len());
    }
}

/// Resolves and verifies an offline `.fapp` asset completely outside the installer registry lock,
/// serving verified hits from `cache` only when on-disk metadata (`len`, `mtime`, `ino`) and
/// signed `expected_sha256` match.
pub(super) fn resolve_verified_asset_from_disk(
    cache: &VerifiedAssetCache,
    apps_root: &Path,
    rec: &InstalledAppRecord,
    rel_path: &str,
) -> Result<Arc<VerifiedAsset>, InstallerError> {
    let app_id = rec.app_id.as_str();
    if rec.status != InstalledAppStatus::Active {
        return Err(InstallerError::AppQuarantined {
            app_id: app_id.to_string(),
            status: rec.status,
            reason: rec
                .quarantine_reason
                .clone()
                .unwrap_or_else(|| "app is not active".to_string()),
        });
    }

    let trimmed = rel_path.trim().trim_start_matches('/');
    let default_index = rec
        .manifest
        .entry
        .web_index
        .as_deref()
        .unwrap_or("ui/web/index.html");
    let candidate_raw = if trimmed.is_empty() {
        default_index.to_string()
    } else {
        trimmed.to_string()
    };
    let clean_rel = validate_safe_archive_rel_path(&candidate_raw).map_err(|reason| {
        InstallerError::InvalidAssetPath {
            rel_path: rel_path.to_string(),
            reason,
        }
    })?;

    let resolved_rel = if rec.file_hashes.contains_key(&clean_rel) {
        clean_rel
    } else if let Some(web_dir) = &rec.manifest.entry.web_dir {
        let prefixed = format!("{}/{}", web_dir.trim_end_matches('/'), clean_rel);
        let clean_prefixed = validate_safe_archive_rel_path(&prefixed).map_err(|reason| {
            InstallerError::InvalidAssetPath {
                rel_path: rel_path.to_string(),
                reason,
            }
        })?;
        if rec.file_hashes.contains_key(&clean_prefixed) {
            clean_prefixed
        } else {
            return Err(InstallerError::AssetNotFound {
                app_id: app_id.to_string(),
                rel_path: rel_path.to_string(),
            });
        }
    } else {
        return Err(InstallerError::AssetNotFound {
            app_id: app_id.to_string(),
            rel_path: rel_path.to_string(),
        });
    };

    let expected_sha = rec
        .file_hashes
        .get(&resolved_rel)
        .ok_or_else(|| InstallerError::AssetNotFound {
            app_id: app_id.to_string(),
            rel_path: resolved_rel.clone(),
        })?;

    let slot_name = rec.active_slot.dir_name();
    let file_path = apps_root.join(app_id).join(slot_name).join(&resolved_rel);
    let meta = fs::symlink_metadata(&file_path).map_err(|_| InstallerError::AssetNotFound {
        app_id: app_id.to_string(),
        rel_path: resolved_rel.clone(),
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(InstallerError::AssetIntegrityFailed {
            app_id: app_id.to_string(),
            rel_path: resolved_rel,
            reason: "asset path is not a regular file".to_string(),
        });
    }

    let cache_key: AssetCacheKey = (
        app_id.to_string(),
        slot_name.to_string(),
        resolved_rel.clone(),
    );
    let fingerprint = file_metadata_fingerprint(&meta);
    if let Some(fp) = fingerprint
        && let Some(cached) = cache.get(&cache_key, expected_sha, fp)
    {
        return Ok(cached);
    }

    let bytes = fs::read(&file_path)?;
    if !verify_bytes_sha256_ct(&bytes, expected_sha) {
        cache.remove(&cache_key);
        return Err(InstallerError::AssetIntegrityFailed {
            app_id: app_id.to_string(),
            rel_path: resolved_rel,
            reason: "on-disk SHA-256 does not match signed integrity manifest".to_string(),
        });
    }

    let asset = Arc::new(VerifiedAsset {
        app_id: app_id.to_string(),
        mime_type: infer_mime_type(&resolved_rel).to_string(),
        csp_header: cache.get_or_build_csp(rec),
        rel_path: resolved_rel,
        bytes,
        sha256: expected_sha.clone(),
    });
    if let Some(fp) = fingerprint {
        cache.insert(cache_key, expected_sha.clone(), fp, Arc::clone(&asset));
    }
    Ok(asset)
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AppRegistryFile {
    pub schema_version: u32,
    pub apps: BTreeMap<String, InstalledAppRecord>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct AppRegistryState {
    pub schema_version: u32,
    pub apps: BTreeMap<String, Arc<InstalledAppRecord>>,
}

pub(super) fn load_registry_state(reg_path: &Path) -> Result<AppRegistryState, InstallerError> {
    let file_registry = if reg_path.is_file() {
        let raw = fs::read(reg_path)?;
        serde_json::from_slice::<AppRegistryFile>(&raw)?
    } else {
        AppRegistryFile {
            schema_version: 1,
            apps: BTreeMap::new(),
        }
    };
    Ok(AppRegistryState {
        schema_version: file_registry.schema_version,
        apps: file_registry
            .apps
            .into_iter()
            .map(|(k, v)| (k, Arc::new(v)))
            .collect(),
    })
}

pub(super) fn serialize_registry_compact(reg: &AppRegistryState) -> Result<Vec<u8>, InstallerError> {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct AppRegistryFileRef<'a> {
        schema_version: u32,
        apps: BTreeMap<&'a str, &'a InstalledAppRecord>,
    }
    let snapshot = AppRegistryFileRef {
        schema_version: reg.schema_version,
        apps: reg.apps.iter().map(|(k, v)| (k.as_str(), v.as_ref())).collect(),
    };
    Ok(serde_json::to_vec(&snapshot)?)
}

