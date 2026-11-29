//! On-demand Chromium Embedded Framework (CEF 156) browser engine installer, versioned layout,
//! resumable streaming downloader, `.tar.zst` / `.zip` unpacker, SHA-256 verifier, and
//! `EngineStatus` state machine matching OpenCode (`installer.rs`, `download.rs`, `unpack.rs`).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// CEF 156 build paired with `apps/browser-engine/Cargo.lock`.
pub const CEF_VERSION: &str = "156.0.26";
/// Engine wire/binary revision checked by packaging scripts (`package-linux.sh`, `package-release.sh`, `package-windows.ps1`).
pub const ENGINE_REVISION: u32 = 1;
/// Approximate user-facing download size shown before the index gives the exact byte count.
pub const ENGINE_DOWNLOAD_MB: u32 = 150;

/// Default GitHub Releases manifest URL published by `.github/workflows/release.yml`.
pub const DEFAULT_ENGINE_INDEX_URL: &str =
    "https://github.com/bhrumom/gpui-telegram/releases/latest/download/browser-engine-index.json";

/// Environment variable overrides for local development or air-gapped enterprise mirrors.
pub const ENV_ENGINE_BIN: &str = "FABUSHI_BROWSER_ENGINE_BIN";
pub const ENV_ENGINE_APP: &str = "FABUSHI_BROWSER_ENGINE_APP";
pub const ENV_ENGINE_SOURCE: &str = "FABUSHI_BROWSER_ENGINE_SOURCE";
pub const ENV_ENGINE_SOCKET: &str = "FABUSHI_BROWSER_SOCKET";
pub const ENV_ENGINE_PROFILE: &str = "FABUSHI_BROWSER_PROFILE";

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
    Exited(Option<i32>),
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
            (Self::NotPublished, true) => "当前平台尚未发布内置 Chromium 浏览器引擎包，可点击下方按钮在系统浏览器中打开，或通过本地构建配置引擎路径。".to_owned(),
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
            (Self::Corrupt, true) => "下载的浏览器引擎压缩包 SHA-256 校验失败，请重试下载。".to_owned(),
            (Self::Corrupt, false) => "Browser engine archive failed SHA-256 integrity verification. Please retry.".to_owned(),
            (Self::NoSpace { need, free }, true) => format!("磁盘剩余空间不足（需要约 {} MB，可用 {} MB）。", mb(*need), mb(*free)),
            (Self::NoSpace { need, free }, false) => format!("Not enough disk space (need ~{} MB, {} MB available).", mb(*need), mb(*free)),
            (Self::Write(err), true) => format!("写入浏览器引擎文件失败：{err}"),
            (Self::Write(err), false) => format!("Could not write browser engine files: {err}"),
            (Self::Launch(err), true) => format!("启动内置浏览器引擎失败：{err}"),
            (Self::Launch(err), false) => format!("Failed to launch the browser engine: {err}"),
            (Self::Exited(Some(code)), true) => format!("内置浏览器引擎异常退出（退出码 {code}）。"),
            (Self::Exited(Some(code)), false) => format!("Browser engine exited unexpectedly (code {code})."),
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

impl From<Fault> for EngineFailure {
    fn from(fault: Fault) -> Self {
        Self { fault, detail: None }
    }
}

impl std::fmt::Display for EngineFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.fault.describe(false))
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
}

/// Root folder for versioned CEF engine installs under `data_dir`.
pub fn engine_root_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("browser-engine")
}

/// Folder for the expected `<cef>.<rev>` engine install.
pub fn expected_engine_dir(data_dir: &Path) -> PathBuf {
    engine_root_dir(data_dir).join(expected_engine_version())
}

/// Resolves an already-installed CEF browser engine executable from env overrides or versioned storage.
pub fn locate_installed_engine(data_dir: &Path) -> Option<InstalledEngine> {
    if let Some(bin) = std::env::var_os(ENV_ENGINE_BIN)
        .or_else(|| std::env::var_os("OPENCODE_BROWSER_ENGINE_BIN"))
        .filter(|v| !v.is_empty())
    {
        let p = PathBuf::from(bin);
        if p.is_file() {
            let root = p.parent().unwrap_or(data_dir).to_path_buf();
            return Some(InstalledEngine {
                root_dir: root,
                executable: p,
                version: expected_engine_version(),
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
            });
        }
    }

    let expected_dir = expected_engine_dir(data_dir);
    if let Some(exec) = find_executable_in_dir(&expected_dir) {
        return Some(InstalledEngine {
            root_dir: expected_dir,
            executable: exec,
            version: expected_engine_version(),
        });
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

/// Removes stale older engine versions under `<data_dir>/browser-engine/`.
pub fn gc_old_engine_versions(data_dir: &Path) {
    let root = engine_root_dir(data_dir);
    let keep = expected_engine_version();
    let Ok(entries) = fs::read_dir(&root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == keep || name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            let _ = fs::remove_dir_all(&path);
        }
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
    if let Some(local_path) = source_url.strip_prefix("file://") {
        let raw = fs::read_to_string(local_path)
            .map_err(|e| Fault::Write(format!("read local index {local_path}: {e}")))?;
        return serde_json::from_str::<EngineIndex>(&raw)
            .map_err(|_| Fault::Unexpected { host: "local".into() });
    }
    let host = host_of_url(source_url);
    let resp = client
        .get(source_url)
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
    resp.json::<EngineIndex>()
        .await
        .map_err(|_| Fault::Unexpected { host })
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
        let file = File::open(archive_path).map_err(|e| Fault::Write(e.to_string()))?;
        let mut zip = zip::ZipArchive::new(file).map_err(|_| Fault::Corrupt)?;
        for idx in 0..zip.len() {
            let mut item = zip.by_index(idx).map_err(|_| Fault::Corrupt)?;
            let enclosed = item.enclosed_name().ok_or(Fault::Corrupt)?.to_path_buf();
            let rel = safe_archive_rel_path(&enclosed)?;
            let out_path = dest_dir.join(&rel);
            if item.is_dir() {
                fs::create_dir_all(&out_path).map_err(|e| Fault::Write(e.to_string()))?;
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
                        let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(mode));
                    }
                }
            }
        }
        return Ok(());
    }

    Err(Fault::Corrupt)
}

/// Downloads (with HTTP Range resume), verifies SHA-256, atomically unpacks, and installs
/// the CEF 156 browser engine into `<data_dir>/browser-engine/<cef>.<rev>/`.
pub async fn download_and_install_engine<F>(
    data_dir: &Path,
    source_url: &str,
    mut on_status: F,
) -> Result<InstalledEngine, Fault>
where
    F: FnMut(EngineStatus),
{
    if let Some(installed) = locate_installed_engine(data_dir) {
        on_status(EngineStatus::Installed);
        return Ok(installed);
    }
    let target_key = current_target_key().ok_or(Fault::NotPublished)?;
    let client = reqwest::Client::builder()
        .user_agent(format!("Fabushi-Desktop/{}", env!("CARGO_PKG_VERSION")))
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
    let root = engine_root_dir(data_dir);
    fs::create_dir_all(&root).map_err(|e| Fault::Write(e.to_string()))?;

    let file_ext = if artifact_url.ends_with(".tar.zst") {
        "tar.zst"
    } else if artifact_url.ends_with(".zip") {
        "zip"
    } else {
        "tar.zst"
    };
    let part_path = root.join(format!(".download-{expected_dot}.{file_ext}.part"));

    let total_bytes = (artifact.size > 0).then_some(artifact.size);

    if let Some(local_src) = artifact_url.strip_prefix("file://") {
        let local_path = PathBuf::from(local_src);
        let len = fs::metadata(&local_path)
            .map_err(|e| Fault::Write(e.to_string()))?
            .len();
        on_status(EngineStatus::Downloading {
            downloaded_bytes: len,
            total_bytes: total_bytes.or(Some(len)),
        });
        fs::copy(&local_path, &part_path).map_err(|e| Fault::Write(e.to_string()))?;
    } else {
        let host = host_of_url(&artifact_url);
        let existing_len = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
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
            fs::OpenOptions::new()
                .append(true)
                .open(&part_path)
                .map_err(|e| Fault::Write(e.to_string()))?
        } else {
            File::create(&part_path).map_err(|e| Fault::Write(e.to_string()))?
        };

        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|_| Fault::Interrupted {
                have: downloaded,
                total: effective_total.unwrap_or(downloaded),
            })?;
            file.write_all(&chunk)
                .map_err(|e| Fault::Write(e.to_string()))?;
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            on_status(EngineStatus::Downloading {
                downloaded_bytes: downloaded,
                total_bytes: effective_total,
            });
        }
        file.flush().map_err(|e| Fault::Write(e.to_string()))?;
    }

    on_status(EngineStatus::Verifying);
    if let Err(err) = verify_file_sha256(&part_path, &artifact.sha256) {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    let stage_dir = root.join(format!(".stage-{expected_dot}"));
    let _ = fs::remove_dir_all(&stage_dir);
    let unpack_archive = root.join(format!(".download-{expected_dot}.{file_ext}"));
    let _ = fs::rename(&part_path, &unpack_archive);

    if let Err(err) = unpack_engine_archive(&unpack_archive, &stage_dir) {
        let _ = fs::remove_file(&unpack_archive);
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(err);
    }
    let _ = fs::remove_file(&unpack_archive);

    let final_dir = expected_engine_dir(data_dir);
    let _ = fs::remove_dir_all(&final_dir);
    fs::rename(&stage_dir, &final_dir).map_err(|e| Fault::Write(e.to_string()))?;

    let executable = find_executable_in_dir(&final_dir).ok_or(Fault::Corrupt)?;
    gc_old_engine_versions(data_dir);
    on_status(EngineStatus::Installed);

    Ok(InstalledEngine {
        root_dir: final_dir,
        executable,
        version: expected_dot,
    })
}
