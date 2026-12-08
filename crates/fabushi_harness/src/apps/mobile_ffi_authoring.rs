//! Pure-Rust mobile MiniApp authoring, isolated preview, offline tree diff, SemVer auto-bump,
//! on-device Stage-1 preflight, and Ed25519 developer signing key helpers for
//! [`super::FabushiMobileAppCore`].
//!
//! Zero `git` binary dependency and zero JIT execution (Apple App Store Guideline 3.3.2 compliant).

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64_STD;
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

use super::MobileCoreError;
use crate::apps::installer::{FabushiAppInstaller, InstallOptions};
use crate::apps::manifest::{
    AppDistributionKind, AppPlatform, AppStoreListingSpec, AppTrustTier, FABUSHI_APP_URI_SCHEME,
    FABUSHI_HOST_API_VERSION, FabushiAppManifestV1, validate_manifest,
};
use crate::apps::package::{
    FappPackageBuilder, FappVerificationPolicy, INTEGRITY_PATH, MANIFEST_PATH, MAX_FAPP_FILES,
    MAX_FAPP_SINGLE_FILE_BYTES, MAX_FAPP_UNCOMPRESSED_BYTES, SIGNATURE_PATH,
    generate_ed25519_keypair, inspect_and_verify_fapp, signing_key_from_hex,
};
use crate::apps::preflight::{PreflightError, run_preflight_fapp};
use crate::apps::repo::{
    MiniAppRevisionTree, RepoError, SemVerBumpKind, bump_semver, compute_tree_diff,
};
use crate::apps::repo_vault::{DEVELOPER_KEY_VAULT_SCHEMA_VERSION, DeveloperSigningKeyVaultRecord};
use crate::apps::reviewer::key_id_for_verifying_key;

/// Namespace prefix distinguishing isolated mobile preview installs from production installs.
pub(super) const PREVIEW_APP_ID_PREFIX: &str = "preview.";

/// Hard upper bound on an incoming `files_json` payload to prevent unbounded memory allocation.
const MAX_MOBILE_TREE_JSON_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct MobileTreeFileInput {
    #[serde(default, alias = "textContent")]
    text: Option<String>,
    #[serde(default, alias = "base64Content")]
    base64: Option<String>,
}

pub(super) fn map_repo_error(err: RepoError) -> MobileCoreError {
    match err {
        RepoError::InvalidSemVer(_)
        | RepoError::InvalidBumpKind(_)
        | RepoError::VersionRegression { .. }
        | RepoError::InvalidPath { .. }
        | RepoError::MissingManifest
        | RepoError::InvalidManifest(_)
        | RepoError::Manifest(_) => MobileCoreError::InvalidArgument(err.to_string()),
        RepoError::Package(p) => MobileCoreError::IntegrityFailed(p.to_string()),
        other => MobileCoreError::RuntimeError(other.to_string()),
    }
}

/// Parses a JSON object `{ path: { text?: string, base64?: string } }` into a validated
/// [`MiniAppRevisionTree`].
pub(super) fn parse_files_json_to_tree(
    files_json: &str,
) -> Result<MiniAppRevisionTree, MobileCoreError> {
    if files_json.len() > MAX_MOBILE_TREE_JSON_BYTES {
        return Err(MobileCoreError::InvalidArgument(format!(
            "files_json exceeds maximum allowed size ({} bytes)",
            MAX_MOBILE_TREE_JSON_BYTES
        )));
    }
    let raw_map: BTreeMap<String, MobileTreeFileInput> = serde_json::from_str(files_json)
        .map_err(|e| MobileCoreError::InvalidArgument(format!("invalid files_json: {e}")))?;
    if raw_map.len() > MAX_FAPP_FILES {
        return Err(MobileCoreError::InvalidArgument(format!(
            "files_json contains {} entries (max {})",
            raw_map.len(),
            MAX_FAPP_FILES
        )));
    }

    let mut files = BTreeMap::new();
    let mut total_bytes = 0usize;
    for (path, entry) in raw_map {
        let bytes = match (entry.text, entry.base64) {
            (Some(_), Some(_)) => {
                return Err(MobileCoreError::InvalidArgument(format!(
                    "file `{path}` cannot specify both `text` and `base64`"
                )));
            }
            (None, None) => {
                return Err(MobileCoreError::InvalidArgument(format!(
                    "file `{path}` must specify either `text` or `base64`"
                )));
            }
            (Some(text), None) => text.into_bytes(),
            (None, Some(b64)) => {
                let trimmed = b64.trim();
                let est_decoded = (trimmed.len() / 4).saturating_mul(3);
                if est_decoded > MAX_FAPP_SINGLE_FILE_BYTES.saturating_add(4) {
                    return Err(MobileCoreError::InvalidArgument(format!(
                        "file `{path}` exceeds maximum single-file size ({MAX_FAPP_SINGLE_FILE_BYTES} bytes)"
                    )));
                }
                B64_STD.decode(trimmed).map_err(|e| {
                    MobileCoreError::InvalidArgument(format!("invalid base64 for `{path}`: {e}"))
                })?
            }
        };
        if bytes.len() > MAX_FAPP_SINGLE_FILE_BYTES {
            return Err(MobileCoreError::InvalidArgument(format!(
                "file `{path}` exceeds maximum single-file size ({MAX_FAPP_SINGLE_FILE_BYTES} bytes)"
            )));
        }
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > MAX_FAPP_UNCOMPRESSED_BYTES {
            return Err(MobileCoreError::InvalidArgument(format!(
                "total uncompressed tree exceeds limit ({MAX_FAPP_UNCOMPRESSED_BYTES} bytes)"
            )));
        }
        files.insert(path, bytes);
    }

    MiniAppRevisionTree::new(files).map_err(map_repo_error)
}

/// Installs a `localDev` draft `.fapp` into the isolated preview installer namespace without
/// mutating production installs or production storage.
pub(super) fn install_preview_package_impl(
    preview_installer: &FabushiAppInstaller,
    base_policy: &FappVerificationPolicy,
    platform: AppPlatform,
    fapp_bytes: Vec<u8>,
) -> Result<String, MobileCoreError> {
    let mut preview_policy = base_policy.clone();
    preview_policy.allow_unsigned_local_dev = true;
    preview_policy.allow_self_signed_community = false;

    let verified = inspect_and_verify_fapp(&fapp_bytes, &preview_policy)
        .map_err(|e| MobileCoreError::IntegrityFailed(e.to_string()))?;
    if verified.manifest.trust_tier != AppTrustTier::LocalDev {
        return Err(MobileCoreError::InvalidArgument(format!(
            "install_preview_package only accepts `localDev` draft packages (found `{}`)",
            verified.manifest.trust_tier.as_str()
        )));
    }

    let options = InstallOptions {
        approved_permission_diff: true,
        granted_capabilities: None,
        platform,
        host_api_version: FABUSHI_HOST_API_VERSION.to_string(),
        pin_nav_rail: false,
    };
    let outcome = preview_installer.install_from_bytes(&fapp_bytes, &preview_policy, &options)?;
    let rec = &outcome.record;
    let preview_app_id = format!("{PREVIEW_APP_ID_PREFIX}{}", rec.app_id);

    let schema_path = rec
        .manifest
        .entry
        .ui_schema
        .as_deref()
        .unwrap_or("ui/schema.json");
    let has_declarative_ui = rec.file_hashes.contains_key(schema_path);

    let web_entry = rec
        .manifest
        .entry
        .web_index
        .as_deref()
        .filter(|p| rec.file_hashes.contains_key(*p))
        .or_else(|| {
            rec.file_hashes
                .contains_key("ui/web/index.html")
                .then_some("ui/web/index.html")
        });
    let has_web_ui = web_entry.is_some();
    let preview_launch_url = match web_entry {
        Some(path) => format!(
            "{FABUSHI_APP_URI_SCHEME}://{preview_app_id}/{}",
            path.trim_start_matches('/')
        ),
        None => format!("{FABUSHI_APP_URI_SCHEME}://{preview_app_id}/"),
    };

    serde_json::to_string(&json!({
        "appId": preview_app_id,
        "sourceAppId": rec.app_id,
        "slug": rec.slug,
        "version": rec.version,
        "previewLaunchUrl": preview_launch_url,
        "hasDeclarativeUi": has_declarative_ui,
        "hasWebUi": has_web_ui,
    }))
    .map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
}

/// Pure-Rust deterministic `.fapp` packer + optional Ed25519 signer from JSON file tree.
pub(super) fn build_and_sign_fapp_from_tree_impl(
    files_json: String,
    signing_key_hex: Option<String>,
    for_store: bool,
) -> Result<Vec<u8>, MobileCoreError> {
    let tree = parse_files_json_to_tree(&files_json)?;
    let key_hex_clean = signing_key_hex.and_then(|raw| {
        let trimmed = raw.trim().to_string();
        (!trimmed.is_empty()).then(|| Zeroizing::new(trimmed))
    });

    if for_store {
        let Some(secret_hex) = key_hex_clean else {
            return Err(MobileCoreError::InvalidArgument(
                "for_store=true requires a valid Ed25519 signing_key_hex".to_string(),
            ));
        };
        let sk = signing_key_from_hex(&secret_hex)
            .map_err(|e| MobileCoreError::InvalidArgument(e.to_string()))?;
        let (fapp_bytes, _) = tree
            .pack_signed_store_fapp(&sk, None)
            .map_err(map_repo_error)?;
        return Ok(fapp_bytes);
    }

    if let Some(secret_hex) = key_hex_clean {
        let sk = signing_key_from_hex(&secret_hex)
            .map_err(|e| MobileCoreError::InvalidArgument(e.to_string()))?;
        let mut manifest = tree.manifest().map_err(map_repo_error)?;
        manifest.trust_tier = AppTrustTier::LocalDev;
        manifest.distribution_kind = AppDistributionKind::FappBundle;
        let key_id = key_id_for_verifying_key(&sk.verifying_key());
        manifest.author.public_key_id = Some(key_id.clone());
        validate_manifest(&manifest)
            .map_err(|e| MobileCoreError::InvalidArgument(e.to_string()))?;

        let mut builder = FappPackageBuilder::new(manifest)
            .map_err(|e| MobileCoreError::IntegrityFailed(e.to_string()))?;
        for (path, bytes) in &tree.files {
            if matches!(
                path.as_str(),
                MANIFEST_PATH | INTEGRITY_PATH | SIGNATURE_PATH
            ) {
                continue;
            }
            builder
                .add_file(path, bytes.clone())
                .map_err(|e| MobileCoreError::IntegrityFailed(e.to_string()))?;
        }
        return builder
            .build_signed(&sk, key_id)
            .map_err(|e| MobileCoreError::IntegrityFailed(e.to_string()));
    }

    let (fapp_bytes, _) = tree.pack_preview_fapp().map_err(map_repo_error)?;
    Ok(fapp_bytes)
}

/// Computes an offline [`crate::apps::repo::MiniAppUpgradeDiffReport`] JSON from two file trees.
pub(super) fn compute_tree_diff_json_impl(
    old_files_json: String,
    new_files_json: String,
) -> Result<String, MobileCoreError> {
    let old_tree = parse_files_json_to_tree(&old_files_json)?;
    let new_tree = parse_files_json_to_tree(&new_files_json)?;
    let report = compute_tree_diff(&old_tree, &new_tree);
    serde_json::to_string(&report).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
}

/// Bumps SemVer (`patch` | `minor` | `major`) on `manifest_json`, updates `listing.releaseNotes`,
/// validates the resulting manifest, and returns JSON `{ previousVersion, newVersion, releaseNotes,
/// manifestJson, manifest }`.
pub(super) fn bump_manifest_version_json_impl(
    manifest_json: String,
    bump_kind: String,
    release_notes: Option<String>,
) -> Result<String, MobileCoreError> {
    let kind = SemVerBumpKind::parse(&bump_kind).ok_or_else(|| {
        MobileCoreError::InvalidArgument(format!(
            "invalid bump_kind `{bump_kind}` (expected `patch`, `minor`, or `major`)"
        ))
    })?;
    let mut manifest: FabushiAppManifestV1 = serde_json::from_str(&manifest_json)
        .map_err(|e| MobileCoreError::InvalidArgument(format!("invalid manifest JSON: {e}")))?;
    let previous_version = manifest.version.clone();
    let new_version = bump_semver(&previous_version, kind).map_err(map_repo_error)?;
    let final_release_notes = release_notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("Release v{new_version} (updated from v{previous_version})."));

    manifest.version = new_version.clone();
    let listing = manifest
        .listing
        .get_or_insert_with(AppStoreListingSpec::default);
    listing.release_notes = Some(final_release_notes.clone());
    validate_manifest(&manifest).map_err(|e| MobileCoreError::InvalidArgument(e.to_string()))?;

    let manifest_pretty = serde_json::to_string_pretty(&manifest)
        .map_err(|e| MobileCoreError::RuntimeError(e.to_string()))?;
    serde_json::to_string(&json!({
        "previousVersion": previous_version,
        "newVersion": new_version,
        "releaseNotes": final_release_notes,
        "manifestJson": manifest_pretty,
        "manifest": manifest,
    }))
    .map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
}

/// Runs deterministic Stage-1 SAST & package preflight on device and returns JSON `PreflightReport`.
pub(super) fn run_preflight_fapp_json_impl(
    base_policy: &FappVerificationPolicy,
    fapp_bytes: Vec<u8>,
) -> Result<String, MobileCoreError> {
    let mut preflight_policy = base_policy.clone();
    preflight_policy.allow_unsigned_local_dev = true;
    preflight_policy.allow_self_signed_community = true;

    let analysis = run_preflight_fapp(&fapp_bytes, &preflight_policy).map_err(|err| match err {
        PreflightError::Package(p) => MobileCoreError::IntegrityFailed(p.to_string()),
        PreflightError::Serde(s) => MobileCoreError::RuntimeError(s.to_string()),
    })?;
    serde_json::to_string(&analysis.report).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
}

/// Generates a fresh Ed25519 developer signing key using OS CSPRNG (`getrandom`) formatted as a
/// canonical [`DeveloperSigningKeyVaultRecord`] JSON for immediate persistence in iOS Keychain /
/// Android Keystore and E2EE `UserVault`.
pub(super) fn generate_developer_signing_key_json_impl() -> Result<String, MobileCoreError> {
    let (sk, vk) =
        generate_ed25519_keypair().map_err(|e| MobileCoreError::RuntimeError(e.to_string()))?;
    let record = DeveloperSigningKeyVaultRecord {
        schema_version: DEVELOPER_KEY_VAULT_SCHEMA_VERSION,
        key_id: key_id_for_verifying_key(&vk),
        public_key_hex: hex::encode(vk.to_bytes()),
        signing_key_hex: hex::encode(sk.to_bytes()),
        created_at: Utc::now().to_rfc3339(),
    };
    serde_json::to_string(&record).map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
}

/// Derives `{ keyId, publicKeyHex }` deterministically from a 64-char hex Ed25519 signing seed
/// without echoing the private signing key back.
pub(super) fn derive_developer_public_key_json_impl(
    signing_key_hex: String,
) -> Result<String, MobileCoreError> {
    let secret = Zeroizing::new(signing_key_hex);
    let sk = signing_key_from_hex(&secret)
        .map_err(|e| MobileCoreError::InvalidArgument(e.to_string()))?;
    let vk = sk.verifying_key();
    serde_json::to_string(&json!({
        "keyId": key_id_for_verifying_key(&vk),
        "publicKeyHex": hex::encode(vk.to_bytes()),
    }))
    .map_err(|e| MobileCoreError::RuntimeError(e.to_string()))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::apps::mobile_ffi::FabushiMobileAppCore;

    fn sample_manifest_json(
        version: &str,
        trust_tier: &str,
        extra_caps: &[&str],
        allow_hosts: &[&str],
    ) -> String {
        sample_manifest_with_id("io.example.mobile-studio-demo", version, trust_tier, extra_caps, allow_hosts)
    }

    fn sample_manifest_with_id(
        app_id: &str,
        version: &str,
        trust_tier: &str,
        extra_caps: &[&str],
        allow_hosts: &[&str],
    ) -> String {
        let mut req_caps = vec!["storage.local", "ui.toast"];
        req_caps.extend_from_slice(extra_caps);
        json!({
            "schema": "fabushi.app/v1",
            "id": app_id,
            "slug": "mobile-studio-demo",
            "name": "Mobile Studio Demo",
            "version": version,
            "description": "Offline-capable mobile authored MiniApp demo",
            "category": "productivity",
            "author": { "name": "Fabushi Mobile Dev" },
            "trustTier": trust_tier,
            "distributionKind": "fappBundle",
            "minHostApi": "1.0.0",
            "targetHostApi": "1.0.0",
            "platforms": ["ios", "android", "desktop"],
            "capabilities": {
                "required": req_caps,
                "optional": []
            },
            "network": {
                "allowHosts": allow_hosts,
                "allowLocalhost": false
            },
            "entry": {
                "uiSchema": "ui/schema.json",
                "webDir": "ui/web",
                "webIndex": "ui/web/index.html"
            },
            "listing": {
                "sourceTrack": "botCoCreated",
                "tagline": "Mobile studio demo app",
                "tags": ["studio", "demo"],
                "privacyDisclosure": "Stores notes locally inside the app sandbox."
            }
        })
        .to_string()
    }

    fn sample_ui_schema_json(title: &str) -> String {
        json!({
            "title": title,
            "subtitle": "Mobile L1 Declarative UI",
            "widgets": [
                { "id": "h1", "kind": "Header", "label": title }
            ]
        })
        .to_string()
    }

    fn sample_tree_json(manifest_json: &str, html_body: &str, title: &str) -> String {
        let icon_b64 = B64_STD.encode(b"\x89PNG\r\n\x1a\nFAKEPNG");
        json!({
            "manifest.json": { "text": manifest_json },
            "ui/web/index.html": { "text": format!("<!doctype html><html><body>{html_body}</body></html>") },
            "ui/schema.json": { "text": sample_ui_schema_json(title) },
            "assets/icon.png": { "base64": icon_b64 }
        })
        .to_string()
    }

    #[test]
    fn developer_signing_key_generate_derive_and_sign_store_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let core = FabushiMobileAppCore::new(
            tmp.path().join("sandbox").to_string_lossy().into_owned(),
            "ios".to_string(),
        )
        .unwrap();

        let key_json = core.generate_developer_signing_key_json().unwrap();
        let key_val: Value = serde_json::from_str(&key_json).unwrap();
        assert_eq!(key_val["schemaVersion"], 1);
        let key_id = key_val["keyId"].as_str().unwrap();
        let pub_hex = key_val["publicKeyHex"].as_str().unwrap();
        let sec_hex = key_val["signingKeyHex"].as_str().unwrap();
        assert!(key_id.starts_with("dev-ed25519-"));
        assert_eq!(pub_hex.len(), 64);
        assert_eq!(sec_hex.len(), 64);
        assert!(!key_val["createdAt"].as_str().unwrap().is_empty());

        let derived_json = core
            .derive_developer_public_key_json(sec_hex.to_string())
            .unwrap();
        let derived_val: Value = serde_json::from_str(&derived_json).unwrap();
        assert_eq!(derived_val["keyId"], key_id);
        assert_eq!(derived_val["publicKeyHex"], pub_hex);
        assert!(derived_val.get("signingKeyHex").is_none());

        assert!(matches!(
            core.derive_developer_public_key_json("not-hex".to_string()),
            Err(MobileCoreError::InvalidArgument(_))
        ));

        let tree_json = sample_tree_json(
            &sample_manifest_json("1.0.0", "localDev", &[], &[]),
            "<h1>Store v1</h1>",
            "Store v1",
        );

        // Fail-closed: store packaging without signing key must be rejected.
        assert!(matches!(
            core.build_and_sign_fapp_from_tree(tree_json.clone(), None, true),
            Err(MobileCoreError::InvalidArgument(_))
        ));

        // Sign for Store with generated developer key, pin public key, and install cleanly.
        let store_fapp = core
            .build_and_sign_fapp_from_tree(tree_json, Some(sec_hex.to_string()), true)
            .unwrap();
        core.add_trusted_public_key(key_id.to_string(), pub_hex.to_string())
            .unwrap();
        let inspect: Value =
            serde_json::from_str(&core.inspect_package(store_fapp.clone()).unwrap()).unwrap();
        assert_eq!(inspect["manifest"]["trustTier"], "community");
        assert_eq!(inspect["verifiedKeyId"], key_id);

        let installed: Value =
            serde_json::from_str(&core.install_package(store_fapp, false).unwrap()).unwrap();
        assert_eq!(installed["record"]["version"], "1.0.0");
    }

    #[test]
    fn isolated_preview_never_overwrites_production_install_or_storage() {
        let tmp = TempDir::new().unwrap();
        let core = FabushiMobileAppCore::new(
            tmp.path().join("sandbox").to_string_lossy().into_owned(),
            "android".to_string(),
        )
        .unwrap();

        // 1. Install signed production v1.0.0
        let key: Value =
            serde_json::from_str(&core.generate_developer_signing_key_json().unwrap()).unwrap();
        let key_id = key["keyId"].as_str().unwrap().to_string();
        let pub_hex = key["publicKeyHex"].as_str().unwrap().to_string();
        let sec_hex = key["signingKeyHex"].as_str().unwrap().to_string();
        core.add_trusted_public_key(key_id, pub_hex).unwrap();

        let prod_tree = sample_tree_json(
            &sample_manifest_json("1.0.0", "community", &[], &[]),
            "<h1>PROD-V1</h1>",
            "Prod Title",
        );
        let prod_fapp = core
            .build_and_sign_fapp_from_tree(prod_tree, Some(sec_hex), true)
            .unwrap();
        core.install_package(prod_fapp.clone(), false).unwrap();

        // Production storage write
        let prod_set_req = json!({
            "protocol": "fabushi.host.v1",
            "id": "rpc-prod-set",
            "appId": "io.example.mobile-studio-demo",
            "method": "storage.local.set",
            "params": { "items": { "mode": "production" } }
        })
        .to_string();
        let prod_set_resp: Value = serde_json::from_str(
            &core
                .dispatch_bridge_rpc("io.example.mobile-studio-demo".into(), prod_set_req)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(prod_set_resp["ok"], true);

        // 2. Reject non-localDev package in install_preview_package (fail-closed)
        assert!(matches!(
            core.install_preview_package(prod_fapp),
            Err(MobileCoreError::InvalidArgument(_))
        ));

        // 3. Build unsigned localDev v1.1.0 draft & install into isolated preview namespace
        let draft_tree = sample_tree_json(
            &sample_manifest_json("1.1.0", "localDev", &[], &[]),
            "<h1>PREVIEW-V1.1</h1>",
            "Preview Title",
        );
        let preview_fapp = core
            .build_and_sign_fapp_from_tree(draft_tree, None, false)
            .unwrap();
        let preview_raw = core.install_preview_package(preview_fapp).unwrap();
        let preview: Value = serde_json::from_str(&preview_raw).unwrap();
        assert_eq!(preview["appId"], "preview.io.example.mobile-studio-demo");
        assert_eq!(preview["sourceAppId"], "io.example.mobile-studio-demo");
        assert_eq!(preview["slug"], "mobile-studio-demo");
        assert_eq!(preview["version"], "1.1.0");
        assert_eq!(
            preview["previewLaunchUrl"],
            "fabushi-app://preview.io.example.mobile-studio-demo/ui/web/index.html"
        );
        assert_eq!(preview["hasDeclarativeUi"], true);
        assert_eq!(preview["hasWebUi"], true);

        // 4. Verify production list, assets, declarative UI, and storage remain untouched
        let prod_list: Value = serde_json::from_str(&core.list_installed_apps().unwrap()).unwrap();
        assert_eq!(prod_list.as_array().unwrap().len(), 1);
        assert_eq!(prod_list[0]["version"], "1.0.0");

        let prod_html = core
            .resolve_asset(
                "io.example.mobile-studio-demo".into(),
                "ui/web/index.html".into(),
            )
            .unwrap();
        let prev_html = core
            .resolve_asset(
                "preview.io.example.mobile-studio-demo".into(),
                "ui/web/index.html".into(),
            )
            .unwrap();
        assert!(String::from_utf8_lossy(&prod_html.bytes).contains("PROD-V1"));
        assert!(String::from_utf8_lossy(&prev_html.bytes).contains("PREVIEW-V1.1"));

        let prev_ui: Value = serde_json::from_str(
            &core
                .get_declarative_ui("preview.io.example.mobile-studio-demo".into())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(prev_ui["appId"], "preview.io.example.mobile-studio-demo");
        assert_eq!(prev_ui["schema"]["title"], "Preview Title");

        // Preview storage write must NOT overwrite production storage
        let prev_set_req = json!({
            "protocol": "fabushi.host.v1",
            "id": "rpc-prev-set",
            "appId": "preview.io.example.mobile-studio-demo",
            "method": "storage.local.set",
            "params": { "items": { "mode": "preview-draft" } }
        })
        .to_string();
        let prev_set_resp: Value = serde_json::from_str(
            &core
                .dispatch_bridge_rpc(
                    "preview.io.example.mobile-studio-demo".into(),
                    prev_set_req,
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(prev_set_resp["ok"], true);

        let prod_get_req = json!({
            "protocol": "fabushi.host.v1",
            "id": "rpc-prod-get",
            "appId": "io.example.mobile-studio-demo",
            "method": "storage.local.get",
            "params": { "keys": ["mode"] }
        })
        .to_string();
        let prod_get_resp: Value = serde_json::from_str(
            &core
                .dispatch_bridge_rpc("io.example.mobile-studio-demo".into(), prod_get_req)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(prod_get_resp["result"]["items"]["mode"], "production");

        // Uninstalling preview removes only preview, preserving production
        assert!(
            core.uninstall_app("preview.io.example.mobile-studio-demo".into(), true)
                .unwrap()
        );
        assert!(
            core.resolve_asset(
                "preview.io.example.mobile-studio-demo".into(),
                "ui/web/index.html".into(),
            )
            .is_err()
        );
        assert!(
            core.resolve_asset(
                "io.example.mobile-studio-demo".into(),
                "ui/web/index.html".into(),
            )
            .is_ok()
        );
    }

    #[test]
    fn offline_tree_diff_semver_bump_and_on_device_preflight_work_end_to_end() {
        let tmp = TempDir::new().unwrap();
        let core = FabushiMobileAppCore::new(
            tmp.path().join("sandbox").to_string_lossy().into_owned(),
            "ios".to_string(),
        )
        .unwrap();

        let m_v1 = sample_manifest_json("1.2.3", "localDev", &[], &[]);
        let bumped_minor: Value = serde_json::from_str(
            &core
                .bump_manifest_version_json(
                    m_v1.clone(),
                    "minor".to_string(),
                    Some("Added dark mode & offline diffing".to_string()),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(bumped_minor["previousVersion"], "1.2.3");
        assert_eq!(bumped_minor["newVersion"], "1.3.0");
        assert_eq!(
            bumped_minor["releaseNotes"],
            "Added dark mode & offline diffing"
        );
        assert_eq!(bumped_minor["manifest"]["version"], "1.3.0");
        assert_eq!(
            bumped_minor["manifest"]["listing"]["releaseNotes"],
            "Added dark mode & offline diffing"
        );

        let bumped_patch: Value = serde_json::from_str(
            &core
                .bump_manifest_version_json(
                    bumped_minor["manifestJson"].as_str().unwrap().to_string(),
                    "patch".to_string(),
                    None,
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(bumped_patch["newVersion"], "1.3.1");

        let bumped_major: Value = serde_json::from_str(
            &core
                .bump_manifest_version_json(m_v1.clone(), "major".to_string(), None)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(bumped_major["newVersion"], "2.0.0");
        assert!(matches!(
            core.bump_manifest_version_json(m_v1.clone(), "invalid".to_string(), None),
            Err(MobileCoreError::InvalidArgument(_))
        ));

        // Offline tree diff including permission escalation
        let m_v2 = sample_manifest_json("1.3.0", "localDev", &["net.fetch"], &["api.fabushi.app"]);
        let old_tree = sample_tree_json(&m_v1, "<h1>Old</h1>", "Old");
        let new_tree = sample_tree_json(&m_v2, "<h1>New</h1><p>Updated</p>", "New");
        let diff_val: Value =
            serde_json::from_str(&core.compute_tree_diff_json(old_tree, new_tree.clone()).unwrap())
                .unwrap();
        assert!(!diff_val["files"].as_array().unwrap().is_empty());
        assert_eq!(diff_val["permissionDiff"]["requiresUserApproval"], true);
        assert_eq!(
            diff_val["permissionDiff"]["addedRequired"],
            json!(["net.fetch"])
        );
        assert_eq!(
            diff_val["permissionDiff"]["addedHosts"],
            json!(["api.fabushi.app"])
        );
        assert!(!diff_val["suggestedReleaseNotes"].as_str().unwrap().is_empty());

        // On-device Stage-1 preflight on clean draft .fapp passes
        let fapp_bytes = core
            .build_and_sign_fapp_from_tree(new_tree, None, false)
            .unwrap();
        let preflight: Value =
            serde_json::from_str(&core.run_preflight_fapp_json(fapp_bytes).unwrap()).unwrap();
        assert_eq!(preflight["passed"], true);
        assert!(preflight["blockers"].as_array().unwrap().is_empty());
        assert!(!preflight["reportHash"].as_str().unwrap().is_empty());
        assert!(!preflight["contentSha256"].as_str().unwrap().is_empty());

        // Reserved official namespace in non-official draft is flagged as Stage-1 blocker
        let reserved_tree = sample_tree_json(
            &sample_manifest_with_id("com.fabushi.spoofed", "1.0.0", "localDev", &[], &[]),
            "<h1>Spoofed</h1>",
            "Spoofed",
        );
        let reserved_fapp = core
            .build_and_sign_fapp_from_tree(reserved_tree, None, false)
            .unwrap();
        let blocked_preflight: Value =
            serde_json::from_str(&core.run_preflight_fapp_json(reserved_fapp).unwrap()).unwrap();
        assert_eq!(blocked_preflight["passed"], false);
        assert!(
            blocked_preflight["blockers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["code"] == "manifest.reserved_namespace")
        );

        // Traversal and ambiguous input rejected cleanly
        let bad_traversal = json!({
            "../escape.txt": { "text": "nope" }
        })
        .to_string();
        assert!(matches!(
            core.build_and_sign_fapp_from_tree(bad_traversal, None, false),
            Err(MobileCoreError::InvalidArgument(_))
        ));
        let ambiguous = json!({
            "manifest.json": { "text": "{}", "base64": "e30=" }
        })
        .to_string();
        assert!(matches!(
            core.build_and_sign_fapp_from_tree(ambiguous, None, false),
            Err(MobileCoreError::InvalidArgument(_))
        ));
    }
}
