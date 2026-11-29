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
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};

const NATIVE_RUNTIME_LOCK_JSON: &str = include_str!("../assets/native-runtime.lock.json");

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

/// Returns candidate external OpenBot runtime directories so runtimes already downloaded by
/// OpenBot on this machine are reused without redundant downloads.
fn external_openbot_runtime_roots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for env_key in ["OPENBOT_USER_DATA", "OPENBOT_DATA_DIR"] {
        if let Some(dir) = std::env::var_os(env_key).filter(|s| !s.is_empty()) {
            out.push(PathBuf::from(dir).join("provider-runtimes"));
        }
    }
    let home = std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()))
        .map(PathBuf::from);
    if let Some(h) = home {
        #[cfg(target_os = "macos")]
        {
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
                out.push(PathBuf::from(appdata).join("OpenBot").join("provider-runtimes"));
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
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
            let clean = token.trim_matches(|c: char| {
                !c.is_ascii_alphanumeric() && c != '.' && c != '-'
            });
            let stripped = clean.trim_start_matches(['v', 'V']);
            let parts: Vec<&str> = stripped.split('.').collect();
            if parts.len() >= 2
                && parts[0].chars().all(|c| c.is_ascii_digit())
                && !parts[0].is_empty()
                && parts[1]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .count()
                    > 0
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
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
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

#[cfg(unix)]
fn cached_login_shell_path_dirs() -> Vec<PathBuf> {
    if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return Vec::new();
    }
    static CACHE: OnceLock<Mutex<Option<(Instant, Vec<PathBuf>)>>> = OnceLock::new();
    let lock = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        if let Some((fetched_at, ref dirs)) = *guard {
            if fetched_at.elapsed() < Duration::from_secs(60) {
                return dirs.clone();
            }
        }
    }

    let preferred = std::env::var("SHELL").ok().unwrap_or_default();
    let preferred_trim = preferred.trim();
    let (shell_bin, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        let base = Path::new(preferred_trim)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if preferred_trim.starts_with('/')
            && matches!(base, "bash" | "fish" | "ksh" | "sh" | "zsh")
        {
            if base == "sh" {
                (preferred_trim, &["-lc", "printf %s \"$PATH\""])
            } else {
                (preferred_trim, &["-lic", "printf %s \"$PATH\""])
            }
        } else {
            ("/bin/zsh", &["-lic", "printf %s \"$PATH\""])
        }
    } else if !preferred_trim.is_empty() && preferred_trim.starts_with('/') {
        if preferred_trim.ends_with("/sh") {
            (preferred_trim, &["-lc", "printf %s \"$PATH\""])
        } else {
            (preferred_trim, &["-lic", "printf %s \"$PATH\""])
        }
    } else {
        ("/bin/sh", &["-lc", "printf %s \"$PATH\""])
    };

    let mut dirs = Vec::new();
    if let Some(out) = run_command_with_timeout(Path::new(shell_bin), args, Duration::from_secs(3)) {
        if out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Some(last_line) = stdout.lines().rev().find(|l| !l.trim().is_empty()) {
                for p in std::env::split_paths(last_line.trim()) {
                    if p.is_absolute() && !dirs.contains(&p) {
                        dirs.push(p);
                    }
                }
            }
        }
    }

    if let Ok(mut guard) = lock.lock() {
        *guard = Some((Instant::now(), dirs.clone()));
    }
    dirs
}

#[cfg(not(unix))]
fn cached_login_shell_path_dirs() -> Vec<PathBuf> {
    Vec::new()
}

fn configured_cli_path_override(provider_id: &str) -> Option<PathBuf> {
    let key = format!("OPENBOT_{}_PATH", provider_id.trim().to_ascii_uppercase());
    std::env::var_os(key)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_file())
}

fn provider_fallback_paths(provider_id: &str, names: &[&str], home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    #[cfg(not(target_os = "windows"))]
    {
        for &name in names {
            out.push(home.join(".local").join("bin").join(name));
        }
        match provider_id {
            "claude" => out.push(home.join(".claude").join("local").join("claude")),
            "opencode" => out.push(home.join(".opencode").join("bin").join("opencode")),
            "grok" => out.push(home.join(".grok").join("bin").join("grok")),
            "kimi" => out.push(home.join(".kimi-code").join("bin").join("kimi")),
            _ => {}
        }
        let mut extra_dirs = vec![
            home.join(".npm-global").join("bin"),
            home.join(".volta").join("bin"),
            home.join(".bun").join("bin"),
            if cfg!(target_os = "macos") {
                home.join("Library").join("pnpm")
            } else {
                home.join(".local").join("share").join("pnpm")
            },
            home.join(".local").join("share").join("mise").join("shims"),
            home.join(".asdf").join("shims"),
            home.join(".cargo").join("bin"),
        ];
        // Also inspect `~/.nvm/versions/node/*/bin` (newest node version first)
        let nvm_versions = home.join(".nvm").join("versions").join("node");
        if let Ok(entries) = fs::read_dir(&nvm_versions) {
            let mut node_dirs: Vec<(String, PathBuf)> = entries
                .flatten()
                .filter_map(|e| {
                    let p = e.path().join("bin");
                    p.is_dir().then(|| (e.file_name().to_string_lossy().to_string(), p))
                })
                .collect();
            node_dirs.sort_by(|a, b| b.0.cmp(&a.0));
            for (_, bin_dir) in node_dirs.into_iter().take(4) {
                extra_dirs.push(bin_dir);
            }
        }
        extra_dirs.push(PathBuf::from("/opt/homebrew/bin"));
        extra_dirs.push(PathBuf::from("/usr/local/bin"));
        extra_dirs.push(PathBuf::from("/usr/bin"));
        for dir in extra_dirs {
            for &name in names {
                out.push(dir.join(name));
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var_os("APPDATA")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let local_appdata = std::env::var_os("LOCALAPPDATA")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        match provider_id {
            "codex" => {
                if let Some(ref la) = local_appdata {
                    out.push(la.join("Programs").join("OpenAI").join("Codex").join("bin").join("codex.exe"));
                }
            }
            "claude" => {
                if let Some(ref la) = local_appdata {
                    out.push(la.join("Microsoft").join("WinGet").join("Links").join("claude.exe"));
                }
            }
            "cursor" => {
                if let Some(ref la) = local_appdata {
                    out.push(la.join("cursor-agent").join("cursor-agent.cmd"));
                }
            }
            "grok" => {
                out.push(home.join(".grok").join("bin").join("grok.exe"));
                if let Some(ref la) = local_appdata {
                    out.push(la.join("Microsoft").join("WinGet").join("Links").join("grok.exe"));
                }
            }
            "opencode" => {
                out.push(home.join(".opencode").join("bin").join("opencode.exe"));
                if let Some(ref la) = local_appdata {
                    out.push(la.join("Microsoft").join("WinGet").join("Links").join("opencode.exe"));
                }
            }
            "kimi" => {
                out.push(home.join(".kimi-code").join("bin").join("kimi.exe"));
            }
            _ => {}
        }
        for &name in names {
            if let Some(ref ad) = appdata {
                out.push(ad.join("npm").join(format!("{name}.cmd")));
            }
            out.push(home.join(".local").join("bin").join(format!("{name}.exe")));
            out.push(home.join(".bun").join("bin").join(format!("{name}.exe")));
            out.push(home.join(".bun").join("bin").join(format!("{name}.cmd")));
            if let Some(ref la) = local_appdata {
                out.push(la.join("pnpm").join(format!("{name}.exe")));
                out.push(la.join("pnpm").join(format!("{name}.cmd")));
            }
        }
    }
    out
}

fn find_in_system_path(provider_id: &str, names: &[&str]) -> Option<PathBuf> {
    if let Some(override_path) = configured_cli_path_override(provider_id) {
        return Some(override_path);
    }

    let mut search_dirs: Vec<PathBuf> = cached_login_shell_path_dirs();
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if !search_dirs.contains(&dir) {
                search_dirs.push(dir);
            }
        }
    }

    for dir in &search_dirs {
        for &name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
            #[cfg(target_os = "windows")]
            {
                for ext in ["exe", "cmd", "bat"] {
                    let win_cand = dir.join(format!("{name}.{ext}"));
                    if win_cand.is_file() {
                        return Some(win_cand);
                    }
                }
            }
        }
    }

    let home = std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()))
        .map(PathBuf::from);
    if let Some(h) = home {
        for candidate in provider_fallback_paths(provider_id, names, &h) {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolves the best available CLI executable for `provider_id` (own managed copy ->
/// OpenBot managed copy -> `OPENBOT_<PROVIDER>_PATH` -> login shell PATH -> OS fallback paths).
pub fn find_provider_cli_executable(data_dir: &Path, provider_id: &str) -> Option<PathBuf> {
    let id = provider_id.trim().to_ascii_lowercase();
    let target = RuntimeDownloadTarget::current();
    let spec = target.and_then(|t| resolve_managed_runtime_spec(&id, t));
    let expected_exec = spec
        .as_ref()
        .map(|s| s.executable_name.as_str())
        .unwrap_or(id.as_str());

    if let Some(override_path) = configured_cli_path_override(&id) {
        return Some(override_path);
    }

    let own_root = managed_runtimes_root(data_dir);
    if let Some((exec, _, _)) =
        target.and_then(|t| find_managed_install_in_root(&own_root, &id, t, expected_exec))
    {
        return Some(exec);
    }

    if let Some((exec, _, _)) = target.and_then(|t| {
        external_openbot_runtime_roots()
            .into_iter()
            .find_map(|root| find_managed_install_in_root(&root, &id, t, expected_exec))
    }) {
        return Some(exec);
    }

    find_in_system_path(&id, cli_binary_candidates(&id))
}

fn probe_cli_version_sync(exec: &Path) -> Option<String> {
    let output = run_command_with_timeout(exec, &["--version"], Duration::from_secs(4))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    parse_cli_version_output(&combined)
}

fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            if let Ok(entries) = fs::read_dir(&cur) {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        }
    }
    total
}

/// Probes a single provider's runtime installation status (managed copy, OpenBot copy, or system PATH).
pub fn probe_provider_runtime(
    data_dir: &Path,
    provider_id: &str,
) -> ProviderRuntimeProbeState {
    let id = provider_id.trim().to_ascii_lowercase();
    let requires_download = is_managed_runtime_provider(&id);
    let target = RuntimeDownloadTarget::current();
    let spec = target.and_then(|t| resolve_managed_runtime_spec(&id, t));
    let locked_version = spec.as_ref().map(|s| s.version.clone());
    let download_bytes = spec.as_ref().map(|s| s.download_bytes).unwrap_or(0);

    if !requires_download {
        return ProviderRuntimeProbeState {
            provider_id: id,
            requires_download: false,
            phase: RuntimeInstallPhase::Ready,
            installed_version: None,
            locked_version: None,
            available_version: None,
            has_update: false,
            executable_path: None,
            is_managed_copy: false,
            managed_size_bytes: 0,
            download_bytes: 0,
            progress_percent: 100,
            downloaded_bytes: 0,
            error: None,
        };
    }

    let expected_exec = spec
        .as_ref()
        .map(|s| s.executable_name.as_str())
        .unwrap_or(id.as_str());

    // 1. Check our own managed runtime copy under `<data_dir>/provider-runtimes/<id>`
    let own_root = managed_runtimes_root(data_dir);
    let own_hit = target.and_then(|t| find_managed_install_in_root(&own_root, &id, t, expected_exec));

    // 2. Check existing OpenBot managed copy (reuse without re-downloading)
    let openbot_hit = if own_hit.is_none() {
        target.and_then(|t| {
            external_openbot_runtime_roots()
                .into_iter()
                .find_map(|root| find_managed_install_in_root(&root, &id, t, expected_exec))
        })
    } else {
        None
    };

    // 3. Check system PATH (including login shell PATH and full OpenBot fallback locations)
    let sys_hit = if own_hit.is_none() && openbot_hit.is_none() {
        find_in_system_path(&id, cli_binary_candidates(&id))
    } else {
        None
    };

    let (exec_path, mut version, is_managed_copy, managed_size_bytes) =
        if let Some((exec, ver, install_dir)) = own_hit {
            let sz = dir_size_bytes(&install_dir);
            (Some(exec), ver, true, sz)
        } else if let Some((exec, ver, _install_dir)) = openbot_hit {
            (Some(exec), ver, false, 0)
        } else if let Some(exec) = sys_hit {
            (Some(exec), None, false, 0)
        } else {
            (None, None, false, 0)
        };

    if version.is_none() {
        if let Some(ref exec) = exec_path {
            version = probe_cli_version_sync(exec);
        }
    }

    let phase = if exec_path.is_some() {
        RuntimeInstallPhase::Ready
    } else {
        RuntimeInstallPhase::NotInstalled
    };

    let has_update = match (version.as_deref(), locked_version.as_deref()) {
        (Some(inst), Some(locked)) => is_older_version(inst, locked),
        _ => false,
    };
    let available_version = if has_update {
        locked_version.clone()
    } else {
        None
    };

    ProviderRuntimeProbeState {
        provider_id: id,
        requires_download: true,
        phase,
        installed_version: version,
        locked_version,
        available_version,
        has_update,
        executable_path: exec_path,
        is_managed_copy,
        managed_size_bytes,
        download_bytes,
        progress_percent: if phase == RuntimeInstallPhase::Ready {
            100
        } else {
            0
        },
        downloaded_bytes: 0,
        error: None,
    }
}

/// Probes all 13 managed OpenBot runtime providers in a single pass.
pub fn probe_all_provider_runtimes(
    data_dir: &Path,
) -> BTreeMap<String, ProviderRuntimeProbeState> {
    let mut out = BTreeMap::new();
    for &id in MANAGED_RUNTIME_PROVIDER_IDS {
        out.insert(id.to_string(), probe_provider_runtime(data_dir, id));
    }
    out
}

fn validate_safe_relative_path(rel: &Path) -> Result<(), String> {
    if rel.is_absolute() {
        return Err(format!("Unsafe absolute archive path: {}", rel.display()));
    }
    for comp in rel.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("Unsafe archive traversal path: {}", rel.display()));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    Ok(())
}

fn extract_tar_gz_safe(archive_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let file = File::open(archive_path).map_err(|e| format!("Failed to open tar.gz archive: {e}"))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(gz);
    let entries = archive
        .entries()
        .map_err(|e| format!("Failed reading tar.gz entries: {e}"))?;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("Corrupt tar.gz entry: {e}"))?;
        let rel = entry
            .path()
            .map_err(|e| format!("Invalid tar.gz entry path: {e}"))?
            .into_owned();
        validate_safe_relative_path(&rel)?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            // Validate symlink targets stay inside archive root
            if let Ok(Some(link_target)) = entry.link_name() {
                if link_target.is_absolute() {
                    return Err(format!(
                        "Unsafe absolute symlink in archive: {}",
                        link_target.display()
                    ));
                }
            }
        }
        let target = dest_dir.join(&rel);
        if entry_type.is_dir() {
            fs::create_dir_all(&target).map_err(|e| format!("mkdir failed: {e}"))?;
        } else if entry_type.is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("mkdir parent failed: {e}"))?;
            }
            entry
                .unpack(&target)
                .map_err(|e| format!("Failed unpacking {}: {e}", rel.display()))?;
        }
    }
    Ok(())
}

fn extract_zip_safe(archive_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let file = File::open(archive_path).map_err(|e| format!("Failed to open zip archive: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Failed reading zip archive: {e}"))?;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Corrupt zip entry #{i}: {e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err("Unsafe zip entry path traversal detected".to_string());
        };
        validate_safe_relative_path(&rel)?;
        let target = dest_dir.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|e| format!("mkdir failed: {e}"))?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("mkdir parent failed: {e}"))?;
            }
            let mut out = File::create(&target).map_err(|e| format!("create file failed: {e}"))?;
            std::io::copy(&mut entry, &mut out)
                .map_err(|e| format!("Failed extracting {}: {e}", rel.display()))?;
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
            }
        }
    }
    Ok(())
}

fn ensure_executable_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o755);
            let _ = fs::set_permissions(path, perms);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn stage_downloaded_artifact(
    downloaded_file: &Path,
    staging_dir: &Path,
    spec: &ManagedRuntimeSpec,
) -> Result<PathBuf, String> {
    fs::create_dir_all(staging_dir).map_err(|e| format!("Failed creating staging dir: {e}"))?;
    match spec.archive_format {
        RuntimeArchiveFormat::DirectBinary => {
            let bin_dir = staging_dir.join("bin");
            fs::create_dir_all(&bin_dir).map_err(|e| format!("Failed creating bin dir: {e}"))?;
            let dest = bin_dir.join(&spec.executable_name);
            fs::copy(downloaded_file, &dest)
                .map_err(|e| format!("Failed staging binary: {e}"))?;
            ensure_executable_permissions(&dest);
            Ok(dest)
        }
        RuntimeArchiveFormat::TarGz => {
            extract_tar_gz_safe(downloaded_file, staging_dir)?;
            locate_and_normalize_staged_executable(staging_dir, spec)
        }
        RuntimeArchiveFormat::Zip => {
            extract_zip_safe(downloaded_file, staging_dir)?;
            locate_and_normalize_staged_executable(staging_dir, spec)
        }
    }
}

fn locate_and_normalize_staged_executable(
    staging_dir: &Path,
    spec: &ManagedRuntimeSpec,
) -> Result<PathBuf, String> {
    // Promote archive root hints (`dist-package`, `kimi`, `package`) into standard `bin/` layout.
    if let Some(ref hint) = spec.archive_root_hint {
        let hint_dir = staging_dir.join(hint);
        if hint_dir.is_dir() {
            if hint == "package" {
                let pkg_exec = hint_dir
                    .join("bin")
                    .join(&spec.executable_name)
                    .is_file()
                    .then(|| hint_dir.join("bin").join(&spec.executable_name))
                    .or_else(|| {
                        let direct = hint_dir.join(&spec.executable_name);
                        direct.is_file().then_some(direct)
                    });
                if let Some(src_exec) = pkg_exec {
                    let bin_dir = staging_dir.join("bin");
                    fs::create_dir_all(&bin_dir)
                        .map_err(|e| format!("Failed creating bin dir: {e}"))?;
                    let dst = bin_dir.join(&spec.executable_name);
                    fs::copy(&src_exec, &dst)
                        .map_err(|e| format!("Failed copying package binary: {e}"))?;
                    ensure_executable_permissions(&dst);
                    return Ok(dst);
                }
            } else {
                let bin_dir = staging_dir.join("bin");
                if !bin_dir.exists() {
                    let _ = fs::rename(&hint_dir, &bin_dir);
                }
            }
        }
    }

    if let Some(found) = find_executable_in_dir(staging_dir, &spec.executable_name) {
        ensure_executable_permissions(&found);
        return Ok(found);
    }

    // Recursive fallback search for executable filename inside staging_dir.
    let mut stack = vec![staging_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n == spec.executable_name)
            {
                let bin_dir = staging_dir.join("bin");
                let _ = fs::create_dir_all(&bin_dir);
                let dst = bin_dir.join(&spec.executable_name);
                if p != dst {
                    let _ = fs::copy(&p, &dst);
                }
                ensure_executable_permissions(&dst);
                return Ok(dst);
            } else if p.is_dir() {
                stack.push(p);
            }
        }
    }

    Err(format!(
        "Downloaded {} archive did not contain expected executable '{}'",
        spec.provider_id, spec.executable_name
    ))
}

fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("Failed opening file for sha256: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("Failed reading file for sha256: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn parse_npm_sha512_hex(integrity: &str) -> Option<String> {
    let b64 = integrity.trim().strip_prefix("sha512-")?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    (bytes.len() == 64).then(|| hex::encode(bytes))
}

fn is_semver_triplet(s: &str) -> bool {
    let parts: Vec<&str> = s.trim().split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

async fn fetch_json_with_ua(
    http: &reqwest::Client,
    url: &str,
    extra_accept: Option<&str>,
) -> Option<serde_json::Value> {
    let mut req = http
        .get(url)
        .header(reqwest::header::USER_AGENT, "OpenBot-runtime-installer");
    if let Some(acc) = extra_accept {
        req = req.header(reqwest::header::ACCEPT, acc);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<serde_json::Value>().await.ok()
}

async fn fetch_npm_artifact_spec(
    http: &reqwest::Client,
    registry: &str,
    package_name: &str,
    version_tag: &str,
    pinned: &ManagedRuntimeSpec,
    display_version_override: Option<String>,
) -> Option<ManagedRuntimeSpec> {
    let manifest_url = format!("{}/{}/{}", registry.trim_end_matches('/'), package_name, version_tag);
    let manifest = fetch_json_with_ua(http, &manifest_url, None).await?;
    let pkg_version = manifest.get("version").and_then(|v| v.as_str())?.trim().to_string();
    if !is_semver_triplet(&pkg_version) {
        return None;
    }
    let dist = manifest.get("dist")?.as_object()?;
    let tarball = dist.get("tarball").and_then(|v| v.as_str())?.trim().to_string();
    let expected_prefix = format!("{}/{}/-/", registry.trim_end_matches('/'), package_name);
    if !tarball.starts_with(&expected_prefix) {
        return None;
    }
    let sha512 = dist
        .get("integrity")
        .and_then(|v| v.as_str())
        .and_then(parse_npm_sha512_hex)?;
    let mut spec = pinned.clone();
    spec.version = display_version_override.unwrap_or(pkg_version);
    spec.download_url = tarball;
    spec.sha256 = None;
    spec.sha512 = Some(sha512);
    Some(spec)
}

async fn fetch_github_release_spec(
    http: &reqwest::Client,
    repo_slug: &str,
    tag_prefix: &str,
    asset_name_fn: impl FnOnce(&str) -> String,
    pinned: &ManagedRuntimeSpec,
) -> Option<ManagedRuntimeSpec> {
    let url = format!("https://api.github.com/repos/{repo_slug}/releases/latest");
    let release = fetch_json_with_ua(http, &url, Some("application/vnd.github+json")).await?;
    let tag = release.get("tag_name").and_then(|v| v.as_str())?.trim();
    let version = tag.strip_prefix(tag_prefix)?;
    if !is_semver_triplet(version) {
        return None;
    }
    let asset_name = asset_name_fn(version);
    let assets = release.get("assets")?.as_array()?;
    let asset = assets
        .iter()
        .find(|entry| entry.get("name").and_then(|v| v.as_str()) == Some(asset_name.as_str()))?;
    let digest_str = asset.get("digest").and_then(|v| v.as_str())?;
    let sha256 = digest_str.strip_prefix("sha256:")?.trim().to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let size = asset.get("size").and_then(|v| v.as_u64()).filter(|&s| s > 0)?;
    let mut spec = pinned.clone();
    spec.version = version.to_string();
    spec.download_url = format!(
        "https://github.com/{repo_slug}/releases/download/{tag}/{asset_name}"
    );
    spec.sha256 = Some(sha256);
    spec.sha512 = None;
    spec.download_bytes = size;
    Some(spec)
}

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
    let art = entry.get("artifacts")?.as_object()?.get(target.as_str())?.as_object()?;

    let http = magpie_gateway::build_proxy_aware_http_client(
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
            let sdk_ver = sdk.get("version").and_then(|v| v.as_str())?.trim().to_string();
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
            let ver = umbrella.get("version").and_then(|v| v.as_str())?.trim().to_string();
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
                .header(reqwest::header::USER_AGENT, "OpenBot-runtime-installer")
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
            let manifest =
                fetch_json_with_ua(&http, "https://static.devin.ai/cli/current/manifest.json", None)
                    .await?;
            let ver = manifest.get("version").and_then(|v| v.as_str())?.trim().to_string();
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
            let sha256 = asset.get("sha256").and_then(|v| v.as_str())?.trim().to_ascii_lowercase();
            let url = asset.get("url").and_then(|v| v.as_str())?.trim().to_string();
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
    let target = RuntimeDownloadTarget::current()
        .ok_or_else(|| "This platform/architecture is not supported for managed runtime downloads".to_string())?;
    let pinned = resolve_managed_runtime_spec(provider_id, target)
        .ok_or_else(|| format!("No downloadable runtime manifest entry for provider '{provider_id}'"))?;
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

    let http = magpie_gateway::build_proxy_aware_http_client(Some(Duration::from_secs(20)), None);
    let mut resp = http
        .get(&spec.download_url)
        .header(reqwest::header::USER_AGENT, "Fabushi-OpenBot-Runtime/2.0")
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
                return Err(format!("Download interrupted for {}: {e}", spec.provider_id));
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
    fs::remove_dir_all(&dir)
        .map_err(|e| format!("Failed removing managed runtime '{id}': {e}"))?;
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

fn default_provider_key() -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn resolves_all_13_managed_providers_across_targets() {
        for target in [
            RuntimeDownloadTarget::DarwinArm64,
            RuntimeDownloadTarget::DarwinX64,
            RuntimeDownloadTarget::LinuxX64,
            RuntimeDownloadTarget::LinuxArm64,
            RuntimeDownloadTarget::Win32X64,
        ] {
            for &id in MANAGED_RUNTIME_PROVIDER_IDS {
                let spec = resolve_managed_runtime_spec(id, target)
                    .unwrap_or_else(|| panic!("missing spec for {id} on {}", target.as_str()));
                assert!(
                    spec.download_url.starts_with("https://"),
                    "invalid url for {id}: {}",
                    spec.download_url
                );
                assert!(!spec.version.is_empty());
                assert!(!spec.executable_name.is_empty());
                assert!(spec.sha256.as_ref().is_some_and(|h| h.len() == 64));
            }
        }
    }

    #[test]
    fn version_comparison_and_cli_parsing() {
        assert!(is_older_version("0.169.0", "0.170.0"));
        assert!(!is_older_version("0.170.0", "0.170.0"));
        assert!(!is_older_version("0.171.0", "0.170.0"));
        assert_eq!(
            parse_cli_version_output("codex-cli 0.169.0\n"),
            Some("0.169.0".to_string())
        );
        assert_eq!(
            parse_cli_version_output("2.1.263 (Claude Code)"),
            Some("2.1.263".to_string())
        );
    }

    #[tokio::test]
    async fn download_verify_install_and_remove_direct_binary() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let payload = b"#!/bin/sh\necho 'grok 1.0.22'\n".to_vec();
        let expected_sha = hex::encode(Sha256::digest(&payload));

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let body = payload.clone();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            }
        });

        let target = RuntimeDownloadTarget::current().unwrap_or(RuntimeDownloadTarget::LinuxX64);
        let spec = ManagedRuntimeSpec {
            provider_id: "grok".to_string(),
            version: "1.0.22".to_string(),
            target,
            download_url: format!("http://{addr}/grok-1.0.22"),
            sha256: Some(expected_sha),
            sha512: None,
            download_bytes: payload.len() as u64,
            installed_bytes: payload.len() as u64,
            executable_name: if target.is_windows() {
                "grok.exe".to_string()
            } else {
                "grok".to_string()
            },
            archive_format: RuntimeArchiveFormat::DirectBinary,
            archive_root_hint: None,
        };

        let (_tx, rx) = tokio::sync::watch::channel(false);
        let mut saw_100 = false;
        let state = download_and_install_with_spec(tmp.path(), &spec, rx, &mut |p| {
            if p.percent == 100 && p.phase == RuntimeInstallPhase::Ready {
                saw_100 = true;
            }
        })
        .await
        .expect("download & install succeeds");

        assert!(saw_100);
        assert_eq!(state.phase, RuntimeInstallPhase::Ready);
        assert!(state.is_managed_copy);
        assert_eq!(state.installed_version.as_deref(), Some("1.0.22"));
        assert!(state.executable_path.as_ref().is_some_and(|p| p.is_file()));

        let removed = remove_downloaded_provider_runtime(tmp.path(), "grok").expect("remove");
        assert!(removed);
        let after = probe_provider_runtime(tmp.path(), "grok");
        assert!(!after.is_managed_copy);
    }

    #[test]
    fn reads_openbot_install_record_and_fallback_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("0.169.0");
        fs::create_dir_all(dir.join("bin")).expect("mkdir");
        fs::write(
            dir.join(INSTALL_RECORD_FILE),
            r#"{"schemaVersion":1,"version":"0.169.0","files":{}}"#,
        )
        .expect("write record");
        assert_eq!(read_version_from_install_dir(&dir), Some("0.169.0".to_string()));

        let fallbacks = provider_fallback_paths("claude", &["claude"], tmp.path());
        assert!(
            fallbacks
                .iter()
                .any(|p| p.to_string_lossy().contains(".claude") || p.to_string_lossy().contains("WinGet"))
        );

        let oc_fallbacks = provider_fallback_paths("opencode", &["opencode"], tmp.path());
        assert!(
            oc_fallbacks
                .iter()
                .any(|p| p.to_string_lossy().contains(".opencode"))
        );

        // Verify SHA-512 base64 -> hex parser
        let digest_bytes = Sha512::digest(b"hello-openbot");
        let integrity = format!(
            "sha512-{}",
            base64::engine::general_purpose::STANDARD.encode(digest_bytes)
        );
        assert_eq!(
            parse_npm_sha512_hex(&integrity),
            Some(hex::encode(digest_bytes))
        );
    }

    #[test]
    fn model_visibility_and_prefs_stores_roundtrip() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut vis = ProviderModelVisibilityStore::default();
        assert!(vis.is_model_visible("codex", "gpt-6.2-sol"));
        vis.set_model_visible("codex", "gpt-6.2-sol", false);
        vis.save(tmp.path()).expect("save vis");
        let loaded = ProviderModelVisibilityStore::load(tmp.path());
        assert!(!loaded.is_model_visible("codex", "gpt-6.2-sol"));
        assert!(loaded.is_model_visible("codex", "gpt-6.2-astra"));

        let mut prefs = LocalProviderPrefsStore::default();
        prefs.default_provider = "claude".to_string();
        prefs.set_enabled("grok", false);
        prefs
            .provider_api_keys
            .insert("codex".to_string(), "sk-test".to_string());
        prefs.save(tmp.path()).expect("save prefs");
        let loaded_prefs = LocalProviderPrefsStore::load(tmp.path());
        assert_eq!(loaded_prefs.default_provider, "claude");
        assert!(!loaded_prefs.is_enabled("grok"));
        assert!(loaded_prefs.has_api_key("codex"));
    }
}
