#![forbid(unsafe_code)]

//! Local-First synchronization & remote `/api/v1/fabushi/apps/*` package download helpers
//! for [`DesktopFappHost`].
//!
//! Enforces constant-time SHA-256 verification against server `X-Fabushi-Package-Sha256`
//! headers, SSRF-safe URL validation via `browser_policy::network`, and never bypasses
//! the Desktop Permission Diff Gate when reconciling upgrades across devices.

use std::collections::BTreeMap;
use std::sync::Arc;

use fabushi_harness::apps::{
    AppSyncDeltaBatch, InstalledAppDesiredState, InstallerError, MAX_FAPP_COMPRESSED_BYTES, SemVer,
    SyncMergeReport, is_valid_app_id, verify_bytes_sha256_ct,
};
use fabushi_harness::security::http_client::SafeHttpClient;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};

use super::fapp_host::{DesktopFappHost, DesktopFappInstallResult};

fn validate_endpoint_app_id(app_id: &str) -> Result<&str, String> {
    let trimmed = app_id.trim();
    if !is_valid_app_id(trimmed) {
        return Err(format!("invalid .fapp app_id `{app_id}`"));
    }
    Ok(trimmed)
}

fn validate_endpoint_version(version: &str) -> Result<&str, String> {
    let trimmed = version.trim();
    SemVer::parse(trimmed).ok_or_else(|| format!("invalid .fapp SemVer `{version}`"))?;
    Ok(trimmed)
}

fn validate_sha256_hex_opt(expected: Option<&str>) -> Result<Option<&str>, String> {
    let Some(raw) = expected else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(
            "malformed X-Fabushi-Package-Sha256 digest (expected 64 hex characters)".to_string(),
        );
    }
    Ok(Some(trimmed))
}

/// Strictly extracts and validates an optional `X-Fabushi-Package-Sha256` HTTP response header.
/// Fails closed on duplicate headers, non-UTF8 bytes, or non-64-hex digests.
pub(crate) fn extract_package_sha256_header(
    headers: &HeaderMap,
) -> Result<Option<String>, String> {
    let mut all = headers.get_all("x-fabushi-package-sha256").iter();
    let Some(first) = all.next() else {
        return Ok(None);
    };
    if all.next().is_some() {
        return Err("duplicate X-Fabushi-Package-Sha256 response headers".to_string());
    }
    let s = first
        .to_str()
        .map_err(|_| "non-UTF8 X-Fabushi-Package-Sha256 response header".to_string())?;
    validate_sha256_hex_opt(Some(s))?;
    Ok(Some(s.trim().to_string()))
}

/// Canonical `/api/v1/fabushi/apps/*` HTTP route builder matching the ecosystem contract.
#[derive(Debug, Clone)]
pub struct FappServerEndpoints {
    base_url: String,
}

impl FappServerEndpoints {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim().trim_end_matches('/').to_string(),
        }
    }

    pub fn catalog_url(&self) -> String {
        format!("{}/api/v1/fabushi/apps/catalog", self.base_url)
    }

    pub fn catalog_item_url(&self, app_id: &str) -> Result<String, String> {
        let id = validate_endpoint_app_id(app_id)?;
        Ok(format!("{}/api/v1/fabushi/apps/catalog/{id}", self.base_url))
    }

    pub fn package_download_url(&self, app_id: &str, version: &str) -> Result<String, String> {
        let id = validate_endpoint_app_id(app_id)?;
        let ver = validate_endpoint_version(version)?;
        Ok(format!(
            "{}/api/v1/fabushi/apps/packages/{id}/{ver}.fapp",
            self.base_url
        ))
    }

    pub fn installed_state_url(&self) -> String {
        format!("{}/api/v1/fabushi/apps/installed", self.base_url)
    }

    pub fn sync_storage_url(&self, app_id: &str, since_rev: Option<u64>) -> Result<String, String> {
        let id = validate_endpoint_app_id(app_id)?;
        Ok(match since_rev {
            Some(rev) => format!(
                "{}/api/v1/fabushi/apps/{id}/sync?sinceRev={rev}",
                self.base_url
            ),
            None => format!("{}/api/v1/fabushi/apps/{id}/sync", self.base_url),
        })
    }
}

/// Reconciliation plan computed by comparing remote cross-device desired-state records
/// against locally installed `.fapp` records.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesiredStateReconcilePlan {
    pub to_install_or_upgrade: Vec<(String, String)>,
    pub to_uninstall: Vec<String>,
    pub already_in_sync: Vec<String>,
}

/// Coordinator bridging [`DesktopFappHost`] with remote `/api/v1/fabushi/apps/*` endpoints.
pub struct DesktopFappSyncCoordinator {
    host: Arc<DesktopFappHost>,
}

impl DesktopFappSyncCoordinator {
    pub fn new(host: Arc<DesktopFappHost>) -> Self {
        Self { host }
    }

    /// Computes which apps need install/upgrade vs tombstone uninstall relative to remote state.
    pub fn plan_desired_state_reconcile(
        &self,
        remote_states: &[InstalledAppDesiredState],
    ) -> DesiredStateReconcilePlan {
        let local_map: BTreeMap<String, String> = self
            .host
            .list_installed()
            .into_iter()
            .map(|r| (r.app_id, r.version))
            .collect();
        let mut plan = DesiredStateReconcilePlan::default();
        for remote in remote_states {
            if remote.deleted || !remote.enabled {
                if local_map.contains_key(&remote.app_id) {
                    plan.to_uninstall.push(remote.app_id.clone());
                }
                continue;
            }
            match local_map.get(&remote.app_id) {
                Some(local_ver) if local_ver == &remote.version => {
                    plan.already_in_sync.push(remote.app_id.clone());
                }
                _ => {
                    plan.to_install_or_upgrade
                        .push((remote.app_id.clone(), remote.version.clone()));
                }
            }
        }
        plan
    }

    /// Verifies downloaded `.fapp` bytes against an optional expected SHA-256 hex digest
    /// (`X-Fabushi-Package-Sha256`) in constant time, enforces `manifest.id == app_id_hint`
    /// (preventing package substitution by a compromised server), and installs through the
    /// Desktop Permission Diff Gate.
    pub fn install_downloaded_package_verified(
        &self,
        app_id_hint: &str,
        package_bytes: &[u8],
        expected_package_sha256: Option<&str>,
        pin_nav_rail: bool,
    ) -> Result<DesktopFappInstallResult, InstallerError> {
        self.install_downloaded_package_verified_with_version(
            app_id_hint,
            None,
            package_bytes,
            expected_package_sha256,
            pin_nav_rail,
        )
    }

    /// Same as [`Self::install_downloaded_package_verified`] with optional expected SemVer pinning.
    pub fn install_downloaded_package_verified_with_version(
        &self,
        app_id_hint: &str,
        expected_version: Option<&str>,
        package_bytes: &[u8],
        expected_package_sha256: Option<&str>,
        pin_nav_rail: bool,
    ) -> Result<DesktopFappInstallResult, InstallerError> {
        let expected_id = validate_endpoint_app_id(app_id_hint).map_err(|reason| {
            InstallerError::AssetIntegrityFailed {
                app_id: app_id_hint.to_string(),
                rel_path: "manifest.json".to_string(),
                reason,
            }
        })?;
        let expected_ver = match expected_version {
            Some(raw_ver) => Some(validate_endpoint_version(raw_ver).map_err(|reason| {
                InstallerError::AssetIntegrityFailed {
                    app_id: expected_id.to_string(),
                    rel_path: "manifest.json".to_string(),
                    reason,
                }
            })?),
            None => None,
        };
        let expected_sha = validate_sha256_hex_opt(expected_package_sha256).map_err(|reason| {
            InstallerError::AssetIntegrityFailed {
                app_id: expected_id.to_string(),
                rel_path: format!("{expected_id}.fapp"),
                reason,
            }
        })?;
        if let Some(expected) = expected_sha {
            if !verify_bytes_sha256_ct(package_bytes, expected) {
                return Err(InstallerError::AssetIntegrityFailed {
                    app_id: expected_id.to_string(),
                    rel_path: format!("{expected_id}.fapp"),
                    reason: "downloaded .fapp SHA-256 does not match X-Fabushi-Package-Sha256"
                        .to_string(),
                });
            }
        }
        let report = self.host.inspect_package(package_bytes)?;
        if report.manifest.id != expected_id {
            return Err(InstallerError::AssetIntegrityFailed {
                app_id: expected_id.to_string(),
                rel_path: "manifest.json".to_string(),
                reason: format!(
                    "downloaded package manifest.id `{}` does not match requested app_id `{expected_id}`",
                    report.manifest.id
                ),
            });
        }
        if let Some(ver) = expected_ver {
            if report.manifest.version != ver {
                return Err(InstallerError::AssetIntegrityFailed {
                    app_id: report.manifest.id.clone(),
                    rel_path: "manifest.json".to_string(),
                    reason: format!(
                        "downloaded package manifest.version `{}` does not match requested version `{ver}`",
                        report.manifest.version
                    ),
                });
            }
        }
        self.host
            .install_package_with_gate(package_bytes, pin_nav_rail)
    }

    /// Downloads a `.fapp` bundle via SSRF-hardened [`SafeHttpClient`] (with DNS/private-IP
    /// revalidation, zero unchecked redirects, and bounded streaming cap `<= 64 MiB`),
    /// verifies `X-Fabushi-Package-Sha256`, and runs the transactional installer + Permission Diff Gate.
    pub async fn download_and_install_from_server(
        &self,
        endpoints: &FappServerEndpoints,
        app_id: &str,
        version: &str,
        bearer_token: Option<&str>,
        pin_nav_rail: bool,
    ) -> Result<DesktopFappInstallResult, String> {
        if self.host.is_offline_mode() {
            return Err("Desktop host is in offline mode".to_string());
        }
        let url = endpoints.package_download_url(app_id, version)?;
        let client =
            SafeHttpClient::default_pooled().map_err(|e| format!("http policy init: {e}"))?;
        let mut headers = HeaderMap::new();
        if let Some(tok) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
            let val = HeaderValue::from_str(&format!("Bearer {tok}"))
                .map_err(|e| format!("invalid bearer token header: {e}"))?;
            headers.insert(AUTHORIZATION, val);
        }
        let hdrs_opt = if headers.is_empty() {
            None
        } else {
            Some(headers)
        };
        let resp = client
            .send_once(
                reqwest::Method::GET,
                &url,
                hdrs_opt,
                None,
                MAX_FAPP_COMPRESSED_BYTES,
            )
            .await
            .map_err(|e| format!("safe download {url}: {e}"))?;
        if !resp.status.is_success() {
            return Err(format!("server returned HTTP {} for {url}", resp.status));
        }
        let header_sha = extract_package_sha256_header(&resp.headers)?;

        self.install_downloaded_package_verified_with_version(
            app_id,
            Some(version),
            &resp.body,
            header_sha.as_deref(),
            pin_nav_rail,
        )
        .map_err(|e| e.to_string())
    }

    /// Performs a local-first bidirectional `storage.sync` LWW delta merge for `app_id`.
    pub fn apply_remote_sync_deltas(
        &self,
        app_id: &str,
        incoming: &AppSyncDeltaBatch,
        export_since_rev: u64,
    ) -> Result<(SyncMergeReport, AppSyncDeltaBatch), String> {
        let report = self
            .host
            .merge_sync_deltas(app_id, incoming)
            .map_err(|e| e.to_string())?;
        let outbound = self
            .host
            .export_sync_deltas(app_id, export_since_rev)
            .map_err(|e| e.to_string())?;
        Ok((report, outbound))
    }

    /// Queries `/api/v1/fabushi/apps/catalog` via `TelegramClient` for desktop-compatible `.fapp` apps.
    pub async fn fetch_remote_catalog(
        &self,
        client: &gpui_telegram_client::TelegramClient,
        query_text: Option<String>,
        category: Option<String>,
    ) -> Result<gpui_telegram_proto::miniapp_package_contracts::AppCatalogResponse, String> {
        if self.host.is_offline_mode() {
            return Err("Desktop host is in offline mode".to_string());
        }
        let query = gpui_telegram_client::net::FappCatalogQuery {
            q: query_text,
            category,
            platform: Some(gpui_telegram_proto::miniapp_package_contracts::AppPlatform::Desktop),
            trust_tier: None,
        };
        client
            .list_fapp_catalog(&query)
            .await
            .map_err(|e| format!("list_fapp_catalog failed: {e}"))
    }

    /// Downloads a `.fapp` package through `TelegramClient::download_fapp_package` (which verifies
    /// `X-Fabushi-Package-Sha256` in constant time) and installs it via the Permission Diff Gate.
    pub async fn download_and_install_via_client(
        &self,
        client: &gpui_telegram_client::TelegramClient,
        app_id: &str,
        version: &str,
        pin_nav_rail: bool,
    ) -> Result<DesktopFappInstallResult, String> {
        if self.host.is_offline_mode() {
            return Err("Desktop host is in offline mode".to_string());
        }
        let clean_id = validate_endpoint_app_id(app_id)?;
        let clean_ver = validate_endpoint_version(version)?;
        let downloaded = client
            .download_fapp_package(clean_id, clean_ver)
            .await
            .map_err(|e| format!("download_fapp_package({clean_id}@{clean_ver}) failed: {e}"))?;
        self.install_downloaded_package_verified_with_version(
            clean_id,
            Some(clean_ver),
            &downloaded.bytes,
            Some(downloaded.sha256.as_str()),
            pin_nav_rail,
        )
        .map_err(|e| e.to_string())
    }

    /// Pulls cross-device desired-state from `/api/v1/fabushi/apps/installed`, computes the
    /// reconciliation plan, and pushes local desired states back when `push_local` is true.
    pub async fn sync_desired_states_via_client(
        &self,
        client: &gpui_telegram_client::TelegramClient,
        push_local: bool,
    ) -> Result<DesiredStateReconcilePlan, String> {
        if self.host.is_offline_mode() {
            return Err("Desktop host is in offline mode".to_string());
        }
        let remote_resp = client
            .get_installed_fapp_apps()
            .await
            .map_err(|e| format!("get_installed_fapp_apps failed: {e}"))?;
        let remote_harness: Vec<InstalledAppDesiredState> = remote_resp
            .apps
            .iter()
            .filter_map(|p| {
                serde_json::to_value(p)
                    .ok()
                    .and_then(|v| serde_json::from_value(v).ok())
            })
            .collect();
        let plan = self.plan_desired_state_reconcile(&remote_harness);

        if push_local {
            let local_states = self
                .host
                .export_desired_states()
                .map_err(|e| format!("export local desired states: {e}"))?;
            let proto_apps: Vec<
                gpui_telegram_proto::miniapp_package_contracts::InstalledAppDesiredState,
            > = local_states
                .iter()
                .filter_map(|s| {
                    serde_json::to_value(s)
                        .ok()
                        .and_then(|v| serde_json::from_value(v).ok())
                })
                .collect();
            let req = gpui_telegram_proto::miniapp_package_contracts::UpsertInstalledAppsRequest {
                base_revision: remote_resp.revision,
                apps: proto_apps,
            };
            let _ = client
                .upsert_installed_fapp_apps(&req)
                .await
                .map_err(|e| format!("upsert_installed_fapp_apps failed: {e}"))?;
        }
        Ok(plan)
    }

    /// Performs a full pull + LWW merge + push `storage.sync` cycle for `app_id` via `TelegramClient`.
    pub async fn sync_app_storage_via_client(
        &self,
        client: &gpui_telegram_client::TelegramClient,
        app_id: &str,
        since_rev: u64,
    ) -> Result<SyncMergeReport, String> {
        if self.host.is_offline_mode() {
            return Err("Desktop host is in offline mode".to_string());
        }
        let pulled_proto = client
            .pull_fapp_sync_deltas(app_id, since_rev)
            .await
            .map_err(|e| format!("pull_fapp_sync_deltas failed: {e}"))?;
        let pulled_val =
            serde_json::to_value(&pulled_proto).map_err(|e| format!("encode pulled batch: {e}"))?;
        let pulled_harness: AppSyncDeltaBatch =
            serde_json::from_value(pulled_val).map_err(|e| format!("decode pulled batch: {e}"))?;
        let (report, outbound) = self.apply_remote_sync_deltas(app_id, &pulled_harness, since_rev)?;
        if !outbound.entries.is_empty() {
            let out_val = serde_json::to_value(&outbound)
                .map_err(|e| format!("encode outbound batch: {e}"))?;
            let out_proto: gpui_telegram_proto::miniapp_package_contracts::AppSyncDeltaBatch =
                serde_json::from_value(out_val)
                    .map_err(|e| format!("decode outbound batch: {e}"))?;
            let _ = client
                .push_fapp_sync_deltas(app_id, &out_proto)
                .await
                .map_err(|e| format!("push_fapp_sync_deltas failed: {e}"))?;
        }
        Ok(report)
    }
}
