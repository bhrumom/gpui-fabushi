//! Local registry for installed `hostedUrl` (Track A) MiniApps (`FabushiHostedAppInstaller`).
//!
//! Kept separate from `installer.rs` (759 lines) to stay cleanly under the 800-line H1 limit
//! while sharing the `~/.fabushi/apps/` directory tree with atomic `0600` persistence.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::installer::InstalledAppStatus;
use super::manifest::{
    AppDistributionKind, FabushiAppManifestV1, HostedWebBridgeMode, HostedWebOwnershipMode,
    ManifestError, validate_manifest,
};
use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;

const HOSTED_REGISTRY_FILE_NAME: &str = "hosted_apps.json";

/// Errors returned by [`FabushiHostedAppInstaller`].
#[derive(Debug, Error)]
pub enum HostedInstallerError {
    #[error("manifest validation failed: {0}")]
    Manifest(#[from] ManifestError),
    #[error("expected a `hostedUrl` manifest, found `{found}`")]
    NotHostedUrlManifest { found: String },
    #[error("hosted app `{app_id}` not found")]
    AppNotFound { app_id: String },
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Persistent local record for one installed `hostedUrl` MiniApp.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostedInstalledAppRecord {
    pub app_id: String,
    pub slug: String,
    pub name: String,
    pub version: String,
    pub launch_url: String,
    pub canonical_origin: String,
    #[serde(default)]
    pub allowed_nav_origins: Vec<String>,
    pub ownership_mode: HostedWebOwnershipMode,
    pub bridge_injection: HostedWebBridgeMode,
    pub attribution_text: String,
    pub manifest: FabushiAppManifestV1,
    pub status: InstalledAppStatus,
    pub installed_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub pinned_nav_rail: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostedRegistryFile {
    schema_version: u32,
    apps: BTreeMap<String, HostedInstalledAppRecord>,
}

/// Thread-safe local installer/registry for `hostedUrl` MiniApps rooted at `~/.fabushi/apps/`.
pub struct FabushiHostedAppInstaller {
    apps_root: PathBuf,
    registry: Mutex<HostedRegistryFile>,
}

impl FabushiHostedAppInstaller {
    /// Opens the canonical `~/.fabushi/apps/` hosted app registry.
    pub fn open_default() -> Result<Self, HostedInstallerError> {
        let paths = BrandConfigPaths::detect().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "could not resolve user home directory for ~/.fabushi/apps",
            )
        })?;
        Self::open(paths.primary_file_for_write("apps"))
    }

    /// Opens (or initializes) a hosted app registry under `apps_root`.
    pub fn open(apps_root: impl Into<PathBuf>) -> Result<Self, HostedInstallerError> {
        let apps_root = apps_root.into();
        fs::create_dir_all(&apps_root)?;
        let reg_path = apps_root.join(HOSTED_REGISTRY_FILE_NAME);
        let registry = if reg_path.is_file() {
            let raw = fs::read(&reg_path)?;
            serde_json::from_slice::<HostedRegistryFile>(&raw)?
        } else {
            HostedRegistryFile {
                schema_version: 1,
                apps: BTreeMap::new(),
            }
        };
        Ok(Self {
            apps_root,
            registry: Mutex::new(registry),
        })
    }

    pub fn apps_root(&self) -> &Path {
        &self.apps_root
    }

    /// Validates and installs (or updates) a `hostedUrl` MiniApp locally.
    pub fn install_or_update(
        &self,
        manifest: &FabushiAppManifestV1,
        pin_nav_rail: bool,
    ) -> Result<HostedInstalledAppRecord, HostedInstallerError> {
        if manifest.distribution_kind != AppDistributionKind::HostedUrl {
            return Err(HostedInstallerError::NotHostedUrlManifest {
                found: manifest.distribution_kind.as_str().to_string(),
            });
        }
        validate_manifest(manifest)?;
        let hw = manifest
            .hosted_web
            .as_ref()
            .ok_or(ManifestError::MissingHostedWebSpec)?;

        let now_ms = Utc::now().timestamp_millis();
        let mut reg = self.registry.lock();
        let prev = reg.apps.get(&manifest.id);
        let installed_at_ms = prev.map_or(now_ms, |r| r.installed_at_ms);
        let pinned = pin_nav_rail || prev.is_some_and(|r| r.pinned_nav_rail);

        let record = HostedInstalledAppRecord {
            app_id: manifest.id.clone(),
            slug: manifest.slug.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            launch_url: hw.launch_url.clone(),
            canonical_origin: hw.canonical_origin.clone(),
            allowed_nav_origins: hw.allowed_nav_origins.clone(),
            ownership_mode: hw.ownership_mode,
            bridge_injection: hw.bridge_injection,
            attribution_text: hw.attribution_text.clone(),
            manifest: manifest.clone(),
            status: InstalledAppStatus::Active,
            installed_at_ms,
            updated_at_ms: now_ms,
            pinned_nav_rail: pinned,
        };
        reg.apps.insert(manifest.id.clone(), record.clone());
        self.persist_locked(&reg)?;
        Ok(record)
    }

    /// Lists all locally installed `hostedUrl` MiniApps sorted by `app_id`.
    pub fn list_installed(&self) -> Vec<HostedInstalledAppRecord> {
        self.registry.lock().apps.values().cloned().collect()
    }

    /// Looks up a single locally installed `hostedUrl` MiniApp by `app_id`.
    pub fn get_installed(&self, app_id: &str) -> Option<HostedInstalledAppRecord> {
        self.registry.lock().apps.get(app_id).cloned()
    }

    /// Finds an installed `hostedUrl` MiniApp by canonical origin (case-insensitive).
    pub fn find_by_origin(&self, canonical_origin: &str) -> Option<HostedInstalledAppRecord> {
        let target = canonical_origin.trim();
        self.registry
            .lock()
            .apps
            .values()
            .find(|r| r.canonical_origin.eq_ignore_ascii_case(target))
            .cloned()
    }

    /// Removes a locally installed `hostedUrl` MiniApp.
    pub fn uninstall(&self, app_id: &str) -> Result<bool, HostedInstallerError> {
        let mut reg = self.registry.lock();
        if reg.apps.remove(app_id).is_none() {
            return Ok(false);
        }
        self.persist_locked(&reg)?;
        Ok(true)
    }

    /// Sets the NavRail pin state for an installed `hostedUrl` MiniApp.
    pub fn set_pinned(
        &self,
        app_id: &str,
        pinned: bool,
    ) -> Result<HostedInstalledAppRecord, HostedInstallerError> {
        let mut reg = self.registry.lock();
        let rec = reg
            .apps
            .get_mut(app_id)
            .ok_or_else(|| HostedInstallerError::AppNotFound {
                app_id: app_id.to_string(),
            })?;
        rec.pinned_nav_rail = pinned;
        rec.updated_at_ms = Utc::now().timestamp_millis();
        let cloned = rec.clone();
        self.persist_locked(&reg)?;
        Ok(cloned)
    }

    fn persist_locked(&self, reg: &HostedRegistryFile) -> Result<(), HostedInstallerError> {
        let bytes = serde_json::to_vec_pretty(reg)?;
        write_file_atomic(&self.apps_root.join(HOSTED_REGISTRY_FILE_NAME), &bytes, true)?;
        Ok(())
    }
}
