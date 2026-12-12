//! Transactional A/B slot `.fapp` installer rooted at `~/.fabushi/apps/<app_id>/`,
//! enforcing the Permission Diff Gate, atomic slot swaps, instant rollback,
//! crash Circuit Breaker quarantine, and constant-time verified offline asset serving.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use super::installer_assets::{
    VerifiedAssetCache, extract_verified_files, resolve_verified_asset_from_disk,
    run_staging_smoke_check, verify_slot_on_disk,
};
pub use super::installer_assets::{
    build_strict_csp, build_strict_csp_with_extra_connect_origins, infer_mime_type,
    normalize_csp_connect_origin,
};
use super::manifest::{
    AppPlatform, AppTrustTier, FABUSHI_HOST_API_VERSION, FabushiAppManifestV1, ManifestError,
    PermissionDiffReport, compute_permission_diff, default_host_capabilities,
    negotiate_capabilities,
};
use super::package::{
    FappVerificationPolicy, PackageError, PackageSecurityReport, inspect_and_verify_fapp,
    sha256_hex,
};
use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;

/// Circuit Breaker defaults: 3 crashes within 5 minutes trigger automatic Quarantine.
pub const CIRCUIT_BREAKER_THRESHOLD: usize = 3;
pub const CIRCUIT_BREAKER_WINDOW_MS: i64 = 5 * 60 * 1000;

const REGISTRY_FILE_NAME: &str = "registry.json";
const ACTIVE_POINTER_FILE_NAME: &str = "active.json";

/// Errors returned by [`FabushiAppInstaller`].
#[derive(Debug, Error)]
pub enum InstallerError {
    #[error("package verification failed: {0}")]
    Package(#[from] PackageError),
    #[error("manifest error: {0}")]
    Manifest(#[from] ManifestError),
    #[error("upgrade blocked by Permission Diff Gate for `{}`: added_required={:?}, added_optional={:?}, added_hosts={:?}", diff.app_id, diff.added_required, diff.added_optional, diff.added_hosts)]
    PermissionDiffApprovalRequired { diff: PermissionDiffReport },
    #[error("installed app `{app_id}` not found")]
    AppNotFound { app_id: String },
    #[error("app `{app_id}` is quarantined or disabled ({status:?}): {reason}")]
    AppQuarantined {
        app_id: String,
        status: InstalledAppStatus,
        reason: String,
    },
    #[error("app `{app_id}` has no previous A/B slot available for rollback")]
    NoRollbackSlot { app_id: String },
    #[error("post-staging smoke check failed for `{app_id}`: {reason}")]
    SmokeCheckFailed { app_id: String, reason: String },
    #[error("offline asset `{rel_path}` not found for app `{app_id}`")]
    AssetNotFound { app_id: String, rel_path: String },
    #[error("offline asset `{rel_path}` for `{app_id}` failed SHA-256 integrity check: {reason}")]
    AssetIntegrityFailed {
        app_id: String,
        rel_path: String,
        reason: String,
    },
    #[error("invalid app asset path `{rel_path}`: {reason}")]
    InvalidAssetPath { rel_path: String, reason: String },
    #[error("registry serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Active/inactive A/B slot identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppSlot {
    SlotA,
    SlotB,
}

impl AppSlot {
    pub fn other(self) -> Self {
        match self {
            Self::SlotA => Self::SlotB,
            Self::SlotB => Self::SlotA,
        }
    }

    pub fn dir_name(self) -> &'static str {
        match self {
            Self::SlotA => "slot_a",
            Self::SlotB => "slot_b",
        }
    }
}

/// Lifecycle and safety status of an installed `.fapp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InstalledAppStatus {
    Active,
    Disabled,
    Quarantined,
    SafeDisabled,
}

/// Atomically swapped pointer persisted at `<apps_root>/<app_id>/active.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveSlotPointer {
    pub slot: AppSlot,
    pub version: String,
    pub package_sha256: String,
    pub activated_at_ms: i64,
}

/// Persistent registry entry for one installed `.fapp`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledAppRecord {
    pub app_id: String,
    pub slug: String,
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    pub active_slot: AppSlot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_slot: Option<AppSlot>,
    pub package_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_package_sha256: Option<String>,
    #[serde(default)]
    pub integrity_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_integrity_sha256: Option<String>,
    pub trust_tier: AppTrustTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_key_id: Option<String>,
    pub manifest: FabushiAppManifestV1,
    #[serde(default)]
    pub file_hashes: BTreeMap<String, String>,
    #[serde(default)]
    pub granted_capabilities: Vec<String>,
    pub status: InstalledAppStatus,
    #[serde(default)]
    pub crash_timestamps_ms: Vec<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine_reason: Option<String>,
    pub installed_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub pinned_nav_rail: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppRegistryFile {
    schema_version: u32,
    apps: BTreeMap<String, InstalledAppRecord>,
}

#[derive(Debug, Default)]
struct AppRegistryState {
    schema_version: u32,
    apps: BTreeMap<String, Arc<InstalledAppRecord>>,
}

/// Options supplied when installing or upgrading a `.fapp` package.
#[derive(Debug, Clone)]
pub struct InstallOptions {
    /// Must be `true` when upgrading with new capabilities, network hosts, or a trust downgrade.
    pub approved_permission_diff: bool,
    /// Optional explicit user capability grant set (defaults to all required + host-supported optional).
    pub granted_capabilities: Option<BTreeSet<String>>,
    /// Host platform performing the installation.
    pub platform: AppPlatform,
    /// Host API SemVer performing the installation.
    pub host_api_version: String,
    /// Whether to pin the app's NavRail contribution upon installation.
    pub pin_nav_rail: bool,
}

impl Default for InstallOptions {
    fn default() -> Self {
        Self {
            approved_permission_diff: false,
            granted_capabilities: None,
            platform: AppPlatform::Desktop,
            host_api_version: FABUSHI_HOST_API_VERSION.to_string(),
            pin_nav_rail: false,
        }
    }
}

/// Pre-install inspection report returned by [`FabushiAppInstaller::inspect_package`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageInspectionReport {
    pub manifest: FabushiAppManifestV1,
    pub package_sha256: String,
    pub file_count: usize,
    pub verified_key_id: Option<String>,
    pub already_installed_version: Option<String>,
    pub permission_diff: Option<PermissionDiffReport>,
    pub security_scan: PackageSecurityReport,
}

/// Result returned after a successful transactional A/B install or upgrade.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallOutcome {
    pub record: InstalledAppRecord,
    pub permission_diff: Option<PermissionDiffReport>,
    pub replaced_previous_version: Option<String>,
}

/// Result returned after recording an app runtime crash against the Circuit Breaker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrashDecision {
    pub app_id: String,
    pub crash_count_in_window: usize,
    pub threshold: usize,
    pub quarantined: bool,
    pub status: InstalledAppStatus,
    pub can_rollback: bool,
    pub reason: String,
}

/// Verified offline asset payload served for `fabushi-app://<app_id>/<rel_path>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAsset {
    pub app_id: String,
    pub rel_path: String,
    pub bytes: Vec<u8>,
    pub mime_type: String,
    pub csp_header: String,
    pub sha256: String,
}

/// Transactional A/B slot installer and runtime registry rooted at `~/.fabushi/apps/`.
pub struct FabushiAppInstaller {
    apps_root: PathBuf,
    circuit_breaker_threshold: usize,
    circuit_breaker_window_ms: i64,
    registry: Mutex<AppRegistryState>,
    asset_cache: VerifiedAssetCache,
}

impl FabushiAppInstaller {
    /// Opens the canonical `~/.fabushi/apps/` installer using [`BrandConfigPaths`].
    pub fn open_default() -> Result<Self, InstallerError> {
        let paths = BrandConfigPaths::detect().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "could not resolve user home directory for ~/.fabushi/apps",
            )
        })?;
        Self::open(paths.primary_file_for_write("apps"))
    }

    /// Opens (or initializes) an installer anchored at `apps_root`.
    pub fn open(apps_root: impl Into<PathBuf>) -> Result<Self, InstallerError> {
        let apps_root = apps_root.into();
        fs::create_dir_all(&apps_root)?;
        let reg_path = apps_root.join(REGISTRY_FILE_NAME);
        let file_registry = if reg_path.is_file() {
            let raw = fs::read(&reg_path)?;
            serde_json::from_slice::<AppRegistryFile>(&raw)?
        } else {
            AppRegistryFile {
                schema_version: 1,
                apps: BTreeMap::new(),
            }
        };
        let registry = AppRegistryState {
            schema_version: file_registry.schema_version,
            apps: file_registry
                .apps
                .into_iter()
                .map(|(k, v)| (k, Arc::new(v)))
                .collect(),
        };
        Ok(Self {
            apps_root,
            circuit_breaker_threshold: CIRCUIT_BREAKER_THRESHOLD,
            circuit_breaker_window_ms: CIRCUIT_BREAKER_WINDOW_MS,
            registry: Mutex::new(registry),
            asset_cache: VerifiedAssetCache::default(),
        })
    }

    pub fn apps_root(&self) -> &Path {
        &self.apps_root
    }

    pub fn app_dir(&self, app_id: &str) -> PathBuf {
        self.apps_root.join(app_id)
    }

    pub fn app_data_dir(&self, app_id: &str) -> PathBuf {
        self.app_dir(app_id).join("data")
    }

    pub fn active_slot_dir(&self, app_id: &str) -> Result<PathBuf, InstallerError> {
        let reg = self.registry.lock();
        let rec = reg
            .apps
            .get(app_id)
            .ok_or_else(|| InstallerError::AppNotFound {
                app_id: app_id.to_string(),
            })?;
        Ok(self.app_dir(app_id).join(rec.active_slot.dir_name()))
    }

    /// Lists all installed app records sorted by `app_id`.
    pub fn list_installed(&self) -> Vec<InstalledAppRecord> {
        let reg = self.registry.lock();
        reg.apps.values().map(|r| (**r).clone()).collect()
    }

    /// Looks up a single installed app record as a shared `Arc` without deep cloning.
    pub fn get_installed_arc(&self, app_id: &str) -> Option<Arc<InstalledAppRecord>> {
        let reg = self.registry.lock();
        reg.apps.get(app_id).cloned()
    }

    /// Looks up a single installed app record.
    pub fn get_installed(&self, app_id: &str) -> Option<InstalledAppRecord> {
        self.get_installed_arc(app_id).map(|r| (*r).clone())
    }

    /// Verifies a `.fapp` archive in memory and computes any upgrade Permission Diff without mutating disk.
    pub fn inspect_package(
        &self,
        fapp_bytes: &[u8],
        policy: &FappVerificationPolicy,
    ) -> Result<PackageInspectionReport, InstallerError> {
        let verified = inspect_and_verify_fapp(fapp_bytes, policy)?;
        let reg = self.registry.lock();
        let existing = reg.apps.get(&verified.manifest.id);
        let permission_diff =
            existing.map(|prev| compute_permission_diff(&prev.manifest, &verified.manifest));
        Ok(PackageInspectionReport {
            manifest: verified.manifest,
            package_sha256: verified.package_sha256,
            file_count: verified.files.len(),
            verified_key_id: verified.verified_key_id,
            already_installed_version: existing.map(|e| e.version.clone()),
            permission_diff,
            security_scan: verified.security_scan,
        })
    }

    /// Inspects and normalizes ANY standard plugin archive (`.zip`, `.tar.gz`, `.tgz`, `.tar`, or
    /// legacy `.fapp`) — including Codex/Claude `plugin.json` + `skills/` + `mcp.json`, plain
    /// static web zips, and pure skill packs — computing upgrade Permission Diff without disk mutation.
    pub fn inspect_standard_archive(
        &self,
        raw_bytes: &[u8],
        file_name_hint: Option<&str>,
        policy: &FappVerificationPolicy,
    ) -> Result<
        (
            super::archive_normalize::NormalizedPluginPackage,
            super::archive_normalize::PluginArchivePreviewReport,
        ),
        InstallerError,
    > {
        let normalized = super::archive_normalize::normalize_plugin_archive_for_local_install(
            raw_bytes,
            file_name_hint,
            policy,
        )?;
        let reg = self.registry.lock();
        let existing = reg.apps.get(&normalized.verified.manifest.id);
        let permission_diff = existing
            .map(|prev| compute_permission_diff(&prev.manifest, &normalized.verified.manifest));
        let preview = normalized.to_preview_report(
            existing.map(|e| e.version.clone()),
            permission_diff,
        );
        Ok((normalized, preview))
    }

    /// Transactionally installs or upgrades ANY standard plugin archive (`.zip`, `.tar.gz`, `.tgz`,
    /// `.tar`, or legacy `.fapp`) into the inactive A/B slot and returns both install outcome and
    /// discovered skills/MCP/hooks metadata.
    pub fn install_standard_archive(
        &self,
        raw_bytes: &[u8],
        file_name_hint: Option<&str>,
        policy: &FappVerificationPolicy,
        options: &InstallOptions,
    ) -> Result<(InstallOutcome, super::archive_normalize::NormalizedPluginPackage), InstallerError> {
        let normalized = super::archive_normalize::normalize_plugin_archive_for_local_install(
            raw_bytes,
            file_name_hint,
            policy,
        )?;
        let mut install_policy = policy.clone();
        if normalized.verified.manifest.trust_tier == AppTrustTier::LocalDev {
            install_policy.allow_unsigned_local_dev = true;
        }
        install_policy.allow_self_signed_community = true;
        let outcome =
            self.install_from_bytes(&normalized.canonical_zip_bytes, &install_policy, options)?;
        Ok((outcome, normalized))
    }

    /// Transactionally installs or upgrades a verified package archive into the inactive A/B slot.
    pub fn install_from_bytes(
        &self,
        fapp_bytes: &[u8],
        policy: &FappVerificationPolicy,
        options: &InstallOptions,
    ) -> Result<InstallOutcome, InstallerError> {
        let verified = inspect_and_verify_fapp(fapp_bytes, policy)?;
        let mut reg = self.registry.lock();
        let existing = reg.apps.get(&verified.manifest.id).cloned();

        let permission_diff =
            existing
                .as_ref()
                .map(|prev| compute_permission_diff(&prev.manifest, &verified.manifest));
        if let Some(diff) = &permission_diff {
            if diff.requires_user_approval && !options.approved_permission_diff {
                return Err(InstallerError::PermissionDiffApprovalRequired { diff: diff.clone() });
            }
        }

        let host_caps = default_host_capabilities(options.platform);
        let user_caps = match &options.granted_capabilities {
            Some(explicit) => explicit.clone(),
            None => {
                let mut auto = BTreeSet::new();
                for c in &verified.manifest.capabilities.required {
                    auto.insert(c.clone());
                }
                for c in &verified.manifest.capabilities.optional {
                    if host_caps.contains(c) {
                        auto.insert(c.clone());
                    }
                }
                auto
            }
        };
        let negotiated = negotiate_capabilities(
            &verified.manifest,
            options.platform,
            &options.host_api_version,
            &host_caps,
            &user_caps,
        )?;

        let app_id = verified.manifest.id.clone();
        let app_dir = self.app_dir(&app_id);
        let tx_id = Uuid::new_v4().simple().to_string();
        let staging_dir = app_dir.join("staging").join(&tx_id);

        let stage_res = (|| -> Result<(AppSlot, ActiveSlotPointer), InstallerError> {
            fs::create_dir_all(&staging_dir)?;
            fs::create_dir_all(app_dir.join("data"))?;
            extract_verified_files(&verified, &staging_dir)?;
            run_staging_smoke_check(&verified, &staging_dir)?;

            let target_slot = existing
                .as_ref()
                .map(|prev| prev.active_slot.other())
                .unwrap_or(AppSlot::SlotA);
            let target_dir = app_dir.join(target_slot.dir_name());
            if target_dir.exists() {
                fs::remove_dir_all(&target_dir)?;
            }
            fs::rename(&staging_dir, &target_dir)?;

            let now_ms = Utc::now().timestamp_millis();
            let pointer = ActiveSlotPointer {
                slot: target_slot,
                version: verified.manifest.version.clone(),
                package_sha256: verified.package_sha256.clone(),
                activated_at_ms: now_ms,
            };
            let pointer_bytes = serde_json::to_vec_pretty(&pointer)?;
            write_file_atomic(&app_dir.join(ACTIVE_POINTER_FILE_NAME), &pointer_bytes, true)?;
            Ok((target_slot, pointer))
        })();

        if stage_res.is_err() {
            let _ = fs::remove_dir_all(&staging_dir);
        }
        let (target_slot, pointer) = stage_res?;

        let now_ms = pointer.activated_at_ms;
        let replaced_previous_version = existing.as_ref().map(|e| e.version.clone());
        let integrity_digest = sha256_hex(verified.integrity_sha256_raw.as_bytes());
        let record = InstalledAppRecord {
            app_id: app_id.clone(),
            slug: verified.manifest.slug.clone(),
            name: verified.manifest.name.clone(),
            version: verified.manifest.version.clone(),
            previous_version: existing.as_ref().map(|e| e.version.clone()),
            active_slot: target_slot,
            previous_slot: existing.as_ref().map(|e| e.active_slot),
            package_sha256: verified.package_sha256,
            previous_package_sha256: existing.as_ref().map(|e| e.package_sha256.clone()),
            integrity_sha256: integrity_digest,
            previous_integrity_sha256: existing
                .as_ref()
                .map(|e| e.integrity_sha256.clone())
                .filter(|s| !s.is_empty()),
            trust_tier: verified.manifest.trust_tier,
            verified_key_id: verified.verified_key_id,
            manifest: verified.manifest,
            file_hashes: verified.file_hashes,
            granted_capabilities: negotiated.granted.into_iter().collect(),
            status: InstalledAppStatus::Active,
            crash_timestamps_ms: Vec::new(),
            quarantine_reason: None,
            installed_at_ms: existing.as_ref().map_or(now_ms, |e| e.installed_at_ms),
            updated_at_ms: now_ms,
            pinned_nav_rail: options.pin_nav_rail
                || existing.as_ref().is_some_and(|e| e.pinned_nav_rail),
        };

        reg.apps.insert(app_id.clone(), Arc::new(record.clone()));
        self.persist_registry_locked(&reg)?;
        self.asset_cache.invalidate_app(&app_id);

        Ok(InstallOutcome {
            record,
            permission_diff,
            replaced_previous_version,
        })
    }

    /// Atomically rolls back an installed app to its previous verified A/B slot.
    pub fn rollback(&self, app_id: &str) -> Result<InstalledAppRecord, InstallerError> {
        let mut reg = self.registry.lock();
        let current = reg
            .apps
            .get(app_id)
            .cloned()
            .ok_or_else(|| InstallerError::AppNotFound {
                app_id: app_id.to_string(),
            })?;
        let Some(prev_slot) = current.previous_slot else {
            return Err(InstallerError::NoRollbackSlot {
                app_id: app_id.to_string(),
            });
        };

        let app_dir = self.app_dir(app_id);
        let prev_dir = app_dir.join(prev_slot.dir_name());
        if !prev_dir.is_dir() {
            return Err(InstallerError::NoRollbackSlot {
                app_id: app_id.to_string(),
            });
        }

        let (prev_manifest, prev_hashes) =
            verify_slot_on_disk(&prev_dir, app_id, current.previous_integrity_sha256.as_deref())?;
        let now_ms = Utc::now().timestamp_millis();
        let prev_pkg_sha = current
            .previous_package_sha256
            .clone()
            .unwrap_or_else(|| sha256_hex(prev_manifest.version.as_bytes()));
        let prev_integrity_sha = current
            .previous_integrity_sha256
            .clone()
            .unwrap_or_default();

        let pointer = ActiveSlotPointer {
            slot: prev_slot,
            version: prev_manifest.version.clone(),
            package_sha256: prev_pkg_sha.clone(),
            activated_at_ms: now_ms,
        };
        let pointer_bytes = serde_json::to_vec_pretty(&pointer)?;
        write_file_atomic(&app_dir.join(ACTIVE_POINTER_FILE_NAME), &pointer_bytes, true)?;

        let prev_declared: BTreeSet<&str> = prev_manifest
            .capabilities
            .required
            .iter()
            .chain(prev_manifest.capabilities.optional.iter())
            .map(String::as_str)
            .collect();
        let rolled_grants: Vec<String> = current
            .granted_capabilities
            .iter()
            .filter(|c| prev_declared.contains(c.as_str()))
            .cloned()
            .collect();

        let rolled = InstalledAppRecord {
            app_id: current.app_id.clone(),
            slug: prev_manifest.slug.clone(),
            name: prev_manifest.name.clone(),
            version: prev_manifest.version.clone(),
            previous_version: Some(current.version.clone()),
            active_slot: prev_slot,
            previous_slot: Some(current.active_slot),
            package_sha256: prev_pkg_sha,
            previous_package_sha256: Some(current.package_sha256.clone()),
            integrity_sha256: prev_integrity_sha,
            previous_integrity_sha256: (!current.integrity_sha256.is_empty())
                .then(|| current.integrity_sha256.clone()),
            trust_tier: prev_manifest.trust_tier,
            verified_key_id: current.verified_key_id.clone(),
            manifest: prev_manifest,
            file_hashes: prev_hashes,
            granted_capabilities: rolled_grants,
            status: InstalledAppStatus::Active,
            crash_timestamps_ms: Vec::new(),
            quarantine_reason: None,
            installed_at_ms: current.installed_at_ms,
            updated_at_ms: now_ms,
            pinned_nav_rail: current.pinned_nav_rail,
        };

        reg.apps.insert(app_id.to_string(), Arc::new(rolled.clone()));
        self.persist_registry_locked(&reg)?;
        self.asset_cache.invalidate_app(app_id);
        Ok(rolled)
    }

    /// Uninstalls an app, removing A/B slots and optionally purging its `data/` directory.
    pub fn uninstall(&self, app_id: &str, purge_data: bool) -> Result<bool, InstallerError> {
        let mut reg = self.registry.lock();
        if reg.apps.remove(app_id).is_none() {
            return Ok(false);
        }
        let app_dir = self.app_dir(app_id);
        if purge_data {
            if app_dir.exists() {
                fs::remove_dir_all(&app_dir)?;
            }
        } else {
            for sub in ["slot_a", "slot_b", "staging"] {
                let p = app_dir.join(sub);
                if p.exists() {
                    fs::remove_dir_all(&p)?;
                }
            }
            let active_ptr = app_dir.join(ACTIVE_POINTER_FILE_NAME);
            if active_ptr.exists() {
                fs::remove_file(&active_ptr)?;
            }
        }
        self.persist_registry_locked(&reg)?;
        self.asset_cache.invalidate_app(app_id);
        Ok(true)
    }

    /// Records a runtime crash and trips the Circuit Breaker into `Quarantined` after 3 crashes in window.
    pub fn record_crash(
        &self,
        app_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<CrashDecision, InstallerError> {
        let mut reg = self.registry.lock();
        let mut rec = (**reg
            .apps
            .get(app_id)
            .ok_or_else(|| InstallerError::AppNotFound {
                app_id: app_id.to_string(),
            })?)
        .clone();

        let window_start = now_ms.saturating_sub(self.circuit_breaker_window_ms);
        rec.crash_timestamps_ms.retain(|&ts| ts >= window_start);
        rec.crash_timestamps_ms.push(now_ms);
        let crash_count = rec.crash_timestamps_ms.len();
        let mut quarantined = rec.status == InstalledAppStatus::Quarantined;
        if crash_count >= self.circuit_breaker_threshold {
            rec.status = InstalledAppStatus::Quarantined;
            rec.quarantine_reason = Some(format!(
                "Circuit breaker tripped ({crash_count} crashes within {}s): {reason}",
                self.circuit_breaker_window_ms / 1000
            ));
            quarantined = true;
        }
        rec.updated_at_ms = now_ms;
        let decision = CrashDecision {
            app_id: app_id.to_string(),
            crash_count_in_window: crash_count,
            threshold: self.circuit_breaker_threshold,
            quarantined,
            status: rec.status,
            can_rollback: rec.previous_slot.is_some(),
            reason: rec
                .quarantine_reason
                .clone()
                .unwrap_or_else(|| reason.to_string()),
        };
        reg.apps.insert(app_id.to_string(), Arc::new(rec));
        self.persist_registry_locked(&reg)?;
        if quarantined {
            self.asset_cache.invalidate_app(app_id);
        }
        Ok(decision)
    }

    /// Re-enables a quarantined/disabled app and clears its crash window.
    pub fn reenable_app(&self, app_id: &str) -> Result<InstalledAppRecord, InstallerError> {
        let mut reg = self.registry.lock();
        let mut rec = (**reg
            .apps
            .get(app_id)
            .ok_or_else(|| InstallerError::AppNotFound {
                app_id: app_id.to_string(),
            })?)
        .clone();
        rec.status = InstalledAppStatus::Active;
        rec.crash_timestamps_ms.clear();
        rec.quarantine_reason = None;
        rec.updated_at_ms = Utc::now().timestamp_millis();
        let cloned = rec.clone();
        reg.apps.insert(app_id.to_string(), Arc::new(rec));
        self.persist_registry_locked(&reg)?;
        self.asset_cache.invalidate_app(app_id);
        Ok(cloned)
    }

    /// Disables an installed app without removing its A/B slots or data directory.
    pub fn disable_app(&self, app_id: &str) -> Result<InstalledAppRecord, InstallerError> {
        let mut reg = self.registry.lock();
        let mut rec = (**reg.apps.get(app_id).ok_or_else(|| InstallerError::AppNotFound {
            app_id: app_id.to_string(),
        })?)
        .clone();
        rec.status = InstalledAppStatus::Disabled;
        rec.updated_at_ms = Utc::now().timestamp_millis();
        let cloned = rec.clone();
        reg.apps.insert(app_id.to_string(), Arc::new(rec));
        self.persist_registry_locked(&reg)?;
        self.asset_cache.invalidate_app(app_id);
        Ok(cloned)
    }

    /// Resolves and verifies an offline asset as a shared `Arc<VerifiedAsset>` completely
    /// outside the registry lock, reusing the metadata-checked verification cache on hits.
    pub fn resolve_verified_asset_arc(
        &self,
        app_id: &str,
        rel_path: &str,
    ) -> Result<Arc<VerifiedAsset>, InstallerError> {
        let rec = self
            .get_installed_arc(app_id)
            .ok_or_else(|| InstallerError::AppNotFound {
                app_id: app_id.to_string(),
            })?;
        // Registry lock is released before filesystem metadata, disk read, and SHA-256 verification.
        resolve_verified_asset_from_disk(&self.asset_cache, &self.apps_root, &rec, rel_path)
    }

    /// Resolves and constant-time SHA-256 verifies an offline asset for `fabushi-app://<app_id>/<rel_path>`.
    pub fn resolve_verified_asset(
        &self,
        app_id: &str,
        rel_path: &str,
    ) -> Result<VerifiedAsset, InstallerError> {
        self.resolve_verified_asset_arc(app_id, rel_path)
            .map(|asset| Arc::try_unwrap(asset).unwrap_or_else(|shared| (*shared).clone()))
    }

    fn persist_registry_locked(&self, reg: &AppRegistryState) -> Result<(), InstallerError> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct AppRegistryFileRef<'a> {
            schema_version: u32,
            apps: BTreeMap<&'a str, &'a InstalledAppRecord>,
        }
        let snapshot = AppRegistryFileRef {
            schema_version: reg.schema_version,
            apps: reg.apps.iter().map(|(k, v)| (k.as_str(), v.as_ref())).collect(),
        };
        let bytes = serde_json::to_vec_pretty(&snapshot)?;
        write_file_atomic(&self.apps_root.join(REGISTRY_FILE_NAME), &bytes, true)?;
        Ok(())
    }
}

