//! On-demand Chromium Embedded Framework (CEF 156) browser engine installer, versioned layout,
//! resumable streaming downloader, macOS `ditto` / `.tar.zst` / `.zip` unpacker, SHA-256 &
//! bundle integrity verifier, OS `sun_path`-safe socket path builder, Windows sandbox ACL helper,
//! and `EngineStatus` state machine aligned with OpenCode (`installer.rs`, `download.rs`, `unpack.rs`).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::engine::engine_log::{Ended, is_reparse_or_symlink};

/// CEF 156 build paired with `apps/browser-engine/Cargo.lock`.
pub const CEF_VERSION: &str = "156.0.26";
/// Engine wire/binary revision checked by packaging scripts (`package-linux.sh`, `package-release.sh`, `package-windows.ps1`).
pub const ENGINE_REVISION: u32 = 10;
/// Approximate user-facing download size shown before the index gives the exact byte count.
pub const ENGINE_DOWNLOAD_MB: u32 = 150;

/// Default GitHub Releases manifest URL published by `.github/workflows/release.yml`.
pub const DEFAULT_ENGINE_INDEX_URL: &str =
    "https://github.com/bhrumom/gpui-fabushi/releases/latest/download/browser-engine-index.json";

/// Environment variable overrides for local development or air-gapped enterprise mirrors.
pub const ENV_ENGINE_BIN: &str = "FABUSHI_BROWSER_ENGINE_BIN";
pub const ENV_ENGINE_APP: &str = "FABUSHI_BROWSER_ENGINE_APP";
pub const ENV_ENGINE_SOURCE: &str = "FABUSHI_BROWSER_ENGINE_SOURCE";
pub const ENV_ENGINE_SOCKET: &str = "FABUSHI_BROWSER_SOCKET";
pub const ENV_ENGINE_PROFILE: &str = "FABUSHI_BROWSER_PROFILE";

/// Stamp written inside an engine version folder after verified `ditto` / `tar.zst` unpack.
const VERIFIED_INSTALL_STAMP: &str = ".fabushi-engine-verified-v1";

/// Longest Unix domain socket path accepted by the OS kernel (`sockaddr_un.sun_path` minus NUL):
/// - macOS: `sizeof(sun_path) == 104` -> 103 usable bytes
/// - Linux & Windows (`uds_windows`): `sizeof(sun_path) == 108` -> 107 usable bytes
///
/// Passing a longer path causes `apps/browser-engine`'s `UnixListener::bind(&sock_path)` to
/// panic immediately before printing `"listening\n"`.
pub const SOCKET_PATH_MAX: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

static DISCARD_SEQ: AtomicU64 = AtomicU64::new(1);
#[cfg(windows)]
static SPAWN_SOCK_SEQ: AtomicU64 = AtomicU64::new(1);

/// Expected engine directory version string (`<cef>.<rev>`).
pub fn expected_engine_version() -> String {
    format!("{CEF_VERSION}.{ENGINE_REVISION}")
}

/// Platform target key used in `browser-engine-index.json`.
pub fn current_target_key() -> Option<&'static str> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some("macos-arm64")
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Some("macos-x64")
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some("linux-x64")
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        Some("linux-arm64")
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some("windows-x64")
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        Some("windows-arm64")
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
    )))]
    {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseReason {
    Offline,
    Metered,
    LowBattery,
}

impl PauseReason {
    pub fn describe(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Offline, true) => "等待网络连接恢复…",
            (Self::Offline, false) => "Waiting for internet connection…",
            (Self::Metered, true) => "当前为按流量计费网络，下载已暂停",
            (Self::Metered, false) => "Paused on metered connection",
            (Self::LowBattery, true) => "电量偏低，后台下载已暂停",
            (Self::LowBattery, false) => "Paused while on low battery",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetFaultKind {
    NotFound,
    Secure,
    Proxy,
    Refused,
    TimedOut,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    NotPublished,
    Incompatible { expected: String, served: String },
    Unreachable { host: String, why: NetFaultKind },
    Blocked { host: String, status: u16 },
    Server { host: String, status: u16 },
    Unexpected { host: String },
    Interrupted { have: u64, total: u64 },
    Corrupt,
    NoSpace { need: u64, free: u64 },
    Write(String),
    Launch(String),
    Prevented(String),
    Damaged(Option<u32>),
    OutOfMemory,
    Exited(Option<Ended>),
    Stopped,
    Hung,
}

impl Fault {
    pub fn retryable(&self) -> bool {
        !matches!(self, Self::Incompatible { .. })
    }

    pub fn describe(&self, is_zh: bool) -> String {
        let mb = |b: u64| b.div_ceil(1_000_000);
        match (self, is_zh) {
            (Self::NotPublished, true) => "当前平台尚未发布内置 Chromium 浏览器引擎包，可点击下方按钮在系统浏览器中打开，或稍后重试。".to_owned(),
            (Self::NotPublished, false) => "No built-in Chromium browser engine build is published for this platform yet. You can open pages in your system browser or retry later.".to_owned(),
            (Self::Incompatible { expected, served }, true) => format!("浏览器引擎版本不兼容（需要 {expected}，服务器提供 {served}）。"),
            (Self::Incompatible { expected, served }, false) => format!("Incompatible browser engine version (expected {expected}, server offers {served})."),
            (Self::Unreachable { host, why: NetFaultKind::NotFound }, true) => format!("无法连接下载服务器 {host}，请检查网络连接。"),
            (Self::Unreachable { host, why: NetFaultKind::NotFound }, false) => format!("Could not reach {host}. Check your internet connection."),
            (Self::Unreachable { host, why: NetFaultKind::Secure }, true) => format!("连接 {host} 时 TLS 证书校验失败。"),
            (Self::Unreachable { host, why: NetFaultKind::Secure }, false) => format!("TLS certificate verification failed while connecting to {host}."),
            (Self::Unreachable { host, why: NetFaultKind::Proxy }, true) => format!("通过代理连接 {host} 失败。"),
            (Self::Unreachable { host, why: NetFaultKind::Proxy }, false) => format!("Proxy connection failed while reaching {host}."),
            (Self::Unreachable { host, .. }, true) => format!("连接 {host} 超时或被拒绝，请稍后重试。"),
            (Self::Unreachable { host, .. }, false) => format!("Connection to {host} timed out or was refused. Please retry."),
            (Self::Blocked { host, status }, true) => format!("下载请求被 {host} 拒绝（HTTP {status}）。"),
            (Self::Blocked { host, status }, false) => format!("Download was blocked by {host} (HTTP {status})."),
            (Self::Server { host, status }, true) => format!("下载服务器 {host} 暂时不可用（HTTP {status}）。"),
            (Self::Server { host, status }, false) => format!("Download server {host} returned HTTP {status}. Please try again."),
            (Self::Unexpected { host }, true) => format!("从 {host} 收到了无效的引擎清单格式。"),
            (Self::Unexpected { host }, false) => format!("Received an unexpected engine manifest from {host}."),
            (Self::Interrupted { have, total }, true) => format!("下载中断（已下载 {} / {} MB），点击重试可断点续传。", mb(*have), mb(*total)),
            (Self::Interrupted { have, total }, false) => format!("Download interrupted ({} / {} MB). Retry to resume.", mb(*have), mb(*total)),
            (Self::Corrupt, true) => "下载的浏览器引擎压缩包校验或解压失败，请点击重试重新下载。".to_owned(),
            (Self::Corrupt, false) => "Browser engine archive failed integrity verification or unpacking. Please retry.".to_owned(),
            (Self::NoSpace { need, free }, true) => format!("磁盘剩余空间不足（需要约 {} MB，可用 {} MB）。", mb(*need), mb(*free)),
            (Self::NoSpace { need, free }, false) => format!("Not enough disk space (need ~{} MB, {} MB available).", mb(*need), mb(*free)),
            (Self::Write(err), true) => format!("写入浏览器引擎文件失败：{err}"),
            (Self::Write(err), false) => format!("Could not write browser engine files: {err}"),
            (Self::Launch(err), true) => format!("启动内置浏览器引擎失败：{err}"),
            (Self::Launch(err), false) => format!("Failed to launch the browser engine: {err}"),
            (Self::Prevented(err), true) => format!("系统安全策略阻止了浏览器引擎启动：{err}"),
            (Self::Prevented(err), false) => format!("System security policy prevented the browser engine from starting: {err}"),
            (Self::Damaged(Some(code)), true) => format!("已安装的浏览器引擎文件已损坏（状态码 {code:#x}），已自动清理，点击重试重新下载安装。"),
            (Self::Damaged(Some(code)), false) => format!("Installed browser engine files are damaged ({code:#x}) and were cleaned up. Retry to reinstall."),
            (Self::Damaged(None), true) => "已安装的浏览器引擎文件已损坏或不完整，已自动清理，点击重试重新下载安装。".to_owned(),
            (Self::Damaged(None), false) => "Installed browser engine files are damaged or incomplete and were cleaned up. Retry to reinstall.".to_owned(),
            (Self::OutOfMemory, true) => "系统可用内存不足，内置浏览器引擎已退出，请释放内存后重试。".to_owned(),
            (Self::OutOfMemory, false) => "The browser engine ran out of memory. Free up memory and retry.".to_owned(),
            (Self::Exited(Some(ended)), true) => format!("内置浏览器引擎在启动时异常退出（{}）。", ended.describe(true)),
            (Self::Exited(Some(ended)), false) => format!("Browser engine exited while starting ({}).", ended.describe(false)),
            (Self::Exited(None) | Self::Stopped, true) => "内置浏览器引擎已停止运行，点击重试重新启动。".to_owned(),
            (Self::Exited(None) | Self::Stopped, false) => "Browser engine stopped unexpectedly. Retry to restart it.".to_owned(),
            (Self::Hung, true) => "内置浏览器引擎无响应，点击重试重启引擎。".to_owned(),
            (Self::Hung, false) => "Browser engine stopped responding. Retry to restart it.".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineFailure {
    pub fault: Fault,
    pub detail: Option<String>,
}

impl EngineFailure {
    pub fn with_detail(fault: Fault, detail: Option<String>) -> Self {
        let cleaned = detail.and_then(|s| {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        Self {
            fault,
            detail: cleaned,
        }
    }

    pub fn describe_full(&self, is_zh: bool) -> String {
        let base = self.fault.describe(is_zh);
        match &self.detail {
            Some(detail) if !base.contains(detail) => format!("{base}\n{detail}"),
            _ => base,
        }
    }
}

impl From<Fault> for EngineFailure {
    fn from(fault: Fault) -> Self {
        Self { fault, detail: None }
    }
}

impl std::fmt::Display for EngineFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.describe_full(false))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineStatus {
    Unsupported,
    Unchecked,
    NotInstalled,
    Downloading {
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Verifying,
    Paused(PauseReason),
    Installed,
    Connecting,
    Ready,
    Failed(EngineFailure),
}

impl EngineStatus {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }

    pub fn is_downloading(&self) -> bool {
        matches!(self, Self::Downloading { .. } | Self::Verifying)
    }
}

/// JSON index schema matching OpenCode's `index.json` (`package-linux.sh`, `package-release.sh`, `package-windows.ps1`).
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EngineIndex {
    pub schema: u32,
    pub artifact: String,
    pub release: EngineRelease,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EngineRelease {
    pub version: String,
    pub targets: HashMap<String, EngineTargetArtifact>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EngineTargetArtifact {
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

/// Resolved executable paths for an installed CEF 156 browser engine bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledEngine {
    pub root_dir: PathBuf,
    pub executable: PathBuf,
    pub version: String,
    /// True when resolved via `ENV_ENGINE_BIN` or `ENV_ENGINE_APP` (never auto-discarded).
    pub is_env_override: bool,
}

/// Summary of the on-disk engine installation for Settings > Browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineInstallInfo {
    pub expected_version: String,
    pub target_key: Option<String>,
    pub installed: bool,
    pub install_dir: Option<PathBuf>,
    pub executable: Option<PathBuf>,
    pub disk_bytes: u64,
    pub is_env_override: bool,
}

/// Root folder for versioned CEF engine installs under `data_dir`.
pub fn engine_root_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("browser-engine")
}

/// Folder for the expected `<cef>.<rev>` engine install under `data_dir`.
pub fn expected_engine_dir(data_dir: &Path) -> PathBuf {
    engine_root_dir(data_dir).join(expected_engine_version())
}

/// Folder for the expected `<cef>.<rev>` engine install directly under `engine_root`.
pub fn expected_engine_dir_in_root(engine_root: &Path) -> PathBuf {
    engine_root.join(expected_engine_version())
}

/// Resolves an already-installed CEF browser engine executable from env overrides or `<data_dir>/browser-engine/`.
pub fn locate_installed_engine(data_dir: &Path) -> Option<InstalledEngine> {
    locate_installed_engine_in_root(&engine_root_dir(data_dir))
}

/// Resolves an already-installed CEF browser engine executable from env overrides or `<engine_root>/<ver>/`.
pub fn locate_installed_engine_in_root(engine_root: &Path) -> Option<InstalledEngine> {
    if let Some(bin) = std::env::var_os(ENV_ENGINE_BIN)
        .or_else(|| std::env::var_os("OPENCODE_BROWSER_ENGINE_BIN"))
        .filter(|v| !v.is_empty())
    {
        let p = PathBuf::from(bin);
        if p.is_file() {
            let root = p.parent().unwrap_or(engine_root).to_path_buf();
            return Some(InstalledEngine {
                root_dir: root,
                executable: p,
                version: expected_engine_version(),
                is_env_override: true,
            });
        }
    }
    if let Some(app) = std::env::var_os(ENV_ENGINE_APP)
        .or_else(|| std::env::var_os("OPENCODE_BROWSER_ENGINE_APP"))
        .filter(|v| !v.is_empty())
    {
        let app_path = PathBuf::from(app);
        if let Some(found) = find_executable_in_dir(&app_path) {
            return Some(InstalledEngine {
                root_dir: app_path,
                executable: found,
                version: expected_engine_version(),
                is_env_override: true,
            });
        }
    }

    let expected_dir = expected_engine_dir_in_root(engine_root);
    if is_complete_engine_dir(&expected_dir) {
        if let Some(exec) = find_executable_in_dir(&expected_dir) {
            return Some(InstalledEngine {
                root_dir: expected_dir,
                executable: exec,
                version: expected_engine_version(),
                is_env_override: false,
            });
        }
    }
    None
}

/// Validates that `version_dir` holds an intact, non-symlink engine installation.
/// On macOS, detects bundles corrupted by legacy non-`ditto` extraction via `codesign --verify`
/// so stale broken installations self-heal automatically on next launch.
pub fn is_complete_engine_dir(version_dir: &Path) -> bool {
    if is_reparse_or_symlink(version_dir) || !version_dir.is_dir() {
        return false;
    }
    let Some(exec) = find_executable_in_dir(version_dir) else {
        return false;
    };
    if is_reparse_or_symlink(&exec) || !exec.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = fs::metadata(&exec) else {
            return false;
        };
        if meta.permissions().mode() & 0o100 == 0 {
            return false;
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(app_bundle) = find_macos_app_bundle(version_dir) {
            if is_reparse_or_symlink(&app_bundle) {
                return false;
            }
            let frameworks = app_bundle.join("Contents").join("Frameworks");
            if frameworks.is_dir() {
                let cef_bin = frameworks
                    .join("Chromium Embedded Framework.framework")
                    .join("Chromium Embedded Framework");
                if !cef_bin.is_file() {
                    return false;
                }
            }
            let code_sig = app_bundle
                .join("Contents")
                .join("_CodeSignature")
                .join("CodeResources");
            let stamp = version_dir.join(VERIFIED_INSTALL_STAMP);
            if code_sig.is_file() && !stamp.is_file() {
                // Legacy install (e.g. unpacked by pre-fix Rust zip crate): verify signature once.
                let sig_ok = std::process::Command::new("/usr/bin/codesign")
                    .args(["--verify", "--deep", "--strict"])
                    .arg(&app_bundle)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if !sig_ok {
                    return false;
                }
                let _ = fs::write(&stamp, "verified\n");
            }
        }
    }
    #[cfg(windows)]
    {
        if let Some(bundle_dir) = exec.parent() {
            let libcef = bundle_dir.join("libcef.dll");
            let fabushi_dll = bundle_dir.join("fabushi-browser-engine.dll");
            let legacy_dll = bundle_dir.join("opencode-browser-engine.dll");
            let valid_dll = (fabushi_dll.is_file() && !is_reparse_or_symlink(&fabushi_dll))
                || (legacy_dll.is_file() && !is_reparse_or_symlink(&legacy_dll));
            if libcef.is_file() && !valid_dll {
                return false;
            }
        }
    }
    true
}

#[cfg(target_os = "macos")]
fn find_macos_app_bundle(dir: &Path) -> Option<PathBuf> {
    if dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".app"))
    {
        return Some(dir.to_path_buf());
    }
    for name in ["Fabushi Browser Engine.app", "OpenCode Browser Engine.app"] {
        let p = dir.join(name);
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

/// Finds the engine binary inside an unpacked macOS `.app` bundle or Linux/Windows directory.
/// Supports both `Fabushi Browser Engine` and `OpenCode Browser Engine` bundle layouts.
pub fn find_executable_in_dir(dir: &Path) -> Option<PathBuf> {
    if dir.is_file() {
        return Some(dir.to_path_buf());
    }
    if !dir.is_dir() {
        return None;
    }

    #[cfg(target_os = "macos")]
    let candidates = [
        "Contents/MacOS/fabushi-browser-engine",
        "Contents/MacOS/opencode-browser-engine",
        "Fabushi Browser Engine.app/Contents/MacOS/fabushi-browser-engine",
        "Fabushi Browser Engine.app/Contents/MacOS/opencode-browser-engine",
        "OpenCode Browser Engine.app/Contents/MacOS/opencode-browser-engine",
        "fabushi-browser-engine",
        "opencode-browser-engine",
    ];
    #[cfg(target_os = "windows")]
    let candidates = [
        "fabushi-browser-engine.exe",
        "opencode-browser-engine.exe",
        "Fabushi Browser Engine/fabushi-browser-engine.exe",
        "Fabushi Browser Engine/opencode-browser-engine.exe",
        "OpenCode Browser Engine/opencode-browser-engine.exe",
    ];
    #[cfg(target_os = "linux")]
    let candidates = [
        "fabushi-browser-engine",
        "opencode-browser-engine",
        "Fabushi Browser Engine/fabushi-browser-engine",
        "Fabushi Browser Engine/opencode-browser-engine",
        "OpenCode Browser Engine/opencode-browser-engine",
    ];

    for rel in candidates {
        let p = dir.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Computes total disk bytes under `path` (non-following symlinks, bounded errors ignored).
pub fn dir_disk_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    let mut total = 0u64;
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        total = total.saturating_add(dir_disk_bytes(&entry.path()));
    }
    total
}

/// Inspects on-disk engine install metadata under `engine_root` for Settings > Browser.
pub fn inspect_engine_install(engine_root: &Path) -> EngineInstallInfo {
    let expected_version = expected_engine_version();
    let target_key = current_target_key().map(str::to_owned);
    if let Some(installed) = locate_installed_engine_in_root(engine_root) {
        let disk_bytes = if installed.is_env_override {
            0
        } else {
            dir_disk_bytes(&installed.root_dir)
        };
        EngineInstallInfo {
            expected_version,
            target_key,
            installed: true,
            install_dir: Some(installed.root_dir),
            executable: Some(installed.executable),
            disk_bytes,
            is_env_override: installed.is_env_override,
        }
    } else {
        EngineInstallInfo {
            expected_version,
            target_key,
            installed: false,
            install_dir: None,
            executable: None,
            disk_bytes: 0,
            is_env_override: false,
        }
    }
}

/// Atomically moves a damaged/incomplete engine version directory aside and deletes it so
/// the next download installs cleanly.
pub fn discard_engine_version(engine_root: &Path, version: &str) {
    let dir = engine_root.join(version);
    let Ok(meta) = fs::symlink_metadata(&dir) else {
        return;
    };
    if is_reparse_or_symlink(&dir) {
        return;
    }
    if !meta.is_dir() {
        let _ = fs::remove_file(&dir);
        return;
    }
    let seq = DISCARD_SEQ.fetch_add(1, Ordering::Relaxed);
    let trash = engine_root.join(format!(".{version}.old-{}-{seq}", std::process::id()));
    if fs::rename(&dir, &trash).is_ok() {
        let _ = fs::remove_dir_all(&trash);
    } else {
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Removes all installed browser engine versions and partial downloads under `engine_root`.
pub fn uninstall_all_engines(engine_root: &Path) -> Result<(), String> {
    if !engine_root.exists() {
        return Ok(());
    }
    if is_reparse_or_symlink(engine_root) {
        return Err("refusing to remove symlinked engine root".to_owned());
    }
    let entries = fs::read_dir(engine_root).map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let path = entry.path();
        if is_reparse_or_symlink(&path) {
            continue;
        }
        if path.is_dir() {
            let seq = DISCARD_SEQ.fetch_add(1, Ordering::Relaxed);
            let trash = engine_root.join(format!(".uninstall-{}-{seq}", std::process::id()));
            if fs::rename(&path, &trash).is_ok() {
                let _ = fs::remove_dir_all(&trash);
            } else {
                let _ = fs::remove_dir_all(&path);
            }
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

/// Removes stale older engine versions under `<data_dir>/browser-engine/`.
pub fn gc_old_engine_versions(data_dir: &Path) {
    gc_old_engine_versions_in_root(&engine_root_dir(data_dir));
}

/// Removes stale older engine versions and abandoned `.old-`/`.stage-` folders under `engine_root`.
pub fn gc_old_engine_versions_in_root(engine_root: &Path) {
    let keep = expected_engine_version();
    let Ok(entries) = fs::read_dir(engine_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == keep {
            continue;
        }
        if name_str.starts_with('.') {
            if name_str.contains(".old-") || name_str.starts_with(".uninstall-") {
                let path = entry.path();
                if path.is_dir() && !is_reparse_or_symlink(&path) {
                    let _ = fs::remove_dir_all(&path);
                }
            }
            continue;
        }
        let path = entry.path();
        if path.is_dir() && !is_reparse_or_symlink(&path) {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

// ============================================================================
// OS sun_path-safe Unix domain socket path resolution (OpenCode fit_socket)
// ============================================================================

fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and returns the calling process's effective UID.
    unsafe { libc::geteuid() }
}

/// Returns a short private directory suitable for `AF_UNIX` sockets when `preferred` exceeds
/// `SOCKET_PATH_MAX` (103 bytes on macOS, 107 on Linux/Windows).
pub fn short_socket_dir() -> PathBuf {
    // Leaf is `/s-<16 hex>-<4 seq>.sock` (~28 bytes).
    const LEAF_BUDGET: usize = 30;

    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let tmp = std::env::temp_dir();
        let candidate = tmp.join("fabushi-browser");
        if candidate.as_os_str().len() + LEAF_BUDGET <= SOCKET_PATH_MAX {
            return candidate;
        }
        let mut buf = [0u8; 1024];
        // SAFETY: confstr writes at most `buf.len()` bytes including NUL.
        let n = unsafe {
            libc::confstr(
                libc::_CS_DARWIN_USER_TEMP_DIR,
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if n > 1 && n <= buf.len() {
            let darwin_tmp = PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..n - 1]));
            let c2 = darwin_tmp.join("fb");
            if c2.as_os_str().len() + LEAF_BUDGET <= SOCKET_PATH_MAX {
                return c2;
            }
        }
        PathBuf::from(format!("/tmp/fb-{}", current_uid()))
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()) {
            let candidate = PathBuf::from(runtime).join("fabushi-browser");
            if candidate.as_os_str().len() + LEAF_BUDGET <= SOCKET_PATH_MAX {
                return candidate;
            }
        }
        PathBuf::from(format!("/tmp/fb-{}", current_uid()))
    }

    #[cfg(windows)]
    {
        let tmp = std::env::temp_dir();
        let candidate = tmp.join("fabushi-browser");
        if candidate.as_os_str().len() + LEAF_BUDGET <= SOCKET_PATH_MAX {
            return candidate;
        }
        let short = tmp.join("fb");
        if short.as_os_str().len() + LEAF_BUDGET <= SOCKET_PATH_MAX {
            return short;
        }
        tmp
    }
}

/// Ensures the returned Unix domain socket path fits strictly within `SOCKET_PATH_MAX` bytes
/// (`<= 103` on macOS, `<= 107` on Linux/Windows) and lives inside a private `0o700` directory.
pub fn fit_socket_path(preferred: PathBuf, unique_seed: &str) -> Result<PathBuf, Fault> {
    if preferred.as_os_str().len() <= SOCKET_PATH_MAX {
        if let Some(parent) = preferred.parent() {
            create_private_dir(parent)
                .map_err(|e| Fault::Launch(format!("create browser socket dir: {e}")))?;
        }
        return Ok(preferred);
    }
    let mut hasher = Sha256::new();
    hasher.update(preferred.as_os_str().as_encoded_bytes());
    hasher.update(b"|");
    hasher.update(unique_seed.as_bytes());
    let digest = hasher.finalize();
    let hash: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let dir = short_socket_dir();
    create_private_dir(&dir)
        .map_err(|e| Fault::Launch(format!("create short browser socket dir {}: {e}", dir.display())))?;
    let short = dir.join(format!("s-{hash}.sock"));
    if short.as_os_str().len() > SOCKET_PATH_MAX {
        return Err(Fault::Launch(format!(
            "browser socket path '{}' exceeds OS limit ({SOCKET_PATH_MAX} bytes)",
            short.display()
        )));
    }
    Ok(short)
}

/// Removes any stale socket at `base`, or on Windows picks a fresh sibling path if a dying
/// process still holds `base` in `DELETE_PENDING`.
pub fn prepare_spawn_socket(base: &Path) -> PathBuf {
    let _ = fs::remove_file(base);
    #[cfg(not(windows))]
    {
        base.to_owned()
    }
    #[cfg(windows)]
    {
        if matches!(fs::symlink_metadata(base), Err(e) if e.kind() == io::ErrorKind::NotFound) {
            return base.to_owned();
        }
        let Some(parent) = base.parent() else {
            return base.to_owned();
        };
        let stem = base
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("s");
        for _ in 0..16 {
            let seq = SPAWN_SOCK_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!("{stem}-{seq}.sock"));
            if candidate.as_os_str().len() <= SOCKET_PATH_MAX
                && matches!(fs::symlink_metadata(&candidate), Err(e) if e.kind() == io::ErrorKind::NotFound)
            {
                return candidate;
            }
        }
        base.to_owned()
    }
}

/// On Windows, grants `ALL RESTRICTED APPLICATION PACKAGES` (`S-1-15-2-2`) and
/// `ALL APPLICATION PACKAGES` (`S-1-15-2-1`) inherited read/execute (`(OI)(CI)(RX)`) on the
/// versioned engine bundle folder so Chromium's sandboxed renderer/GPU processes can load
/// `libcef.dll` and `opencode-browser-engine.dll`.
#[cfg(windows)]
pub fn grant_windows_sandbox_rx(bundle_dir: &Path) -> io::Result<()> {
    if is_reparse_or_symlink(bundle_dir) || !bundle_dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing to set sandbox ACL on {}", bundle_dir.display()),
        ));
    }
    if !bundle_dir.join("libcef.dll").is_file() {
        // Lightweight test fixture without CEF runtime DLLs.
        return Ok(());
    }
    let icacls = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("icacls.exe"))
        .unwrap_or_else(|| PathBuf::from("icacls.exe"));
    let output = std::process::Command::new(icacls)
        .arg(bundle_dir)
        .args([
            "/grant",
            "*S-1-15-2-2:(OI)(CI)(RX)",
            "/grant",
            "*S-1-15-2-1:(OI)(CI)(RX)",
            "/T",
            "/C",
            "/Q",
        ])
        .stdin(std::process::Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&output.stderr);
        Err(io::Error::other(format!(
            "icacls sandbox ACL failed (status {}): {}",
            output.status,
            err.trim()
        )))
    }
}

/// Resolves the configured engine manifest URL (env override or default GitHub Releases manifest).
pub fn resolve_engine_source_url() -> String {
    std::env::var(ENV_ENGINE_SOURCE)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_ENGINE_INDEX_URL.to_owned())
}

fn host_of_url(raw: &str) -> String {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "github.com".to_owned())
}

fn resolve_artifact_url(index_url: &str, artifact_url: &str) -> String {
    if artifact_url.starts_with("http://")
        || artifact_url.starts_with("https://")
        || artifact_url.starts_with("file://")
    {
        return artifact_url.to_owned();
    }
    if let Ok(base) = url::Url::parse(index_url) {
        if let Ok(joined) = base.join(artifact_url) {
            return joined.to_string();
        }
    }
    artifact_url.to_owned()
}

fn classify_reqwest_error(host: String, err: &reqwest::Error) -> Fault {
    if err.is_timeout() {
        return Fault::Unreachable {
            host,
            why: NetFaultKind::TimedOut,
        };
    }
    if err.is_connect() {
        return Fault::Unreachable {
            host,
            why: NetFaultKind::Refused,
        };
    }
    let msg = err.to_string().to_lowercase();
    if msg.contains("dns") || msg.contains("lookup") || msg.contains("resolve") {
        Fault::Unreachable {
            host,
            why: NetFaultKind::NotFound,
        }
    } else if msg.contains("tls") || msg.contains("cert") || msg.contains("ssl") {
        Fault::Unreachable {
            host,
            why: NetFaultKind::Secure,
        }
    } else if msg.contains("proxy") {
        Fault::Unreachable {
            host,
            why: NetFaultKind::Proxy,
        }
    } else {
        Fault::Unreachable {
            host,
            why: NetFaultKind::Other,
        }
    }
}

/// Fetches the `browser-engine-index.json` manifest (supports `https://`, `http://`, and local `file://`).
pub async fn fetch_engine_index(
    client: &reqwest::Client,
    source_url: &str,
) -> Result<EngineIndex, Fault> {
    const MAX_ENGINE_INDEX_BYTES: usize = 1024 * 1024;
    if let Some(local_path) = source_url.strip_prefix("file://") {
        let meta = tokio::fs::metadata(local_path)
            .await
            .map_err(|e| Fault::Write(format!("stat local index {local_path}: {e}")))?;
        if meta.len() > MAX_ENGINE_INDEX_BYTES as u64 {
            return Err(Fault::Unexpected {
                host: "local".into(),
            });
        }
        let raw = tokio::fs::read_to_string(local_path)
            .await
            .map_err(|e| Fault::Write(format!("read local index {local_path}: {e}")))?;
        return serde_json::from_str::<EngineIndex>(&raw)
            .map_err(|_| Fault::Unexpected { host: "local".into() });
    }
    let host = host_of_url(source_url);
    let resp = client
        .get(source_url)
        .timeout(std::time::Duration::from_secs(15))
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| classify_reqwest_error(host.clone(), &e))?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err(Fault::NotPublished);
    }
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(Fault::Blocked {
            host,
            status: status.as_u16(),
        });
    }
    if !status.is_success() {
        return Err(Fault::Server {
            host,
            status: status.as_u16(),
        });
    }
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_ENGINE_INDEX_BYTES as u64)
    {
        return Err(Fault::Unexpected { host });
    }
    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) =
        tokio::time::timeout(std::time::Duration::from_secs(15), stream.next())
            .await
            .map_err(|_| Fault::Unreachable {
                host: host.clone(),
                why: NetFaultKind::TimedOut,
            })?
    {
        let chunk = chunk_res.map_err(|e| classify_reqwest_error(host.clone(), &e))?;
        if body.len().saturating_add(chunk.len()) > MAX_ENGINE_INDEX_BYTES {
            return Err(Fault::Unexpected { host });
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<EngineIndex>(&body).map_err(|_| Fault::Unexpected { host })
}

/// Validates that an archive entry path has zero path-traversal components (`..`, root, prefix).
pub fn safe_archive_rel_path(rel: &Path) -> Result<PathBuf, Fault> {
    let mut clean = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Fault::Corrupt);
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(Fault::Corrupt);
    }
    Ok(clean)
}

/// Verifies SHA-256 hex digest of a file on disk.
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<(), Fault> {
    let mut file = File::open(path).map_err(|e| Fault::Write(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| Fault::Write(e.to_string()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual = hex::encode(hasher.finalize());
    if actual.eq_ignore_ascii_case(expected_hex.trim()) {
        Ok(())
    } else {
        Err(Fault::Corrupt)
    }
}

/// Safely unpacks either a `.tar.zst` archive or a `.zip` archive into `dest_dir`.
/// On macOS, `.zip` archives (built with `ditto -c -k --sequesterRsrc --keepParent`) are extracted
/// via `/usr/bin/ditto -x -k` so symlinks, extended attributes, resource forks, and Developer ID
/// code signatures are preserved identically to OpenCode (`prefetch.rs::unzip`).
pub fn unpack_engine_archive(archive_path: &Path, dest_dir: &Path) -> Result<(), Fault> {
    fs::create_dir_all(dest_dir).map_err(|e| Fault::Write(e.to_string()))?;
    let name = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if name.ends_with(".tar.zst") || name.ends_with(".tzst") {
        let file = File::open(archive_path).map_err(|e| Fault::Write(e.to_string()))?;
        let decoder = zstd::stream::read::Decoder::new(file).map_err(|_| Fault::Corrupt)?;
        let mut archive = tar::Archive::new(decoder);
        let entries = archive.entries().map_err(|_| Fault::Corrupt)?;
        for entry_res in entries {
            let mut entry = entry_res.map_err(|_| Fault::Corrupt)?;
            let raw_path = entry.path().map_err(|_| Fault::Corrupt)?.into_owned();
            let rel = safe_archive_rel_path(&raw_path)?;
            let out_path = dest_dir.join(&rel);
            let entry_type = entry.header().entry_type();
            if entry_type.is_dir() {
                fs::create_dir_all(&out_path).map_err(|e| Fault::Write(e.to_string()))?;
            } else if entry_type.is_file() {
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent).map_err(|e| Fault::Write(e.to_string()))?;
                }
                let mut out_file =
                    File::create(&out_path).map_err(|e| Fault::Write(e.to_string()))?;
                io::copy(&mut entry, &mut out_file).map_err(|e| Fault::Write(e.to_string()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Ok(mode) = entry.header().mode() {
                        let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(mode));
                    }
                }
            } else if entry_type.is_symlink() {
                #[cfg(unix)]
                if let Ok(Some(link_target)) = entry.link_name() {
                    if !link_target.is_absolute()
                        && !link_target
                            .components()
                            .any(|c| matches!(c, Component::ParentDir))
                    {
                        if let Some(parent) = out_path.parent() {
                            fs::create_dir_all(parent)
                                .map_err(|e| Fault::Write(e.to_string()))?;
                        }
                        let _ = std::os::unix::fs::symlink(link_target, &out_path);
                    }
                }
            }
        }
        return Ok(());
    }

    if name.ends_with(".zip") {
        #[cfg(target_os = "macos")]
        {
            let status = std::process::Command::new("/usr/bin/ditto")
                .args(["-x", "-k"])
                .arg(archive_path)
                .arg(dest_dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .status()
                .map_err(|e| Fault::Write(format!("run /usr/bin/ditto: {e}")))?;
            if status.success() {
                return Ok(());
            }
            return Err(Fault::Corrupt);
        }

        #[cfg(not(target_os = "macos"))]
        {
            let file = File::open(archive_path).map_err(|e| Fault::Write(e.to_string()))?;
            let mut zip = zip::ZipArchive::new(file).map_err(|_| Fault::Corrupt)?;
            for idx in 0..zip.len() {
                let mut item = zip.by_index(idx).map_err(|_| Fault::Corrupt)?;
                let enclosed = item.enclosed_name().ok_or(Fault::Corrupt)?.to_path_buf();
                let rel = safe_archive_rel_path(&enclosed)?;
                let out_path = dest_dir.join(&rel);
                if item.is_dir() {
                    fs::create_dir_all(&out_path).map_err(|e| Fault::Write(e.to_string()))?;
                } else if item.is_symlink() {
                    #[cfg(unix)]
                    {
                        let mut target_str = String::new();
                        if item.read_to_string(&mut target_str).is_ok() {
                            let target = PathBuf::from(target_str.trim());
                            if !target.is_absolute()
                                && !target
                                    .components()
                                    .any(|c| matches!(c, Component::ParentDir))
                            {
                                if let Some(parent) = out_path.parent() {
                                    fs::create_dir_all(parent)
                                        .map_err(|e| Fault::Write(e.to_string()))?;
                                }
                                let _ = std::os::unix::fs::symlink(target, &out_path);
                            }
                        }
                    }
                } else {
                    if let Some(parent) = out_path.parent() {
                        fs::create_dir_all(parent).map_err(|e| Fault::Write(e.to_string()))?;
                    }
                    let mut out_file =
                        File::create(&out_path).map_err(|e| Fault::Write(e.to_string()))?;
                    io::copy(&mut item, &mut out_file).map_err(|e| Fault::Write(e.to_string()))?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if let Some(mode) = item.unix_mode() {
                            let _ =
                                fs::set_permissions(&out_path, fs::Permissions::from_mode(mode));
                        }
                    }
                }
            }
            return Ok(());
        }
    }

    Err(Fault::Corrupt)
}

/// Downloads (with HTTP Range resume), verifies SHA-256, atomically unpacks, and installs
/// the CEF 156 browser engine into `<data_dir>/browser-engine/<cef>.<rev>/`.
pub async fn download_and_install_engine<F>(
    data_dir: &Path,
    source_url: &str,
    on_status: F,
) -> Result<InstalledEngine, Fault>
where
    F: FnMut(EngineStatus),
{
    download_and_install_engine_in_root(&engine_root_dir(data_dir), source_url, on_status).await
}

/// Downloads (with HTTP Range resume), verifies SHA-256, atomically unpacks, applies platform
/// verification / Windows sandbox ACLs, and installs into `<engine_root>/<cef>.<rev>/`.
pub async fn download_and_install_engine_in_root<F>(
    engine_root: &Path,
    source_url: &str,
    mut on_status: F,
) -> Result<InstalledEngine, Fault>
where
    F: FnMut(EngineStatus),
{
    if let Some(installed) = locate_installed_engine_in_root(engine_root) {
        on_status(EngineStatus::Installed);
        return Ok(installed);
    }
    let target_key = current_target_key().ok_or(Fault::NotPublished)?;
    let client = reqwest::Client::builder()
        .user_agent(format!("Fabushi-Desktop/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| Fault::Launch(e.to_string()))?;

    let index = fetch_engine_index(&client, source_url).await?;
    if index.schema != 1 || index.artifact != "browser-engine" {
        return Err(Fault::Unexpected {
            host: host_of_url(source_url),
        });
    }
    let expected_hyphen = format!("{CEF_VERSION}-{ENGINE_REVISION}");
    let expected_dot = expected_engine_version();
    if index.release.version != expected_hyphen && index.release.version != expected_dot {
        return Err(Fault::Incompatible {
            expected: expected_dot,
            served: index.release.version,
        });
    }
    let artifact = index
        .release
        .targets
        .get(target_key)
        .ok_or(Fault::NotPublished)?;

    let artifact_url = resolve_artifact_url(source_url, &artifact.url);
    tokio::fs::create_dir_all(engine_root)
        .await
        .map_err(|e| Fault::Write(e.to_string()))?;

    let file_ext = if artifact_url.ends_with(".tar.zst") {
        "tar.zst"
    } else if artifact_url.ends_with(".zip") {
        "zip"
    } else {
        "tar.zst"
    };
    let part_path = engine_root.join(format!(".download-{expected_dot}.{file_ext}.part"));

    let total_bytes = (artifact.size > 0).then_some(artifact.size);

    if let Some(local_src) = artifact_url.strip_prefix("file://") {
        let local_path = PathBuf::from(local_src);
        let len = tokio::fs::metadata(&local_path)
            .await
            .map_err(|e| Fault::Write(e.to_string()))?
            .len();
        on_status(EngineStatus::Downloading {
            downloaded_bytes: len,
            total_bytes: total_bytes.or(Some(len)),
        });
        tokio::fs::copy(&local_path, &part_path)
            .await
            .map_err(|e| Fault::Write(e.to_string()))?;
    } else {
        use tokio::io::AsyncWriteExt as _;

        let host = host_of_url(&artifact_url);
        let existing_len = tokio::fs::metadata(&part_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        let mut req = client.get(&artifact_url);
        let resuming = existing_len > 0 && total_bytes.is_none_or(|tot| existing_len < tot);
        if resuming {
            req = req.header(reqwest::header::RANGE, format!("bytes={existing_len}-"));
        }
        let resp = req
            .send()
            .await
            .map_err(|e| classify_reqwest_error(host.clone(), &e))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(Fault::NotPublished);
        }
        if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(Fault::Blocked {
                host,
                status: status.as_u16(),
            });
        }
        if !(status.is_success() || status == reqwest::StatusCode::PARTIAL_CONTENT) {
            return Err(Fault::Server {
                host,
                status: status.as_u16(),
            });
        }
        let append_mode = resuming && status == reqwest::StatusCode::PARTIAL_CONTENT;
        let mut downloaded = if append_mode { existing_len } else { 0 };
        let effective_total = total_bytes.or_else(|| {
            resp.content_length()
                .map(|rem| rem.saturating_add(downloaded))
        });
        on_status(EngineStatus::Downloading {
            downloaded_bytes: downloaded,
            total_bytes: effective_total,
        });

        let mut file = if append_mode {
            tokio::fs::OpenOptions::new()
                .append(true)
                .open(&part_path)
                .await
                .map_err(|e| Fault::Write(e.to_string()))?
        } else {
            tokio::fs::File::create(&part_path)
                .await
                .map_err(|e| Fault::Write(e.to_string()))?
        };

        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) =
            tokio::time::timeout(std::time::Duration::from_secs(45), stream.next())
                .await
                .map_err(|_| {
                    tracing::warn!(
                        phase = "engine_download_chunk",
                        downloaded_bytes = downloaded,
                        total_bytes = ?effective_total,
                        "CEF engine artifact download stalled for 45s"
                    );
                    Fault::Interrupted {
                        have: downloaded,
                        total: effective_total.unwrap_or(downloaded),
                    }
                })?
        {
            let chunk = chunk_res.map_err(|_| Fault::Interrupted {
                have: downloaded,
                total: effective_total.unwrap_or(downloaded),
            })?;
            file.write_all(&chunk)
                .await
                .map_err(|e| Fault::Write(e.to_string()))?;
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            on_status(EngineStatus::Downloading {
                downloaded_bytes: downloaded,
                total_bytes: effective_total,
            });
        }
        file.flush()
            .await
            .map_err(|e| Fault::Write(e.to_string()))?;
    }

    on_status(EngineStatus::Verifying);

    let engine_root_owned = engine_root.to_path_buf();
    let expected_sha256 = artifact.sha256.clone();
    let file_ext_owned = file_ext.to_string();
    let expected_dot_owned = expected_dot.clone();
    let (final_dir, executable) = tokio::task::spawn_blocking(move || -> Result<(PathBuf, PathBuf), Fault> {
        if let Err(err) = verify_file_sha256(&part_path, &expected_sha256) {
            let _ = fs::remove_file(&part_path);
            return Err(err);
        }

        let seq = DISCARD_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage_dir = engine_root_owned.join(format!(
            ".stage-{expected_dot_owned}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&stage_dir);
        let unpack_archive =
            engine_root_owned.join(format!(".download-{expected_dot_owned}.{file_ext_owned}"));
        let _ = fs::rename(&part_path, &unpack_archive);

        if let Err(err) = unpack_engine_archive(&unpack_archive, &stage_dir) {
            let _ = fs::remove_file(&unpack_archive);
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(err);
        }
        let _ = fs::remove_file(&unpack_archive);

        // Atomically stamp verified unpack before swap into place.
        let _ = crate::engine::write_bytes_atomic(
            &stage_dir.join(VERIFIED_INSTALL_STAMP),
            format!("{expected_sha256}\n").as_bytes(),
        );

        #[cfg(windows)]
        if let Some(exec) = find_executable_in_dir(&stage_dir) {
            if let Some(bundle_dir) = exec.parent() {
                if let Err(e) = grant_windows_sandbox_rx(bundle_dir) {
                    let _ = fs::remove_dir_all(&stage_dir);
                    return Err(Fault::Write(format!("sandbox permissions: {e}")));
                }
            }
        }

        if !is_complete_engine_dir(&stage_dir) {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(Fault::Corrupt);
        }

        let final_dir = expected_engine_dir_in_root(&engine_root_owned);
        if final_dir.exists() {
            discard_engine_version(&engine_root_owned, &expected_dot_owned);
        }
        fs::rename(&stage_dir, &final_dir).map_err(|e| Fault::Write(e.to_string()))?;

        let executable = find_executable_in_dir(&final_dir).ok_or(Fault::Corrupt)?;
        gc_old_engine_versions_in_root(&engine_root_owned);
        Ok((final_dir, executable))
    })
    .await
    .map_err(|e| Fault::Write(format!("engine install task join: {e}")))??;

    on_status(EngineStatus::Installed);

    Ok(InstalledEngine {
        root_dir: final_dir,
        executable,
        version: expected_dot,
        is_env_override: false,
    })
}
