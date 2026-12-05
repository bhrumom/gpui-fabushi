use super::*;

/// Queries live upstream release metadata for `provider_id` (matching OpenBot's
/// `provider-runtime-releases.ts`) to detect and install newer runtime versions than the
/// pinned `native-runtime.lock.json`. Returns `None` gracefully on offline/network errors.
pub async fn resolve_latest_runtime_spec(
    provider_id: &str,
    target: RuntimeDownloadTarget,
) -> Option<ManagedRuntimeSpec> {
    if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return None;
    }
    let id = provider_id.trim().to_ascii_lowercase();
    let root: serde_json::Value = serde_json::from_str(NATIVE_RUNTIME_LOCK_JSON).ok()?;
    let pinned = resolve_managed_runtime_spec_from_value(&root, &id, target)?;
    let entry = root.get(&id)?.as_object()?;
    let art = entry
        .get("artifacts")?
        .as_object()?
        .get(target.as_str())?
        .as_object()?;

    let http = crate::gateway::build_proxy_aware_http_client(
        Some(Duration::from_secs(5)),
        Some(Duration::from_secs(9)),
    );

    let acp_target = match target {
        RuntimeDownloadTarget::DarwinArm64 => "darwin-aarch64",
        RuntimeDownloadTarget::DarwinX64 => "darwin-x86_64",
        RuntimeDownloadTarget::LinuxX64 => "linux-x86_64",
        RuntimeDownloadTarget::LinuxArm64 => "linux-aarch64",
        RuntimeDownloadTarget::Win32X64 => "windows-x86_64",
    };

    match id.as_str() {
        "codex" => {
            let repo = entry.get("repository")?.as_str()?.trim_end_matches('/');
            let slug = repo.strip_prefix("https://github.com/")?;
            let asset_name = art.get("asset")?.as_str()?.to_string();
            fetch_github_release_spec(&http, slug, "rust-v", |_| asset_name, &pinned).await
        }
        "claude" => {
            let registry = entry.get("registry")?.as_str()?.trim_end_matches('/');
            let sdk_url = format!("{registry}/@anthropic-ai/claude-agent-sdk/latest");
            let sdk = fetch_json_with_ua(&http, &sdk_url, None).await?;
            let sdk_ver = sdk
                .get("version")
                .and_then(|v| v.as_str())?
                .trim()
                .to_string();
            let cli_ver = sdk
                .get("claudeCodeVersion")
                .and_then(|v| v.as_str())?
                .trim()
                .to_string();
            if !is_semver_triplet(&sdk_ver) || !is_semver_triplet(&cli_ver) {
                return None;
            }
            let pkg = art.get("package")?.as_str()?;
            fetch_npm_artifact_spec(&http, registry, pkg, &sdk_ver, &pinned, Some(cli_ver)).await
        }
        "opencode" => {
            let registry = entry.get("registry")?.as_str()?.trim_end_matches('/');
            let umbrella_url = format!("{registry}/@opencode/cli/latest");
            let umbrella = fetch_json_with_ua(&http, &umbrella_url, None).await?;
            let ver = umbrella
                .get("version")
                .and_then(|v| v.as_str())?
                .trim()
                .to_string();
            if !is_semver_triplet(&ver) {
                return None;
            }
            let pkg = art.get("package")?.as_str()?;
            fetch_npm_artifact_spec(&http, registry, pkg, &ver, &pinned, None).await
        }
        "cline" => {
            let registry = entry.get("registry")?.as_str()?.trim_end_matches('/');
            let pkg = art.get("package")?.as_str()?;
            fetch_npm_artifact_spec(&http, registry, pkg, "latest", &pinned, None).await
        }
        "grok" => {
            let dist = entry.get("distribution")?.as_str()?.trim_end_matches('/');
            let resp = http
                .get(format!("{dist}/stable"))
                .header(reqwest::header::USER_AGENT, "Fabushi-runtime-installer")
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let ver = resp.text().await.ok()?.trim().to_string();
            if !is_semver_triplet(&ver) {
                return None;
            }
            let locked_ver = entry.get("version")?.as_str()?;
            let asset = art
                .get("asset")?
                .as_str()?
                .replace(&format!("grok-{locked_ver}-"), &format!("grok-{ver}-"));
            let mut spec = pinned;
            spec.version = ver;
            spec.download_url = format!("{dist}/{asset}");
            spec.sha256 = None;
            spec.sha512 = None;
            Some(spec)
        }
        "pi" => {
            let ext = if target.is_windows() { "zip" } else { "tar.gz" };
            let target_part = target.as_str().replace("win32", "windows");
            fetch_github_release_spec(
                &http,
                "earendil-works/pi",
                "v",
                |_| format!("pi-{target_part}.{ext}"),
                &pinned,
            )
            .await
        }
        "copilot" => {
            let ext = if target.is_windows() { "zip" } else { "tar.gz" };
            fetch_github_release_spec(
                &http,
                "github/copilot-cli",
                "v",
                |_| format!("copilot-{}.{ext}", target.as_str()),
                &pinned,
            )
            .await
        }
        "mistral" => {
            let ext = if target.is_windows() { "zip" } else { "tar.gz" };
            fetch_github_release_spec(
                &http,
                "mistralai/mistral-vibe",
                "v",
                |ver| format!("vibe-acp-{acp_target}-{ver}.{ext}"),
                &pinned,
            )
            .await
        }
        "antigravity" => {
            let agy_target = match target {
                RuntimeDownloadTarget::DarwinArm64 => "mac_arm64",
                RuntimeDownloadTarget::DarwinX64 => "mac_x64",
                RuntimeDownloadTarget::LinuxX64 => "linux_x64",
                RuntimeDownloadTarget::LinuxArm64 => "linux_arm64",
                RuntimeDownloadTarget::Win32X64 => "windows_x64",
            };
            let ext = if target.is_windows() { "zip" } else { "tar.gz" };
            fetch_github_release_spec(
                &http,
                "google-antigravity/antigravity-cli",
                "",
                |_| format!("agy_cli_{agy_target}.{ext}"),
                &pinned,
            )
            .await
        }
        "kimi" => {
            let kimi_target = match target {
                RuntimeDownloadTarget::DarwinArm64 => "aarch64-apple-darwin",
                RuntimeDownloadTarget::DarwinX64 => "x86_64-apple-darwin",
                RuntimeDownloadTarget::LinuxX64 => "x86_64-unknown-linux-gnu",
                RuntimeDownloadTarget::LinuxArm64 => "aarch64-unknown-linux-gnu",
                RuntimeDownloadTarget::Win32X64 => "x86_64-pc-windows-msvc",
            };
            let ext = if target.is_windows() { "zip" } else { "tar.gz" };
            fetch_github_release_spec(
                &http,
                "MoonshotAI/kimi-cli",
                "",
                |ver| format!("kimi-{ver}-{kimi_target}-onedir.{ext}"),
                &pinned,
            )
            .await
        }
        "devin" => {
            let manifest = fetch_json_with_ua(
                &http,
                "https://static.devin.ai/cli/current/manifest.json",
                None,
            )
            .await?;
            let ver = manifest
                .get("version")
                .and_then(|v| v.as_str())?
                .trim()
                .to_string();
            if !is_semver_triplet(&ver) {
                return None;
            }
            let triple = match target {
                RuntimeDownloadTarget::DarwinArm64 => "aarch64-apple-darwin",
                RuntimeDownloadTarget::DarwinX64 => "x86_64-apple-darwin",
                RuntimeDownloadTarget::LinuxArm64 => "aarch64-unknown-linux",
                RuntimeDownloadTarget::LinuxX64 => "x86_64-unknown-linux",
                RuntimeDownloadTarget::Win32X64 => "x86_64-pc-windows",
            };
            let asset = manifest.get("platforms")?.get(triple)?.as_object()?;
            let sha256 = asset
                .get("sha256")
                .and_then(|v| v.as_str())?
                .trim()
                .to_ascii_lowercase();
            let url = asset
                .get("url")
                .and_then(|v| v.as_str())?
                .trim()
                .to_string();
            if sha256.len() != 64 || !url.starts_with("https://static.devin.ai/cli/") {
                return None;
            }
            let mut spec = pinned;
            spec.version = ver;
            spec.download_url = url;
            spec.sha256 = Some(sha256);
            spec.sha512 = None;
            Some(spec)
        }
        _ => None,
    }
}

/// Concurrently checks live upstream latest releases for all installed managed runtimes
/// and returns a map of `provider_id -> newer_available_version` for any provider that has
/// an upstream update newer than its currently installed version.
pub async fn fetch_live_runtime_updates(
    probes: &BTreeMap<String, ProviderRuntimeProbeState>,
) -> BTreeMap<String, String> {
    if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return BTreeMap::new();
    }
    let Some(target) = RuntimeDownloadTarget::current() else {
        return BTreeMap::new();
    };
    let mut join_set = tokio::task::JoinSet::new();
    for (pid, probe) in probes {
        if !probe.requires_download || probe.phase != RuntimeInstallPhase::Ready {
            continue;
        }
        let installed = match probe.installed_version.clone() {
            Some(v) if !v.trim().is_empty() => v,
            _ => continue,
        };
        let pid_cl = pid.clone();
        join_set.spawn(async move {
            let latest = resolve_latest_runtime_spec(&pid_cl, target).await?;
            if is_older_version(&installed, &latest.version) {
                Some((pid_cl, latest.version))
            } else {
                None
            }
        });
    }
    let mut updates = BTreeMap::new();
    while let Some(res) = join_set.join_next().await {
        if let Ok(Some((pid, ver))) = res {
            updates.insert(pid, ver);
        }
    }
    updates
}

/// Downloads, verifies SHA-256 / SHA-512, extracts, and atomically installs a managed provider runtime.
/// Prefers the latest upstream release when reachable and newer than the pinned lock, falling back to
/// `native-runtime.lock.json` seamlessly.
pub async fn download_and_install_provider_runtime<F>(
    data_dir: &Path,
    provider_id: &str,
    cancel_rx: tokio::sync::watch::Receiver<bool>,
    mut on_progress: F,
) -> Result<ProviderRuntimeProbeState, String>
where
    F: FnMut(RuntimeDownloadProgress),
{
    let target = RuntimeDownloadTarget::current().ok_or_else(|| {
        "This platform/architecture is not supported for managed runtime downloads".to_string()
    })?;
    let pinned = resolve_managed_runtime_spec(provider_id, target).ok_or_else(|| {
        format!("No downloadable runtime manifest entry for provider '{provider_id}'")
    })?;
    let spec = match resolve_latest_runtime_spec(provider_id, target).await {
        Some(latest) if !is_older_version(&latest.version, &pinned.version) => latest,
        _ => pinned,
    };

    download_and_install_with_spec(data_dir, &spec, cancel_rx, &mut on_progress).await
}

/// Core downloader accepting an explicit [`ManagedRuntimeSpec`] (also used by offline unit tests).
pub async fn download_and_install_with_spec<F>(
    data_dir: &Path,
    spec: &ManagedRuntimeSpec,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
    on_progress: &mut F,
) -> Result<ProviderRuntimeProbeState, String>
where
    F: FnMut(RuntimeDownloadProgress),
{
    let runtimes_root = managed_runtimes_root(data_dir);
    let downloads_dir = runtimes_root.join(".downloads");
    fs::create_dir_all(&downloads_dir)
        .map_err(|e| format!("Failed creating runtime download cache dir: {e}"))?;

    let tmp_name = format!(
        "{}-{}-{}.part",
        spec.provider_id,
        spec.version,
        uuid::Uuid::new_v4().simple()
    );
    let part_path = downloads_dir.join(&tmp_name);

    on_progress(RuntimeDownloadProgress {
        provider_id: spec.provider_id.clone(),
        phase: RuntimeInstallPhase::Downloading,
        downloaded_bytes: 0,
        total_bytes: spec.download_bytes,
        percent: 0,
    });

    let http = crate::gateway::build_proxy_aware_http_client(Some(Duration::from_secs(20)), None);
    let mut resp = http
        .get(&spec.download_url)
        .header(reqwest::header::USER_AGENT, "Fabushi-Runtime/2.0")
        .send()
        .await
        .map_err(|e| format!("Download request failed for {}: {e}", spec.provider_id))?;

    if !resp.status().is_success() {
        return Err(format!(
            "Download server returned HTTP {} for {}",
            resp.status().as_u16(),
            spec.provider_id
        ));
    }

    let total_bytes = resp
        .content_length()
        .filter(|&n| n > 0)
        .unwrap_or(spec.download_bytes);
    let mut out_file =
        File::create(&part_path).map_err(|e| format!("Failed creating temp download file: {e}"))?;
    let mut hasher256 = Sha256::new();
    let mut hasher512 = Sha512::new();
    let mut downloaded_bytes = 0u64;
    let mut last_reported_pct: u8 = 0;

    loop {
        if *cancel_rx.borrow() {
            drop(out_file);
            let _ = fs::remove_file(&part_path);
            return Err("Download cancelled".to_string());
        }
        let next_chunk = tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    drop(out_file);
                    let _ = fs::remove_file(&part_path);
                    return Err("Download cancelled".to_string());
                }
                continue;
            }
            chunk = resp.chunk() => chunk,
        };
        let chunk = match next_chunk {
            Ok(Some(bytes)) => bytes,
            Ok(None) => break,
            Err(e) => {
                drop(out_file);
                let _ = fs::remove_file(&part_path);
                return Err(format!(
                    "Download interrupted for {}: {e}",
                    spec.provider_id
                ));
            }
        };
        out_file
            .write_all(&chunk)
            .map_err(|e| format!("Failed writing downloaded bytes: {e}"))?;
        hasher256.update(&chunk);
        hasher512.update(&chunk);
        downloaded_bytes = downloaded_bytes.saturating_add(chunk.len() as u64);
        let pct = if total_bytes > 0 {
            ((downloaded_bytes.saturating_mul(100)) / total_bytes).min(99) as u8
        } else {
            0
        };
        if pct != last_reported_pct || downloaded_bytes == total_bytes {
            last_reported_pct = pct;
            on_progress(RuntimeDownloadProgress {
                provider_id: spec.provider_id.clone(),
                phase: RuntimeInstallPhase::Downloading,
                downloaded_bytes,
                total_bytes,
                percent: pct,
            });
        }
    }
    out_file
        .flush()
        .map_err(|e| format!("Failed flushing download file: {e}"))?;
    drop(out_file);

    // Verify SHA-256 / SHA-512 digest
    on_progress(RuntimeDownloadProgress {
        provider_id: spec.provider_id.clone(),
        phase: RuntimeInstallPhase::Verifying,
        downloaded_bytes,
        total_bytes,
        percent: 99,
    });
    if let Some(ref expected_hex) = spec.sha256 {
        let actual_hex = hex::encode(hasher256.finalize());
        if !actual_hex.eq_ignore_ascii_case(expected_hex) {
            let _ = fs::remove_file(&part_path);
            return Err(format!(
                "SHA-256 verification failed for {}: expected {}, got {}",
                spec.provider_id, expected_hex, actual_hex
            ));
        }
    }
    if let Some(ref expected_hex) = spec.sha512 {
        let actual_hex = hex::encode(hasher512.finalize());
        if !actual_hex.eq_ignore_ascii_case(expected_hex) {
            let _ = fs::remove_file(&part_path);
            return Err(format!(
                "SHA-512 verification failed for {}: expected {}, got {}",
                spec.provider_id, expected_hex, actual_hex
            ));
        }
    }

    // Extract & atomically commit into `<runtimes_root>/<provider>/<target>/<version>`
    on_progress(RuntimeDownloadProgress {
        provider_id: spec.provider_id.clone(),
        phase: RuntimeInstallPhase::Installing,
        downloaded_bytes,
        total_bytes,
        percent: 99,
    });

    let target_parent = runtimes_root
        .join(&spec.provider_id)
        .join(spec.target.as_str());
    fs::create_dir_all(&target_parent)
        .map_err(|e| format!("Failed creating runtime target dir: {e}"))?;
    let staging_dir = target_parent.join(format!(".staging-{}", uuid::Uuid::new_v4().simple()));
    let final_dir = target_parent.join(&spec.version);

    let staged_exec = match stage_downloaded_artifact(&part_path, &staging_dir, spec) {
        Ok(exec) => exec,
        Err(e) => {
            let _ = fs::remove_dir_all(&staging_dir);
            let _ = fs::remove_file(&part_path);
            return Err(e);
        }
    };
    let _ = fs::remove_file(&part_path);

    let rel_exec = staged_exec
        .strip_prefix(&staging_dir)
        .unwrap_or_else(|_| Path::new(&spec.executable_name))
        .to_string_lossy()
        .to_string();
    let install_rec = InstallRecord {
        provider_id: spec.provider_id.clone(),
        version: spec.version.clone(),
        target: spec.target.as_str().to_string(),
        executable: rel_exec,
        installed_at_ms: chrono::Utc::now().timestamp_millis(),
    };
    if let Ok(raw) = serde_json::to_string_pretty(&install_rec) {
        let _ = fs::write(staging_dir.join(INSTALL_RECORD_FILE), raw);
    }

    if final_dir.exists() {
        let replaced = target_parent.join(format!(".replaced-{}", uuid::Uuid::new_v4().simple()));
        let _ = fs::rename(&final_dir, &replaced);
        let _ = fs::remove_dir_all(&replaced);
    }
    fs::rename(&staging_dir, &final_dir).map_err(|e| {
        let _ = fs::remove_dir_all(&staging_dir);
        format!("Failed committing installed runtime directory: {e}")
    })?;

    on_progress(RuntimeDownloadProgress {
        provider_id: spec.provider_id.clone(),
        phase: RuntimeInstallPhase::Ready,
        downloaded_bytes,
        total_bytes,
        percent: 100,
    });

    let _ = sha256_file_hex; // keep helper available for tests
    Ok(probe_provider_runtime(data_dir, &spec.provider_id))
}

/// Deletes our app-managed downloaded runtime copy for `provider_id` (`删除运行时`).
pub fn remove_downloaded_provider_runtime(
    data_dir: &Path,
    provider_id: &str,
) -> Result<bool, String> {
    let id = provider_id.trim().to_ascii_lowercase();
    let dir = managed_runtimes_root(data_dir).join(&id);
    if !dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(&dir).map_err(|e| format!("Failed removing managed runtime '{id}': {e}"))?;
    Ok(true)
}

/// Persistent store for per-provider hidden models in the model picker (`模型` switches).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderModelVisibilityStore {
    /// Map of canonical provider key (`codex`, `claude`, `grok`, ...) -> set of hidden model IDs.
    #[serde(default)]
    pub hidden_models: BTreeMap<String, BTreeSet<String>>,
}

impl ProviderModelVisibilityStore {
    pub fn store_path(data_dir: &Path) -> PathBuf {
        data_dir.join("provider-model-visibility-v1.json")
    }

    pub fn load(data_dir: &Path) -> Self {
        let p = Self::store_path(data_dir);
        fs::read_to_string(&p)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        let p = Self::store_path(data_dir);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
        }
        let raw = serde_json::to_string_pretty(self)
            .map_err(|e| format!("serialize visibility store failed: {e}"))?;
        fs::write(&p, raw).map_err(|e| format!("write visibility store failed: {e}"))
    }

    pub fn is_model_visible(&self, provider_key: &str, model_id: &str) -> bool {
        let pk = provider_key.trim().to_ascii_lowercase();
        let mid = model_id.trim();
        self.hidden_models
            .get(&pk)
            .is_none_or(|set| !set.contains(mid))
    }

    pub fn set_model_visible(&mut self, provider_key: &str, model_id: &str, visible: bool) {
        let pk = provider_key.trim().to_ascii_lowercase();
        let mid = model_id.trim().to_string();
        if visible {
            if let Some(set) = self.hidden_models.get_mut(&pk) {
                set.remove(&mid);
                if set.is_empty() {
                    self.hidden_models.remove(&pk);
                }
            }
        } else {
            self.hidden_models.entry(pk).or_default().insert(mid);
        }
    }

    pub fn hide_all(&mut self, provider_key: &str, model_ids: &[String]) {
        let pk = provider_key.trim().to_ascii_lowercase();
        let entry = self.hidden_models.entry(pk).or_default();
        for m in model_ids {
            entry.insert(m.trim().to_string());
        }
    }

    pub fn show_all(&mut self, provider_key: &str) {
        let pk = provider_key.trim().to_ascii_lowercase();
        self.hidden_models.remove(&pk);
    }

    pub fn reset_provider(&mut self, provider_key: &str) {
        self.show_all(provider_key);
    }
}

/// Local OpenBot-style provider preferences persisted on this desktop machine
/// (default provider for new agents, disabled providers, optional per-provider API key override).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalProviderPrefsStore {
    #[serde(default = "default_provider_key")]
    pub default_provider: String,
    #[serde(default)]
    pub disabled_providers: BTreeSet<String>,
    /// Optional API key saved on built-in providers (`codex`, `claude`, `antigravity`, `opencode`, `muse`).
    #[serde(default)]
    pub provider_api_keys: BTreeMap<String, String>,
    /// Locally active subscription ID (e.g. `codex:...`) selected on this desktop machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_subscription_id: Option<String>,
    /// Locally active model ID (e.g. `gpt-6.2-sol`) selected on this desktop machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_model: Option<String>,
}

pub(super) fn default_provider_key() -> String {
    "codex".to_string()
}

impl Default for LocalProviderPrefsStore {
    fn default() -> Self {
        Self {
            default_provider: default_provider_key(),
            disabled_providers: BTreeSet::new(),
            provider_api_keys: BTreeMap::new(),
            active_subscription_id: None,
            active_model: None,
        }
    }
}

impl LocalProviderPrefsStore {
    pub fn store_path(data_dir: &Path) -> PathBuf {
        data_dir.join("provider-prefs-v1.json")
    }

    pub fn load(data_dir: &Path) -> Self {
        let p = Self::store_path(data_dir);
        fs::read_to_string(&p)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        let p = Self::store_path(data_dir);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
        }
        let raw = serde_json::to_string_pretty(self)
            .map_err(|e| format!("serialize provider prefs failed: {e}"))?;
        fs::write(&p, raw).map_err(|e| format!("write provider prefs failed: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn is_enabled(&self, provider_key: &str) -> bool {
        let pk = provider_key.trim().to_ascii_lowercase();
        !self.disabled_providers.contains(&pk)
    }

    pub fn set_enabled(&mut self, provider_key: &str, enabled: bool) {
        let pk = provider_key.trim().to_ascii_lowercase();
        if enabled {
            self.disabled_providers.remove(&pk);
        } else {
            self.disabled_providers.insert(pk);
        }
    }

    pub fn has_api_key(&self, provider_key: &str) -> bool {
        let pk = provider_key.trim().to_ascii_lowercase();
        self.provider_api_keys
            .get(&pk)
            .is_some_and(|k| !k.trim().is_empty())
    }
}
