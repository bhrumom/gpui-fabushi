//! OpenBot-aligned downloadable provider runtime manager, version prober,
//! model visibility store, and local provider preferences store.
//!
//! Uses `assets/native-runtime.lock.json` (synced from OpenBot) to resolve exact
//! per-platform runtime download URLs, SHA-256 digests, download sizes, and
//! executable paths for all 13 managed CLI providers:
//! `codex`, `claude`, `grok`, `opencode`, `antigravity`, `cursor`, `cline`,
//! `kimi`, `devin`, `copilot`, `mistral`, `pi`, `muse`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use crate::brand::{BrandConfigPaths, BrandEnvResolver};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};

const NATIVE_RUNTIME_LOCK_JSON: &str = include_str!("../../assets/native-runtime.lock.json");

pub const INSTALL_RECORD_FILE: &str = "openbot-install.json";

/// All 13 managed downloadable runtime provider IDs in OpenBot order.
pub const MANAGED_RUNTIME_PROVIDER_IDS: &[&str] = &[
    "codex",
    "claude",
    "grok",
    "opencode",
    "antigravity",
    "cursor",
    "cline",
    "pi",
    "muse",
    "kimi",
    "devin",
    "copilot",
    "mistral",
];

/// Supported platform/architecture target triples matching `native-runtime.lock.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuntimeDownloadTarget {
    DarwinArm64,
    DarwinX64,
    LinuxX64,
    LinuxArm64,
    Win32X64,
}

impl RuntimeDownloadTarget {
    pub fn current() -> Option<Self> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            Some(Self::DarwinArm64)
        }
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        {
            Some(Self::DarwinX64)
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            Some(Self::LinuxX64)
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            Some(Self::LinuxArm64)
        }
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            Some(Self::Win32X64)
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "macos", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64"),
        )))]
        {
            None
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DarwinArm64 => "darwin-arm64",
            Self::DarwinX64 => "darwin-x64",
            Self::LinuxX64 => "linux-x64",
            Self::LinuxArm64 => "linux-arm64",
            Self::Win32X64 => "win32-x64",
        }
    }

    pub fn is_windows(self) -> bool {
        matches!(self, Self::Win32X64)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeArchiveFormat {
    TarGz,
    Zip,
    DirectBinary,
}

/// Resolved downloadable runtime artifact specification for a specific provider & platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedRuntimeSpec {
    pub provider_id: String,
    pub version: String,
    pub target: RuntimeDownloadTarget,
    pub download_url: String,
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha512: Option<String>,
    pub download_bytes: u64,
    pub installed_bytes: u64,
    pub executable_name: String,
    pub archive_format: RuntimeArchiveFormat,
    /// Optional archive root directory to promote into `bin/` (e.g. `dist-package`, `kimi`, `package`).
    pub archive_root_hint: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeInstallPhase {
    NotInstalled,
    Downloading,
    Verifying,
    Installing,
    Ready,
    Failed,
}

/// Live progress snapshot emitted during a streaming runtime download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeDownloadProgress {
    pub provider_id: String,
    pub phase: RuntimeInstallPhase,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: u8,
}

/// Probed runtime state for a single provider (managed copy + system CLI fallback).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRuntimeProbeState {
    pub provider_id: String,
    /// True when the provider uses a downloadable managed runtime from `native-runtime.lock.json`.
    pub requires_download: bool,
    pub phase: RuntimeInstallPhase,
    pub installed_version: Option<String>,
    pub locked_version: Option<String>,
    pub available_version: Option<String>,
    pub has_update: bool,
    pub executable_path: Option<PathBuf>,
    pub is_managed_copy: bool,
    pub managed_size_bytes: u64,
    pub download_bytes: u64,
    pub progress_percent: u8,
    pub downloaded_bytes: u64,
    pub error: Option<String>,
}

impl ProviderRuntimeProbeState {
    pub fn is_ready(&self) -> bool {
        !self.requires_download || self.phase == RuntimeInstallPhase::Ready
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InstallRecord {
    provider_id: String,
    version: String,
    target: String,
    executable: String,
    installed_at_ms: i64,
}

/// Returns `true` if `provider_id` has a managed downloadable runtime entry in `native-runtime.lock.json`.
pub fn is_managed_runtime_provider(provider_id: &str) -> bool {
    let id = provider_id.trim().to_ascii_lowercase();
    MANAGED_RUNTIME_PROVIDER_IDS.iter().any(|&p| p == id)
}

/// Parses `native-runtime.lock.json` and resolves the exact download specification for `provider_id`.
pub fn resolve_managed_runtime_spec(
    provider_id: &str,
    target: RuntimeDownloadTarget,
) -> Option<ManagedRuntimeSpec> {
    let root: serde_json::Value = serde_json::from_str(NATIVE_RUNTIME_LOCK_JSON).ok()?;
    resolve_managed_runtime_spec_from_value(&root, provider_id, target)
}

fn resolve_managed_runtime_spec_from_value(
    root: &serde_json::Value,
    provider_id: &str,
    target: RuntimeDownloadTarget,
) -> Option<ManagedRuntimeSpec> {
    let id = provider_id.trim().to_ascii_lowercase();
    let entry = root.get(&id)?.as_object()?;
    let version = entry.get("version")?.as_str()?.trim().to_string();
    let artifacts = entry.get("artifacts")?.as_object()?;
    let art = artifacts.get(target.as_str())?.as_object()?;

    let download_url = if let Some(direct_url) = art
        .get("url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        direct_url.to_string()
    } else {
        let asset = art.get("asset").and_then(|v| v.as_str()).unwrap_or("");
        match id.as_str() {
            "codex" => {
                let repo = entry.get("repository")?.as_str()?.trim_end_matches('/');
                let tag = entry.get("tag")?.as_str()?;
                format!("{repo}/releases/download/{tag}/{asset}")
            }
            "claude" | "opencode" | "cline" => {
                let registry = entry.get("registry")?.as_str()?.trim_end_matches('/');
                let pkg = art.get("package")?.as_str()?;
                format!("{registry}/{pkg}/-/{asset}")
            }
            "grok" => {
                let dist = entry.get("distribution")?.as_str()?.trim_end_matches('/');
                format!("{dist}/{asset}")
            }
            "cursor" => {
                let dist = entry.get("distribution")?.as_str()?.trim_end_matches('/');
                let plat_dir = art.get("platformDirectory")?.as_str()?;
                let arch = art.get("architecture")?.as_str()?;
                format!("{dist}/{version}/{plat_dir}/{arch}/{asset}")
            }
            "kimi" => {
                let repo = entry.get("repository")?.as_str()?.trim_end_matches('/');
                let tag = entry
                    .get("tag")
                    .and_then(|v| v.as_str())
                    .unwrap_or(version.as_str());
                format!("{repo}/releases/download/{tag}/{asset}")
            }
            _ => return None,
        }
    };

    let sha256 = art
        .get("assetSha256")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let download_bytes = art
        .get("downloadBytes")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let installed_bytes = art
        .get("installedBytes")
        .and_then(|v| v.as_u64())
        .unwrap_or(download_bytes);
    let raw_exec = art
        .get("executable")
        .and_then(|v| v.as_str())
        .unwrap_or(&id);
    let executable_name = Path::new(raw_exec)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(raw_exec)
        .to_string();

    let url_lower = download_url.to_ascii_lowercase();
    let archive_format = if url_lower.ends_with(".tar.gz") || url_lower.ends_with(".tgz") {
        RuntimeArchiveFormat::TarGz
    } else if url_lower.ends_with(".zip") {
        RuntimeArchiveFormat::Zip
    } else {
        RuntimeArchiveFormat::DirectBinary
    };

    let archive_root_hint = match id.as_str() {
        "claude" | "opencode" | "cline" => Some("package".to_string()),
        "cursor" => Some("dist-package".to_string()),
        "kimi" => Some("kimi".to_string()),
        _ => None,
    };

    Some(ManagedRuntimeSpec {
        provider_id: id,
        version,
        target,
        download_url,
        sha256,
        sha512: None,
        download_bytes,
        installed_bytes,
        executable_name,
        archive_format,
        archive_root_hint,
    })
}

/// Returns the managed runtime root directory under `data_dir` (`<data_dir>/provider-runtimes`).
pub fn managed_runtimes_root(data_dir: &Path) -> PathBuf {
    data_dir.join("provider-runtimes")
}

/// Returns candidate external runtime directories (`FABUSHI_*` / `~/.fabushi` first,
/// followed by read-only legacy `OPENBOT_*` / `~/.openbot` and OS paths) so runtimes
/// already downloaded on this machine are reused without redundant downloads.
fn external_openbot_runtime_roots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for suffix in ["USER_DATA", "DATA_DIR"] {
        if let Some(resolved) = BrandEnvResolver::resolve(suffix) {
            out.push(PathBuf::from(resolved.value.trim()).join("provider-runtimes"));
        }
    }
    if let Some(brand_paths) = BrandConfigPaths::detect() {
        out.push(brand_paths.primary_config_dir().join("provider-runtimes"));
        for (_, legacy_dir) in brand_paths.legacy_dirs() {
            out.push(legacy_dir.join("provider-runtimes"));
        }
        let h = brand_paths.home_dir().to_path_buf();
        #[cfg(target_os = "macos")]
        {
            out.push(
                h.join("Library")
                    .join("Application Support")
                    .join("Fabushi")
                    .join("provider-runtimes"),
            );
            out.push(
                h.join("Library")
                    .join("Application Support")
                    .join("OpenBot")
                    .join("provider-runtimes"),
            );
            out.push(
                h.join("Library")
                    .join("Application Support")
                    .join("openbot")
                    .join("provider-runtimes"),
            );
        }
        #[cfg(target_os = "windows")]
        {
            if let Some(appdata) = std::env::var_os("APPDATA").filter(|s| !s.is_empty()) {
                out.push(
                    PathBuf::from(&appdata)
                        .join("Fabushi")
                        .join("provider-runtimes"),
                );
                out.push(
                    PathBuf::from(appdata)
                        .join("OpenBot")
                        .join("provider-runtimes"),
                );
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            out.push(h.join(".config").join("Fabushi").join("provider-runtimes"));
            out.push(h.join(".config").join("OpenBot").join("provider-runtimes"));
            out.push(
                h.join(".local")
                    .join("share")
                    .join("OpenBot")
                    .join("provider-runtimes"),
            );
        }
    }
    out
}

/// Compares two version strings (`"0.169.0"` vs `"0.170.0"`), returning `true` if `installed`
/// is strictly older than `candidate`.
pub fn is_older_version(installed: &str, candidate: &str) -> bool {
    let parse_nums = |s: &str| -> Vec<u64> {
        let trimmed = s.trim().trim_start_matches(['v', 'V']);
        let main = trimmed.split(['-', '+']).next().unwrap_or(trimmed);
        main.split('.')
            .filter_map(|part| part.trim().parse::<u64>().ok())
            .collect()
    };
    let a = parse_nums(installed);
    let b = parse_nums(candidate);
    if a.is_empty() || b.is_empty() {
        return installed.trim() != candidate.trim();
    }
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let av = *a.get(i).unwrap_or(&0);
        let bv = *b.get(i).unwrap_or(&0);
        if av != bv {
            return av < bv;
        }
    }
    false
}

/// Extracts a clean semver-like version string from CLI `--version` stdout/stderr.
pub fn parse_cli_version_output(raw: &str) -> Option<String> {
    for line in raw.lines() {
        for token in line.split_whitespace() {
            let clean =
                token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-');
            let stripped = clean.trim_start_matches(['v', 'V']);
            let parts: Vec<&str> = stripped.split('.').collect();
            if parts.len() >= 2
                && parts[0].chars().all(|c| c.is_ascii_digit())
                && !parts[0].is_empty()
                && parts[1].chars().take_while(|c| c.is_ascii_digit()).count() > 0
            {
                return Some(stripped.to_string());
            }
        }
    }
    None
}

fn cli_binary_candidates(provider_id: &str) -> &'static [&'static str] {
    match provider_id {
        "codex" => &["codex"],
        "claude" => &["claude"],
        "grok" => &["grok"],
        "opencode" => &["opencode"],
        "antigravity" => &["antigravity", "agy", "gemini"],
        "cursor" => &["cursor-agent", "agent"],
        "cline" => &["cline"],
        "kimi" => &["kimi"],
        "devin" => &["devin"],
        "copilot" => &["copilot", "github-copilot-cli"],
        "mistral" => &["vibe-acp", "vibe", "mistral"],
        "pi" => &["pi"],
        "muse" => &["muse"],
        "hermes" => &["hermes"],
        _ => &[],
    }
}

fn find_executable_in_dir(dir: &Path, expected_name: &str) -> Option<PathBuf> {
    let direct_candidates = [
        dir.join("bin").join(expected_name),
        dir.join(expected_name),
        dir.join("package").join("bin").join(expected_name),
        dir.join("package").join(expected_name),
    ];
    for c in direct_candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    None
}

fn find_managed_install_in_root(
    runtimes_root: &Path,
    provider_id: &str,
    target: RuntimeDownloadTarget,
    expected_exec: &str,
) -> Option<(PathBuf, Option<String>, PathBuf)> {
    let provider_dir = runtimes_root.join(provider_id);
    if !provider_dir.is_dir() {
        return None;
    }

    // Check `<root>/<provider>/<target>/<version>/` and `<root>/<provider>/<version>/`
    let mut search_bases = vec![provider_dir.join(target.as_str()), provider_dir.clone()];
    let mut best: Option<(String, PathBuf, PathBuf)> = None;

    for base in search_bases.drain(..) {
        if let Some(exec) = find_executable_in_dir(&base, expected_exec) {
            let ver = read_version_from_install_dir(&base);
            return Some((exec, ver, base));
        }
        let Ok(entries) = fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if let Some(exec) = find_executable_in_dir(&path, expected_exec) {
                let ver = read_version_from_install_dir(&path).unwrap_or_else(|| name.clone());
                let is_better = best
                    .as_ref()
                    .is_none_or(|(prev_ver, _, _)| is_older_version(prev_ver, &ver));
                if is_better {
                    best = Some((ver, exec, path));
                }
            }
        }
    }

    best.map(|(ver, exec, dir)| (exec, Some(ver), dir))
}

fn read_version_from_install_dir(dir: &Path) -> Option<String> {
    let record_path = dir.join(INSTALL_RECORD_FILE);
    if let Ok(raw) = fs::read_to_string(&record_path) {
        if let Ok(rec) = serde_json::from_str::<InstallRecord>(&raw) {
            if !rec.version.trim().is_empty() {
                return Some(rec.version);
            }
        }
        // OpenBot's own `openbot-install.json` writes `{ schemaVersion, version, ... }` without our extra fields.
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(ver) = val.get("version").and_then(|v| v.as_str()) {
                if !ver.trim().is_empty() {
                    return Some(ver.trim().to_string());
                }
            }
        }
    }
    for manifest_name in [
        "codex-package.json",
        "claude-package.json",
        "grok-package.json",
        "opencode-package.json",
        "cursor-package.json",
        "cline-package.json",
        "kimi-package.json",
        "package.json",
    ] {
        let p = dir.join(manifest_name);
        if let Ok(raw) = fs::read_to_string(&p) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(ver) = val.get("version").and_then(|v| v.as_str()) {
                    if !ver.trim().is_empty() {
                        return Some(ver.trim().to_string());
                    }
                }
            }
        }
    }
    None
}

fn run_command_with_timeout(
    program: &Path,
    args: &[&str],
    timeout: Duration,
) -> Option<std::process::Output> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn cached_login_shell_path_dirs() -> Vec<PathBuf> {
    crate::drivers::probe::default_search_dirs()
}

fn configured_cli_path_override(provider_id: &str) -> Option<PathBuf> {
    let suffix = format!("{}_PATH", provider_id.trim().to_ascii_uppercase());
    BrandEnvResolver::resolve(&suffix)
        .map(|resolved| PathBuf::from(resolved.value.trim()))
        .filter(|p| p.is_file())
}

mod part_2;
use part_2::fetch_github_release_spec;
use part_2::fetch_json_with_ua;
use part_2::fetch_npm_artifact_spec;
use part_2::is_semver_triplet;
use part_2::sha256_file_hex;
use part_2::stage_downloaded_artifact;
pub use part_2::*;
mod part_3;
pub use part_3::*;
