//! Four dark-minimalist GPUI Bot Assist Cards + zeroized local draft state.
//!
//! Strictly local to the desktop client (`MessageContent::LocalBotAssistCard`).
//! Plaintext credentials exist ONLY in-memory inside `ConversationStage::bot_assist_login_drafts`
//! wrapped in `Zeroizing<String>` and are zeroized immediately on submit, clear, or drop.

use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use bot_browser::engine::prompts::{InputGuard, ACTIVATION_DELAY_MS};
use bot_browser::{
    AssistCardPayload, AssistCardStatus, ConnectorIssueKind, ElementRect, LocalLoginSubmission,
    NormalizedClickPoint, ReusePolicy, SandboxDownloadRecord, TakeoverReason,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_agent::hermes::browser_session::OriginApprovalDecision;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::components::ui::{delete_prev_word, pop_last_char, sanitize_paste_text};
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::stage::cards_interactive::InteractiveCardAction;

const CARD_BG_DARK: u32 = 0x151922;
const CARD_BORDER_DARK: u32 = 0x2A3140;
const CARD_FIELD_BG_DARK: u32 = 0x0E1219;
const CARD_PILL_BG_DARK: u32 = 0x1E2532;
const CARD_TEXT_PRIMARY: u32 = 0xF1F5F9;
const CARD_TEXT_SECONDARY: u32 = 0x94A3B8;
const CARD_ACCENT: u32 = 0x3B82F6;
const CARD_SUCCESS: u32 = 0x10B981;
const CARD_AMBER: u32 = 0xF59E0B;
const CARD_DANGER: u32 = 0xEF4444;
const CARD_PURPLE: u32 = 0x8B5CF6;
const CARD_ORANGE: u32 = 0xF97316;

fn default_awaiting_user_status() -> AssistCardStatus {
    AssistCardStatus::AwaitingUser
}

/// Single step item rendered inside the collapsible `BotAssistCard::BrowserSubagentActivity`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSubagentStepItem {
    pub step_index: usize,
    pub operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<String>,
}

/// Isolated sandbox download entry rendered inside `BotAssistCard::BrowserSubagentActivity`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSubagentDownloadItem {
    pub file_name: String,
    pub sandbox_path: String,
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    #[serde(default)]
    pub exported_to_user_dir: bool,
}

impl BrowserSubagentDownloadItem {
    pub fn from_sandbox_record(rec: &SandboxDownloadRecord) -> Self {
        Self {
            file_name: rec.file_name.clone(),
            sandbox_path: rec.sandbox_path.to_string_lossy().to_string(),
            size_bytes: rec.size_bytes,
            sha256: rec.sha256.clone(),
            source_origin: rec.source_origin.clone(),
            exported_to_user_dir: false,
        }
    }
}

/// Formats a SHA-256 hex digest into a compact truncated string (e.g. `a1b2c3d4e5f6…`).
pub fn format_sha256_short(sha256: &str) -> String {
    let trimmed = sha256.trim();
    if let Some((idx, _)) = trimmed.char_indices().nth(12) {
        format!("{}…", &trimmed[..idx])
    } else {
        trimmed.to_string()
    }
}

/// Formats a byte count into a compact human-readable file size label.
pub fn format_download_size(size_bytes: u64) -> String {
    if size_bytes >= 1_048_576 {
        format!("{:.1} MB", size_bytes as f64 / 1_048_576.0)
    } else if size_bytes >= 1024 {
        format!("{:.1} KB", size_bytes as f64 / 1024.0)
    } else {
        format!("{size_bytes} B")
    }
}

#[cfg(unix)]
const fn unix_o_nofollow_flag() -> i32 {
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        0x0100
    }
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "riscv32",
            target_arch = "s390x"
        )
    ))]
    {
        0x20000
    }
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    {
        0x10000
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd",
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "x86",
                target_arch = "riscv64",
                target_arch = "riscv32",
                target_arch = "s390x",
                target_arch = "aarch64",
                target_arch = "arm"
            )
        )
    )))]
    {
        0
    }
}

/// Opens an existing regular file without following symlinks (`O_NOFOLLOW` on Unix) and verifies
/// `(dev, ino)` identity against `symlink_metadata` to eliminate check-then-open TOCTOU races.
fn open_regular_file_no_follow(path: &Path) -> Result<std::fs::File, String> {
    let pre_meta =
        std::fs::symlink_metadata(path).map_err(|e| format!("无法访问源文件（{e}）"))?;
    if pre_meta.file_type().is_symlink() {
        return Err("安全拦截：拒绝读取符号链接文件".to_string());
    }
    if !pre_meta.is_file() {
        return Err("源文件不是普通文件".to_string());
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flag = unix_o_nofollow_flag();
        if flag != 0 {
            opts.custom_flags(flag);
        }
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("打开源文件失败（已禁用符号链接跟随）：{e}"))?;
    let fd_meta = file
        .metadata()
        .map_err(|e| format!("读取源文件元数据失败：{e}"))?;
    if !fd_meta.is_file() {
        return Err("源文件不是普通文件".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fd_meta.dev() != pre_meta.dev() || fd_meta.ino() != pre_meta.ino() {
            return Err("安全拦截：检测到源文件并发切换，已中止读取".to_string());
        }
    }
    Ok(file)
}

/// Maximum byte size accepted when reading a browser subagent step screenshot preview (4 MiB).
const MAX_SUBAGENT_SCREENSHOT_BYTES: u64 = 4 * 1024 * 1024;

/// Safely reads a browser subagent screenshot file after verifying that:
/// 1. It is a non-symlink regular file within at least one trusted `allowed_roots` directory
///    (`browser_policy::verify_within_root`);
/// 2. It is opened with `O_NOFOLLOW` and bounded to [`MAX_SUBAGENT_SCREENSHOT_BYTES`].
pub fn read_verified_subagent_screenshot(
    screenshot_path: &Path,
    allowed_roots: &[PathBuf],
) -> Result<Vec<u8>, String> {
    use std::io::Read;

    if allowed_roots.is_empty() {
        return Err("未配置受控截图根目录，已拒绝读取截图".to_string());
    }
    let sp_str = screenshot_path
        .to_str()
        .ok_or_else(|| "非法截图文件路径".to_string())?;
    let pre_meta = std::fs::symlink_metadata(screenshot_path)
        .map_err(|e| format!("无法访问截图文件：{e}"))?;
    if pre_meta.file_type().is_symlink() || !pre_meta.is_file() {
        return Err("安全拦截：截图路径必须是普通文件且禁止为符号链接".to_string());
    }
    if pre_meta.len() == 0 || pre_meta.len() > MAX_SUBAGENT_SCREENSHOT_BYTES {
        return Err("截图文件为空或超过 4 MiB 上限".to_string());
    }

    let mut verified_canonical: Option<String> = None;
    for root in allowed_roots {
        let Some(root_str) = root.to_str() else {
            continue;
        };
        let Ok(verified_root) = browser_policy::verify_local_path(root_str) else {
            continue;
        };
        if !verified_root.is_dir {
            continue;
        }
        if let Some(canonical) =
            browser_policy::verify_within_root(sp_str, &verified_root.path, true)
        {
            verified_canonical = Some(canonical);
            break;
        }
    }
    let canonical = verified_canonical
        .ok_or_else(|| "安全拦截：截图路径超出受控沙盒目录或包含符号链接".to_string())?;

    let file = open_regular_file_no_follow(Path::new(&canonical))?;
    let mut buf = Vec::new();
    file.take(MAX_SUBAGENT_SCREENSHOT_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("读取截图文件失败：{e}"))?;
    if buf.is_empty() || (buf.len() as u64) > MAX_SUBAGENT_SCREENSHOT_BYTES {
        return Err("截图内容为空或超过 4 MiB 上限".to_string());
    }
    Ok(buf)
}

/// Explicitly exports an isolated sandbox download file to `target_dir` with full containment,
/// dangerous-extension blocking, `O_NOFOLLOW`, and atomic `create_new(true)` anti-overwrite
/// protection.
///
/// When `sandbox_downloads_dir` is `Some(root)`, `item.sandbox_path` is strictly required to
/// resolve inside `root` via `browser_policy::verify_within_root`.
pub fn export_sandbox_download_to_dir_checked(
    item: &BrowserSubagentDownloadItem,
    sandbox_downloads_dir: Option<&Path>,
    target_dir: &Path,
) -> Result<PathBuf, String> {
    let sanitized = browser_policy::sanitize_download_name(&item.file_name);
    let safe_name = if sanitized.trim().is_empty() {
        "download.bin".to_string()
    } else {
        sanitized
    };
    let safe_name = browser_policy::validate_single_segment_filename(&safe_name)
        .map_err(|e| format!("非法导出文件名：{e}"))?;
    if browser_policy::is_dangerous_download(&safe_name, "") {
        return Err(format!("安全拦截：已阻止导出危险可执行或脚本文件（{safe_name}）"));
    }

    let src = Path::new(&item.sandbox_path);
    if let Some(src_leaf) = src.file_name().and_then(|s| s.to_str()) {
        if browser_policy::is_dangerous_download_extension(src_leaf) {
            return Err(format!(
                "安全拦截：源文件扩展名属于受限可执行类型（{src_leaf}）"
            ));
        }
    }
    let src_str = src
        .to_str()
        .ok_or_else(|| "非法隔离下载源路径".to_string())?;
    let canonical_src = if let Some(root) = sandbox_downloads_dir {
        let root_str = root
            .to_str()
            .ok_or_else(|| "非法隔离下载目录路径".to_string())?;
        let verified_root = browser_policy::verify_local_path(root_str)
            .map_err(|e| format!("隔离下载根目录校验失败：{e:?}"))?;
        if !verified_root.is_dir {
            return Err("隔离下载根目录不是有效目录".to_string());
        }
        browser_policy::verify_within_root(src_str, &verified_root.path, true)
            .ok_or_else(|| "安全拦截：源文件路径超出受控隔离下载目录或包含符号链接".to_string())?
    } else {
        let verified = browser_policy::verify_local_path(src_str)
            .map_err(|e| format!("安全拦截：源文件不存在或包含符号链接（{e:?}）"))?;
        if !verified.is_file {
            return Err(format!("隔离下载源文件不是普通文件：{}", item.sandbox_path));
        }
        verified.path
    };
    let mut src_file = open_regular_file_no_follow(Path::new(&canonical_src))?;

    match std::fs::symlink_metadata(target_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err("安全拦截：目标下载目录不可为符号链接或非目录".to_string());
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(target_dir)
                .map_err(|e| format!("无法创建目标下载目录：{e}"))?;
        }
        Err(err) => {
            return Err(format!("无法访问目标下载目录：{err}"));
        }
    }
    let target_dir_str = target_dir
        .to_str()
        .ok_or_else(|| "非法目标下载目录路径".to_string())?;
    let verified_target_dir = browser_policy::verify_local_path(target_dir_str)
        .map_err(|e| format!("安全拦截：目标下载目录包含符号链接或不可访问（{e:?}）"))?;
    if !verified_target_dir.is_dir {
        return Err("目标下载路径不是有效目录".to_string());
    }
    let verified_target_root = Path::new(&verified_target_dir.path);

    let stem = Path::new(&safe_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let ext = Path::new(&safe_name).extension().and_then(|s| s.to_str());

    for idx in 0..=999usize {
        let candidate_name = if idx == 0 {
            safe_name.clone()
        } else {
            match ext {
                Some(e) if !e.is_empty() => format!("{stem} ({idx}).{e}"),
                _ => format!("{stem} ({idx})"),
            }
        };
        let candidate_name = browser_policy::validate_single_segment_filename(&candidate_name)
            .map_err(|e| format!("非法目标文件名：{e}"))?;
        let candidate_path = verified_target_root.join(&candidate_name);

        let mut dst_opts = std::fs::OpenOptions::new();
        dst_opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let flag = unix_o_nofollow_flag();
            if flag != 0 {
                dst_opts.custom_flags(flag);
            }
        }

        match dst_opts.open(&candidate_path) {
            Ok(mut dst_file) => {
                if let Err(err) =
                    std::io::copy(&mut src_file, &mut dst_file).and_then(|_| dst_file.sync_all())
                {
                    drop(dst_file);
                    let _ = std::fs::remove_file(&candidate_path);
                    return Err(format!("导出下载文件写入失败：{err}"));
                }
                return Ok(candidate_path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                continue;
            }
            Err(err) => {
                return Err(format!("安全拦截：无法原子创建导出目标文件：{err}"));
            }
        }
    }

    Err("目标下载目录存在过多同名文件（0..=999 均已占用），已拒绝覆写既有文件".to_string())
}

/// Explicitly exports an isolated sandbox download file to the user's download directory.
/// Delegates to [`export_sandbox_download_to_dir_checked`] with full symlink/TOCTOU/overwrite
/// protection.
pub fn export_sandbox_download_to_dir(
    item: &BrowserSubagentDownloadItem,
    target_dir: &Path,
) -> Result<PathBuf, String> {
    export_sandbox_download_to_dir_checked(item, None, target_dir)
}

/// Collapsible browser subagent timeline card (`BotAssistCard::BrowserSubagentActivity`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserSubagentActivityCard {
    pub card_id: String,
    pub subagent_session_id: String,
    pub browser_session_id: String,
    #[serde(default)]
    pub current_origin: String,
    #[serde(default = "default_awaiting_user_status")]
    pub status: AssistCardStatus,
    #[serde(default)]
    pub status_label: String,
    /// Defaults to collapsed (`false`) so the conversation timeline stays uncluttered.
    #[serde(default)]
    pub expanded: bool,
    #[serde(default)]
    pub steps: Vec<BrowserSubagentStepItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_screenshot_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub latest_screenshot_png: Vec<u8>,
    #[serde(default)]
    pub screenshot_count: usize,
    #[serde(default)]
    pub downloads: Vec<BrowserSubagentDownloadItem>,
    #[serde(default)]
    pub created_at_ms: i64,
}

impl BrowserSubagentActivityCard {
    pub fn new(
        subagent_session_id: impl Into<String>,
        browser_session_id: impl Into<String>,
    ) -> Self {
        let sub_id = subagent_session_id.into();
        let br_id = browser_session_id.into();
        Self {
            card_id: format!("browser_subagent_{sub_id}"),
            subagent_session_id: sub_id,
            browser_session_id: br_id,
            current_origin: String::new(),
            status: AssistCardStatus::AwaitingUser,
            status_label: "运行中".to_string(),
            expanded: false,
            steps: Vec::new(),
            latest_screenshot_path: None,
            latest_screenshot_png: Vec::new(),
            screenshot_count: 0,
            downloads: Vec::new(),
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        }
    }

    pub fn toggle_expanded(&mut self) -> bool {
        self.expanded = !self.expanded;
        self.expanded
    }

    /// Appends or updates a step entry, tracking origin, screenshot count, and status label.
    pub fn push_step(&mut self, step: BrowserSubagentStepItem) {
        if let Some(ref target) = step.target {
            if let Some(origin) = browser_policy::destination_origin(target.trim()) {
                self.current_origin = origin;
            }
        }
        if let Some(ref shot) = step.screenshot_path {
            let trimmed = shot.trim();
            if !trimmed.is_empty() && self.latest_screenshot_path.as_deref() != Some(trimmed) {
                self.latest_screenshot_path = Some(trimmed.to_string());
                self.screenshot_count = self.screenshot_count.saturating_add(1);
            }
        }
        if let Some(existing) = self
            .steps
            .iter_mut()
            .find(|s| s.step_index == step.step_index && s.operation == step.operation)
        {
            *existing = step.clone();
        } else {
            self.steps.push(step.clone());
        }
        let st_lower = step.status.to_ascii_lowercase();
        if st_lower.contains("done") || st_lower.contains("completed") || st_lower == "ok" {
            self.status_label = "执行中".to_string();
        } else if st_lower.contains("takeover") || st_lower.contains("approval") {
            self.status = AssistCardStatus::AwaitingUser;
            self.status_label = "等待确认".to_string();
        } else if st_lower.contains("blocked") || st_lower.contains("denied") {
            self.status_label = "已拦截".to_string();
        } else {
            self.status_label = "执行中".to_string();
        }
    }

    pub fn mark_completed(&mut self) {
        self.status = AssistCardStatus::Completed;
        self.status_label = "已完成".to_string();
    }

    /// Synchronizes isolated sandbox download records while preserving export flags.
    pub fn sync_downloads(&mut self, records: &[SandboxDownloadRecord]) {
        let exported_paths: std::collections::HashSet<String> = self
            .downloads
            .iter()
            .filter(|d| d.exported_to_user_dir)
            .map(|d| d.sandbox_path.clone())
            .collect();
        self.downloads = records
            .iter()
            .map(|rec| {
                let mut item = BrowserSubagentDownloadItem::from_sandbox_record(rec);
                if exported_paths.contains(&item.sandbox_path) {
                    item.exported_to_user_dir = true;
                }
                item
            })
            .collect();
    }

    pub fn mark_download_exported(&mut self, sandbox_path: &str) -> bool {
        if let Some(item) = self
            .downloads
            .iter_mut()
            .find(|d| d.sandbox_path == sandbox_path)
        {
            item.exported_to_user_dir = true;
            true
        } else {
            false
        }
    }

    /// Concise collapsed summary row (steps / current host / screenshots / downloads).
    pub fn summary_line(&self, is_zh: bool) -> String {
        let host = extract_short_host(&self.current_origin);
        let mut parts: Vec<String> = Vec::new();
        if is_zh {
            parts.push("Fabushi 浏览器子代理".to_string());
            parts.push(format!("{} 步", self.steps.len()));
            if !host.is_empty() {
                parts.push(host);
            }
            if self.screenshot_count > 0 {
                parts.push(format!("{} 截图", self.screenshot_count));
            }
            if !self.downloads.is_empty() {
                parts.push(format!("{} 下载", self.downloads.len()));
            }
        } else {
            parts.push("Fabushi Browser Subagent".to_string());
            parts.push(format!("{} step(s)", self.steps.len()));
            if !host.is_empty() {
                parts.push(host);
            }
            if self.screenshot_count > 0 {
                parts.push(format!("{} screenshot(s)", self.screenshot_count));
            }
            if !self.downloads.is_empty() {
                parts.push(format!("{} download(s)", self.downloads.len()));
            }
        }
        parts.join(" · ")
    }
}

fn extract_short_host(origin_or_url: &str) -> String {
    let trimmed = origin_or_url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let display = browser_policy::format_osc8_target(trimmed);
    let combined = format!(
        "{}{}{}",
        display.host_prefix, display.registrable, display.host_suffix
    );
    if !combined.is_empty() {
        combined
    } else {
        trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
            .unwrap_or(trimmed)
            .split('/')
            .next()
            .unwrap_or(trimmed)
            .to_string()
    }
}

/// First-visit unknown domain approval card (`BotAssistCard::BrowserDomainApproval`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserDomainApprovalCard {
    pub card_id: String,
    pub approval_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_session_id: Option<String>,
    pub browser_session_id: String,
    pub origin: String,
    pub host: String,
    #[serde(default)]
    pub is_loopback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_warning: Option<String>,
    #[serde(default = "default_awaiting_user_status")]
    pub status: AssistCardStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_note: Option<String>,
    #[serde(default)]
    pub created_at_ms: i64,
}

impl BrowserDomainApprovalCard {
    pub fn new(
        approval_id: impl Into<String>,
        subagent_session_id: Option<String>,
        browser_session_id: impl Into<String>,
        origin: impl Into<String>,
        host: impl Into<String>,
        is_loopback: bool,
        display_warning: Option<String>,
    ) -> Self {
        let aid = approval_id.into();
        Self {
            card_id: format!("browser_domain_approval_{aid}"),
            approval_id: aid,
            subagent_session_id,
            browser_session_id: browser_session_id.into(),
            origin: origin.into(),
            host: host.into(),
            is_loopback,
            display_warning,
            status: AssistCardStatus::AwaitingUser,
            status_note: None,
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        }
    }

    pub fn display_info(&self) -> DomainApprovalDisplayInfo {
        build_domain_approval_display(
            &self.origin,
            &self.host,
            self.display_warning.as_deref(),
        )
    }

    pub fn apply_decision(&mut self, decision: &OriginApprovalDecision) {
        match decision {
            OriginApprovalDecision::AllowOnce => {
                self.status = AssistCardStatus::Completed;
                self.status_note = Some("已允许本次会话访问".to_string());
            }
            OriginApprovalDecision::AllowAlways => {
                self.status = AssistCardStatus::Completed;
                self.status_note = Some("已永久加入域名白名单".to_string());
            }
            OriginApprovalDecision::Deny { note } => {
                self.status = AssistCardStatus::Denied;
                self.status_note = match note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(n) => Some(format!("已拒绝：{n}")),
                    None => Some("已拒绝访问此域名".to_string()),
                };
            }
        }
    }
}

/// Anti-spoofing domain presentation computed via `browser_policy::format_osc8_target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainApprovalDisplayInfo {
    pub host_prefix: String,
    pub registrable: String,
    pub host_suffix: String,
    pub punycode_host: String,
    pub url_display: String,
    pub has_idn: bool,
    pub had_unsafe_chars: bool,
    pub has_spoof_warning: bool,
    pub warning_text: Option<String>,
}

/// Builds highlighted registrable domain presentation and IDN/bidi spoofing warnings.
pub fn build_domain_approval_display(
    origin: &str,
    host: &str,
    display_warning: Option<&str>,
) -> DomainApprovalDisplayInfo {
    let target = if origin.contains("://") {
        origin.to_string()
    } else if !host.trim().is_empty() {
        format!("https://{}", host.trim())
    } else {
        origin.to_string()
    };
    let osc8 = browser_policy::format_osc8_target(&target);
    let punycode_host = {
        let joined = format!("{}{}{}", osc8.host_prefix, osc8.registrable, osc8.host_suffix);
        if joined.is_empty() {
            host.trim().to_string()
        } else {
            joined
        }
    };
    let explicit_warning = display_warning
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let has_spoof_warning =
        explicit_warning.is_some() || osc8.has_idn || osc8.had_unsafe_chars || osc8.has_userinfo;
    let warning_text = if has_spoof_warning {
        let mut parts: Vec<String> = Vec::new();
        if let Some(w) = explicit_warning {
            parts.push(w);
        }
        if osc8.has_idn {
            parts.push(format!(
                "检测到国际化域名（IDN / 同形字欺骗风险），Punycode 原文：{punycode_host}"
            ));
        }
        if osc8.had_unsafe_chars {
            parts.push("检测到隐藏双向控制符（Bidi / 零宽字符）欺骗风险".to_string());
        }
        if osc8.has_userinfo {
            parts.push("检测到 URL 内嵌凭据段（userinfo@）伪装风险".to_string());
        }
        Some(parts.join("；"))
    } else {
        None
    };
    let registrable = if osc8.registrable.is_empty() {
        host.trim().to_string()
    } else {
        osc8.registrable
    };
    DomainApprovalDisplayInfo {
        host_prefix: osc8.host_prefix,
        registrable,
        host_suffix: osc8.host_suffix,
        punycode_host,
        url_display: osc8.url_display,
        has_idn: osc8.has_idn,
        had_unsafe_chars: osc8.had_unsafe_chars,
        has_spoof_warning,
        warning_text,
    }
}

/// Interactive runtime state for a pending domain approval prompt with 500ms `InputGuard`
/// clickjacking protection and optional user denial note.
#[derive(Debug, Clone)]
pub struct DomainApprovalPromptState {
    pub approval_id: String,
    pub input_guard: InputGuard,
    pub deny_note: String,
}

impl DomainApprovalPromptState {
    /// Arms a new 500ms anti-misclick `InputGuard` starting at `now`.
    pub fn arm(approval_id: impl Into<String>, now: Instant) -> Self {
        Self {
            approval_id: approval_id.into(),
            input_guard: InputGuard::arm(now),
            deny_note: String::new(),
        }
    }

    pub fn is_unlocked(&self, now: Instant) -> bool {
        self.input_guard.is_live_at(now)
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        self.input_guard.tick(now)
    }

    pub fn remaining_guard_ms(&self, now: Instant) -> u64 {
        match self.input_guard.wake_at() {
            Some(until) if until > now => until
                .saturating_duration_since(now)
                .as_millis()
                .min(ACTIVATION_DELAY_MS as u128) as u64,
            _ => 0,
        }
    }

    pub fn set_deny_note(&mut self, note: Option<String>) {
        self.deny_note = note.unwrap_or_default().trim().to_string();
    }

    /// Resolves a user click only after the 500ms `InputGuard` has elapsed.
    /// Automatically attaches `self.deny_note` when denying without an explicit note.
    pub fn try_resolve(
        &mut self,
        decision: OriginApprovalDecision,
        now: Instant,
    ) -> Result<OriginApprovalDecision, String> {
        self.input_guard.tick(now);
        if !self.input_guard.is_live_at(now) {
            let rem = self.remaining_guard_ms(now).max(1);
            return Err(format!(
                "防误点安全保护中（剩余 {rem}ms），请稍候再确认"
            ));
        }
        Ok(match decision {
            OriginApprovalDecision::Deny { note: None } => {
                let trimmed = self.deny_note.trim();
                OriginApprovalDecision::Deny {
                    note: (!trimmed.is_empty()).then(|| trimmed.to_string()),
                }
            }
            other => other,
        })
    }
}

/// Fail-closed check for whether a domain approval `InputGuard` is currently unlocked.
/// Returns `false` whenever the prompt guard is absent (`None`).
pub fn is_domain_approval_prompt_unlocked(
    prompt: Option<&DomainApprovalPromptState>,
    now: Instant,
) -> bool {
    prompt.map(|p| p.is_unlocked(now)).unwrap_or(false)
}

/// Fail-closed domain-approval click resolver over a `card_id -> DomainApprovalPromptState` map.
/// If `card_id` has no armed guard yet, arms a fresh 500ms guard on the spot and rejects the click.
pub fn try_resolve_domain_approval_guard_in_map(
    prompts: &mut std::collections::HashMap<String, DomainApprovalPromptState>,
    card_id: &str,
    decision: OriginApprovalDecision,
    now: Instant,
) -> Result<OriginApprovalDecision, String> {
    let prompt = prompts
        .entry(card_id.to_string())
        .or_insert_with(|| DomainApprovalPromptState::arm(card_id, now));
    prompt.try_resolve(decision, now)
}

/// Visual and behavioral specification for structured HIL takeover banners across chat cards
/// and the right-side live browser header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeoverBannerSpec {
    pub code: &'static str,
    pub accent_rgb: u32,
    pub badge_label: String,
    pub title: String,
    pub guidance: String,
    pub show_vault_fill_button: bool,
    pub is_high_risk: bool,
}

/// Computes differentiated color, badge, guidance, and vault-assist visibility for each `TakeoverReason`.
pub fn takeover_banner_spec(reason: &TakeoverReason, is_zh: bool) -> TakeoverBannerSpec {
    match reason {
        TakeoverReason::DomainApproval {
            origin,
            host,
            is_loopback,
            display_warning,
        } => {
            let target = if !host.trim().is_empty() {
                host.as_str()
            } else {
                origin.as_str()
            };
            let warn = display_warning
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let guidance = if let Some(w) = warn {
                if is_zh {
                    format!("安全告警：{w}。请核实目标域名 {target} 后再决定是否放行。")
                } else {
                    format!("Security warning: {w}. Verify {target} before granting access.")
                }
            } else if *is_loopback {
                if is_zh {
                    format!("本机回环开发服务 {target} 需你确认放行（私网与云元数据仍严格禁止）。")
                } else {
                    format!("Localhost dev service {target} requires confirmation.")
                }
            } else if is_zh {
                format!("Fabushi 浏览器子代理首次请求访问 {target}，请选择本次允许、永久加入白名单或拒绝。")
            } else {
                format!("First-time navigation to {target}. Choose Allow Once, Allow Always, or Deny.")
            };
            TakeoverBannerSpec {
                code: reason.code(),
                accent_rgb: if warn.is_some() { CARD_DANGER } else { CARD_ACCENT },
                badge_label: if is_zh { "域名授权" } else { "Domain Approval" }.to_string(),
                title: if is_zh {
                    format!("请求访问域名 {target}")
                } else {
                    format!("Allow access to {target}")
                },
                guidance,
                show_vault_fill_button: false,
                is_high_risk: warn.is_some(),
            }
        }
        TakeoverReason::Payment { origin, signal } => {
            let host = extract_short_host(origin);
            TakeoverBannerSpec {
                code: reason.code(),
                accent_rgb: CARD_DANGER,
                badge_label: if is_zh {
                    "高危支付确认 · PAYMENT_REQUIRED"
                } else {
                    "Payment Confirmation · PAYMENT_REQUIRED"
                }
                .to_string(),
                title: if is_zh {
                    format!("检测到支付/结账页（{host}），已强制交由你接管")
                } else {
                    format!("Payment page detected on {host} — human confirmation required")
                },
                guidance: if is_zh {
                    format!("命中安全信号（{signal}）。Fabushi 绝不代为支付或填写银行卡，请在右侧实时浏览器亲自核对金额并完成操作，完成后点击「我已完成 / 继续执行」。")
                } else {
                    format!("Signal: {signal}. Complete checkout yourself in the live browser, then click Resume.")
                },
                show_vault_fill_button: false,
                is_high_risk: true,
            }
        }
        TakeoverReason::Login {
            origin,
            signal,
            vault_available,
        } => {
            let host = extract_short_host(origin);
            TakeoverBannerSpec {
                code: reason.code(),
                accent_rgb: CARD_AMBER,
                badge_label: if is_zh { "登录接管" } else { "Login Takeover" }.to_string(),
                title: if is_zh {
                    format!("请在 {host} 完成登录验证")
                } else {
                    format!("Sign in on {host} to continue")
                },
                guidance: if is_zh {
                    if *vault_available {
                        format!("检测到认证页面（{signal}）。请在右侧实时浏览器亲自登录，或点击「从密码库填入」主动使用本地零知识凭据，完成后点击「我已完成 / 继续执行」。")
                    } else {
                        format!("检测到认证页面（{signal}）。请在右侧实时浏览器亲自完成登录或 2FA，完成后点击「我已完成 / 继续执行」。")
                    }
                } else if *vault_available {
                    format!("Auth page detected ({signal}). Sign in via the live browser or click Fill from Vault, then click Resume.")
                } else {
                    format!("Auth page detected ({signal}). Sign in via the live browser, then click Resume.")
                },
                show_vault_fill_button: *vault_available,
                is_high_risk: false,
            }
        }
        TakeoverReason::Captcha { origin, signal } => {
            let host = extract_short_host(origin);
            TakeoverBannerSpec {
                code: reason.code(),
                accent_rgb: CARD_PURPLE,
                badge_label: if is_zh {
                    "人机验证 CAPTCHA"
                } else {
                    "CAPTCHA Challenge"
                }
                .to_string(),
                title: if is_zh {
                    format!("请在实时浏览器亲自完成 {host} 的人机验证")
                } else {
                    format!("Complete the CAPTCHA on {host} in the live browser")
                },
                guidance: if is_zh {
                    format!("检测到反机器人验证（{signal}）。Fabushi 严禁绕过验证码，请由你亲自在右侧实时浏览器完成验证，完成后点击「我已完成 / 继续执行」。")
                } else {
                    format!("Anti-bot challenge detected ({signal}). Complete it directly in the live browser, then click Resume.")
                },
                show_vault_fill_button: false,
                is_high_risk: false,
            }
        }
        TakeoverReason::SensitiveAction {
            origin,
            description,
        } => {
            let host = extract_short_host(origin);
            TakeoverBannerSpec {
                code: reason.code(),
                accent_rgb: CARD_ORANGE,
                badge_label: if is_zh {
                    "敏感操作接管"
                } else {
                    "Sensitive Action"
                }
                .to_string(),
                title: if is_zh {
                    format!("请确认 {host} 上的敏感操作")
                } else {
                    format!("Confirm sensitive action on {host}")
                },
                guidance: if is_zh {
                    format!("{description}。请在右侧实时浏览器核对并操作，完成后点击「我已完成 / 继续执行」。")
                } else {
                    format!("{description}. Verify in the live browser, then click Resume.")
                },
                show_vault_fill_button: false,
                is_high_risk: true,
            }
        }
        TakeoverReason::UserAssist {
            origin,
            description,
        } => {
            let host = extract_short_host(origin);
            TakeoverBannerSpec {
                code: reason.code(),
                accent_rgb: CARD_ACCENT,
                badge_label: if is_zh {
                    "助手请求协助"
                } else {
                    "Assistant Handoff"
                }
                .to_string(),
                title: if is_zh {
                    format!("助手请你协助操作 {host}")
                } else {
                    format!("Assistant needs your help on {host}")
                },
                guidance: if is_zh {
                    format!("{description}。请在右侧实时浏览器完成后点击「我已完成 / 继续执行」。")
                } else {
                    format!("{description}. Complete this step in the live browser, then click Resume.")
                },
                show_vault_fill_button: false,
                is_high_risk: false,
            }
        }
    }
}

/// Returns `true` when a legacy fragmented card (`ClickCaptcha` or `QrLogin`) should be
/// suppressed inside a browser subagent session so login/CAPTCHA converges cleanly into
/// the right-side live browser takeover panel.
pub fn should_suppress_legacy_card_in_subagent_session(
    payload: &AssistCardPayload,
    is_browser_subagent_session: bool,
) -> bool {
    is_browser_subagent_session
        && matches!(
            payload,
            AssistCardPayload::ClickCaptcha { .. } | AssistCardPayload::QrLogin { .. }
        )
}

/// Desktop-native chat timeline cards (browser subagent + MiniApp official AI review).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BotAssistCard {
    /// Collapsible step/artifact summary card for a browser subagent session.
    BrowserSubagentActivity(BrowserSubagentActivityCard),
    /// First-visit domain approval prompt card with IDN anti-spoofing and 500ms InputGuard.
    BrowserDomainApproval(BrowserDomainApprovalCard),
    /// In-chat MiniApp / Hosted-Website Official AI Review & Auto-Publish authorization card.
    MiniAppReviewAuth(super::miniapp_review_card::MiniAppReviewAuthCard),
}

impl BotAssistCard {
    pub fn card_id(&self) -> &str {
        match self {
            Self::BrowserSubagentActivity(c) => &c.card_id,
            Self::BrowserDomainApproval(c) => &c.card_id,
            Self::MiniAppReviewAuth(c) => &c.card_id,
        }
    }

    pub fn status(&self) -> AssistCardStatus {
        match self {
            Self::BrowserSubagentActivity(c) => c.status,
            Self::BrowserDomainApproval(c) => c.status,
            Self::MiniAppReviewAuth(c) => c.status(),
        }
    }

    pub fn origin(&self) -> &str {
        match self {
            Self::BrowserSubagentActivity(c) => &c.current_origin,
            Self::BrowserDomainApproval(c) => &c.origin,
            Self::MiniAppReviewAuth(c) => &c.target_display,
        }
    }

    pub fn browser_session_id(&self) -> &str {
        match self {
            Self::BrowserSubagentActivity(c) => &c.browser_session_id,
            Self::BrowserDomainApproval(c) => &c.browser_session_id,
            Self::MiniAppReviewAuth(_) => "",
        }
    }
}

type CachedAssistImageEntry = (u64, usize, Arc<gpui::RenderImage>);

static ASSIST_RENDER_IMAGE_CACHE: OnceLock<Mutex<VecDeque<CachedAssistImageEntry>>> =
    OnceLock::new();

fn hash_bytes_fast(bytes: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Synchronously decodes raw PNG/JPEG/WebP bytes into a BGRA8 [`gpui::RenderImage`]
/// with a bounded in-memory cache so QR codes, click captchas, and live browser cards
/// render crisply on Frame 1 without async `ImageAssetLoader` blank frames.
pub fn cached_png_render_image(bytes: &[u8]) -> Option<Arc<gpui::RenderImage>> {
    if bytes.is_empty() {
        return None;
    }
    let key_hash = hash_bytes_fast(bytes);
    let key_len = bytes.len();
    let cache = ASSIST_RENDER_IMAGE_CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(64)));
    {
        let guard = cache.lock();
        if let Some((_, _, img)) = guard
            .iter()
            .rev()
            .find(|(h, l, _)| *h == key_hash && *l == key_len)
        {
            return Some(Arc::clone(img));
        }
    }

    let decoded = crate::views::browser::cdp_surface::decode_png_to_render_image(bytes)
        .map(|(img, _)| img)
        .ok()
        .or_else(|| {
            let dyn_img = image::load_from_memory(bytes).ok()?;
            let mut rgba = dyn_img.into_rgba8();
            let (w, h) = rgba.dimensions();
            if w == 0 || h == 0 {
                return None;
            }
            for pixel in rgba.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            Some(Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
                rgba,
            )])))
        })?;

    let mut guard = cache.lock();
    if guard.len() >= 24 {
        if let Some((_, _, evicted)) = guard.pop_front() {
            evicted_assist_card_images().lock().push(evicted);
        }
    }
    guard.push_back((key_hash, key_len, Arc::clone(&decoded)));
    Some(decoded)
}

fn evicted_assist_card_images() -> &'static Mutex<Vec<Arc<gpui::RenderImage>>> {
    static EVICTED: OnceLock<Mutex<Vec<Arc<gpui::RenderImage>>>> = OnceLock::new();
    EVICTED.get_or_init(|| Mutex::new(Vec::new()))
}

/// Drains evicted assist-card preview textures so the stage can call `window.drop_image(...)`
/// and free Metal/GPU texture memory instead of leaking atlas slots.
pub(crate) fn drain_evicted_assist_card_images() -> Vec<Arc<gpui::RenderImage>> {
    let mut guard = evicted_assist_card_images().lock();
    if guard.is_empty() {
        Vec::new()
    } else {
        std::mem::take(&mut *guard)
    }
}

/// Non-secret local card model embedded inside `MessageContent::LocalBotAssistCard`.
/// NEVER holds plaintext user credentials.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BotAssistCardModel {
    pub payload: AssistCardPayload,
    /// Optional desktop-native browser subagent card (`BrowserSubagentActivity` / `BrowserDomainApproval`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_card: Option<BotAssistCard>,
    /// Optional structured takeover reason attached to `BrowserLivePreview` takeover cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover_reason: Option<TakeoverReason>,
}

impl BotAssistCardModel {
    pub fn new(payload: AssistCardPayload) -> Self {
        Self {
            payload,
            subagent_card: None,
            takeover_reason: None,
        }
    }

    pub fn from_payload(payload: AssistCardPayload) -> Self {
        Self::new(payload)
    }

    pub fn with_takeover_reason(mut self, reason: Option<TakeoverReason>) -> Self {
        self.takeover_reason = reason;
        self
    }

    pub fn from_subagent_card(card: BotAssistCard) -> Self {
        let (card_id, session_id, origin, status, status_label, created_at_ms) = match &card {
            BotAssistCard::BrowserSubagentActivity(c) => (
                c.card_id.clone(),
                c.browser_session_id.clone(),
                c.current_origin.clone(),
                c.status,
                c.status_label.clone(),
                c.created_at_ms,
            ),
            BotAssistCard::BrowserDomainApproval(c) => (
                c.card_id.clone(),
                c.browser_session_id.clone(),
                c.origin.clone(),
                c.status,
                "等待域名授权".to_string(),
                c.created_at_ms,
            ),
            BotAssistCard::MiniAppReviewAuth(c) => (
                c.card_id.clone(),
                c.draft_id.clone(),
                c.target_display.clone(),
                c.status(),
                c.app_name.clone(),
                c.created_at_ms,
            ),
        };
        let payload = AssistCardPayload::BrowserLivePreview {
            card_id,
            task_id: session_id.clone(),
            session_id,
            chat_id: None,
            origin: origin.clone(),
            target_url: origin,
            page_title: String::new(),
            status_label,
            reason: None,
            png_bytes: Vec::new(),
            status,
            status_note: None,
            created_at_ms,
        };
        Self {
            payload,
            subagent_card: Some(card),
            takeover_reason: None,
        }
    }

    pub fn card_id(&self) -> &str {
        if let Some(ref sc) = self.subagent_card {
            sc.card_id()
        } else {
            self.payload.card_id()
        }
    }

    pub fn status(&self) -> AssistCardStatus {
        if let Some(ref sc) = self.subagent_card {
            sc.status()
        } else {
            self.payload.status()
        }
    }

    pub fn origin(&self) -> &str {
        if let Some(ref sc) = self.subagent_card {
            return sc.origin();
        }
        match &self.payload {
            AssistCardPayload::VaultLogin { origin, .. }
            | AssistCardPayload::ReuseConfirm { origin, .. }
            | AssistCardPayload::QrLogin { origin, .. }
            | AssistCardPayload::ClickCaptcha { origin, .. }
            | AssistCardPayload::BrowserLivePreview { origin, .. } => origin,
            AssistCardPayload::ConnectorAction { app_id, .. } => app_id,
        }
    }

    pub fn is_login_editable(&self) -> bool {
        self.subagent_card.is_none()
            && matches!(
                self.payload,
                AssistCardPayload::VaultLogin {
                    status: AssistCardStatus::AwaitingUser | AssistCardStatus::TimedOutResumable,
                    ..
                }
            )
    }

    pub fn apply_status_update(
        &mut self,
        new_status: AssistCardStatus,
        status_note: Option<String>,
        new_credential_id: Option<String>,
        new_account_hint: Option<String>,
        new_redirected_url: Option<String>,
    ) {
        if let Some(ref mut sc) = self.subagent_card {
            match sc {
                BotAssistCard::BrowserSubagentActivity(act) => {
                    act.status = new_status;
                    if let Some(ref note) = status_note {
                        act.status_label = note.clone();
                    }
                }
                BotAssistCard::BrowserDomainApproval(apr) => {
                    apr.status = new_status;
                    if status_note.is_some() {
                        apr.status_note = status_note.clone();
                    }
                }
                BotAssistCard::MiniAppReviewAuth(review) => {
                    if let Some(ref note) = status_note {
                        review.live_step_label = note.clone();
                    }
                }
            }
        }
        self.payload.set_status(new_status, status_note);
        match &mut self.payload {
            AssistCardPayload::VaultLogin {
                saved_credential_id,
                saved_account_hint,
                ..
            } => {
                if let Some(cid) = new_credential_id {
                    *saved_credential_id = Some(cid);
                }
                if let Some(hint) = new_account_hint {
                    *saved_account_hint = Some(hint);
                }
            }
            AssistCardPayload::QrLogin { redirected_url, .. } => {
                if let Some(url) = new_redirected_url {
                    *redirected_url = Some(url);
                }
            }
            AssistCardPayload::BrowserLivePreview { target_url, .. } => {
                if let Some(url) = new_redirected_url {
                    if !url.trim().is_empty() {
                        *target_url = url;
                    }
                }
            }
            AssistCardPayload::ReuseConfirm { .. }
            | AssistCardPayload::ClickCaptcha { .. }
            | AssistCardPayload::ConnectorAction { .. } => {}
        }
    }

    pub fn refresh_qr_image(&mut self, png: Vec<u8>, countdown: u32, attempt: u32) -> bool {
        if let AssistCardPayload::QrLogin {
            png_bytes,
            countdown_secs,
            poll_attempt,
            ..
        } = &mut self.payload
        {
            *png_bytes = png;
            *countdown_secs = countdown;
            *poll_attempt = attempt;
            true
        } else {
            false
        }
    }
}

impl From<AssistCardPayload> for BotAssistCardModel {
    fn from(payload: AssistCardPayload) -> Self {
        Self::new(payload)
    }
}

/// Active input field within Card 1 (`VaultLogin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BotAssistLoginField {
    Username,
    Password,
    TotpSecret,
}

impl BotAssistLoginField {
    pub fn next(self) -> Self {
        match self {
            Self::Username => Self::Password,
            Self::Password => Self::TotpSecret,
            Self::TotpSecret => Self::Username,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Username => Self::TotpSecret,
            Self::Password => Self::Username,
            Self::TotpSecret => Self::Password,
        }
    }
}

/// Ephemeral in-memory draft for Card 1 (`VaultLogin`).
/// Zeroized on submit, clear, or drop; `Debug` redacts all secret fields.
pub struct BotAssistLoginDraft {
    pub username: Zeroizing<String>,
    pub password: Zeroizing<String>,
    pub totp_secret: Zeroizing<String>,
    pub show_password: bool,
    pub allow_auto_reuse: bool,
    pub active_field: Option<BotAssistLoginField>,
    pub error_note: Option<String>,
}

impl Default for BotAssistLoginDraft {
    fn default() -> Self {
        Self::new(true)
    }
}

impl std::fmt::Debug for BotAssistLoginDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotAssistLoginDraft")
            .field("username", &"[REDACTED]")
            .field("password", &"[REDACTED]")
            .field("has_totp", &(!self.totp_secret.is_empty()))
            .field("show_password", &self.show_password)
            .field("allow_auto_reuse", &self.allow_auto_reuse)
            .field("active_field", &self.active_field)
            .field("error_note", &self.error_note)
            .finish()
    }
}

impl Drop for BotAssistLoginDraft {
    fn drop(&mut self) {
        self.zeroize_secrets();
    }
}

impl BotAssistLoginDraft {
    pub fn new(allow_auto_reuse: bool) -> Self {
        Self {
            username: Zeroizing::new(String::new()),
            password: Zeroizing::new(String::new()),
            totp_secret: Zeroizing::new(String::new()),
            show_password: false,
            allow_auto_reuse,
            active_field: None,
            error_note: None,
        }
    }

    pub fn for_payload(payload: &AssistCardPayload) -> Self {
        let allow_auto = match payload {
            AssistCardPayload::VaultLogin {
                suggested_reuse_policy,
                is_high_sensitivity,
                ..
            } => !*is_high_sensitivity && *suggested_reuse_policy == ReusePolicy::AutoReuse,
            _ => false,
        };
        Self::new(allow_auto)
    }

    pub fn zeroize_secrets(&mut self) {
        self.username.zeroize();
        self.password.zeroize();
        self.totp_secret.zeroize();
    }

    pub fn clear_and_zeroize(&mut self) {
        self.zeroize_secrets();
        self.show_password = false;
        self.active_field = None;
        self.error_note = None;
    }

    pub fn field_text(&self, field: BotAssistLoginField) -> &str {
        match field {
            BotAssistLoginField::Username => &self.username,
            BotAssistLoginField::Password => &self.password,
            BotAssistLoginField::TotpSecret => &self.totp_secret,
        }
    }

    pub fn active_text(&self) -> &str {
        match self.active_field {
            Some(field) => self.field_text(field),
            None => "",
        }
    }

    fn active_field_mut(&mut self) -> Option<&mut Zeroizing<String>> {
        match self.active_field {
            Some(BotAssistLoginField::Username) => Some(&mut self.username),
            Some(BotAssistLoginField::Password) => Some(&mut self.password),
            Some(BotAssistLoginField::TotpSecret) => Some(&mut self.totp_secret),
            None => None,
        }
    }

    /// Inserts sanitized committed/pasted text (supporting UTF-8 / CJK) into the active field.
    pub fn insert_text(&mut self, raw_text: &str) -> bool {
        let clean = Zeroizing::new(sanitize_paste_text(raw_text, false));
        if clean.is_empty() {
            return false;
        }
        let Some(target) = self.active_field_mut() else {
            return false;
        };
        target.push_str(&clean);
        self.error_note = None;
        true
    }

    /// Deletes the trailing Unicode scalar character (or previous word if `delete_word`) in the active field.
    pub fn backspace(&mut self, delete_word: bool) -> bool {
        let Some(target) = self.active_field_mut() else {
            return false;
        };
        let changed = if delete_word {
            delete_prev_word(target)
        } else {
            pop_last_char(target)
        };
        if changed {
            self.error_note = None;
        }
        changed
    }

    /// Zeroizes and clears only the currently focused field.
    pub fn clear_active_field(&mut self) -> bool {
        let Some(target) = self.active_field_mut() else {
            return false;
        };
        target.zeroize();
        self.error_note = None;
        true
    }

    /// Always returns `"•"` bullet masking matching password char length.
    pub fn masked_password(&self) -> String {
        mask_secret_bullets(&self.password)
    }

    /// Returns plaintext password when `show_password` is toggled on, otherwise `"•"` bullets.
    pub fn password_display(&self) -> String {
        if self.show_password {
            self.password.to_string()
        } else {
            self.masked_password()
        }
    }

    /// Cycles focus across `Username -> Password -> TotpSecret` (or reverse when `reverse == true`).
    pub fn cycle_field(&mut self, reverse: bool) -> BotAssistLoginField {
        let next = match (self.active_field, reverse) {
            (None, false) => BotAssistLoginField::Username,
            (None, true) => BotAssistLoginField::TotpSecret,
            (Some(cur), false) => cur.next(),
            (Some(cur), true) => cur.prev(),
        };
        self.active_field = Some(next);
        next
    }

    /// Extracts a `LocalLoginSubmission` while zeroizing all sensitive buffers in `self`.
    pub fn take_submission(
        &mut self,
        card_id: impl Into<String>,
    ) -> Result<LocalLoginSubmission, String> {
        let trimmed_user = self.username.trim();
        if trimmed_user.is_empty() {
            let msg = "请输入账号 / 用户名".to_string();
            self.error_note = Some(msg.clone());
            return Err(msg);
        }
        if self.password.is_empty() {
            let msg = "请输入登录密码".to_string();
            self.error_note = Some(msg.clone());
            return Err(msg);
        }

        let username = if trimmed_user.len() == self.username.len() {
            std::mem::take(&mut self.username)
        } else {
            let u = Zeroizing::new(trimmed_user.to_string());
            self.username.zeroize();
            u
        };
        let password = std::mem::take(&mut self.password);
        let totp_trimmed = self.totp_secret.trim();
        let totp_secret = if totp_trimmed.is_empty() {
            self.totp_secret.zeroize();
            None
        } else if totp_trimmed.len() == self.totp_secret.len() {
            Some(std::mem::take(&mut self.totp_secret))
        } else {
            let t = Zeroizing::new(totp_trimmed.to_string());
            self.totp_secret.zeroize();
            Some(t)
        };

        self.zeroize_secrets();
        self.show_password = false;
        self.active_field = None;
        self.error_note = None;

        Ok(LocalLoginSubmission {
            card_id: card_id.into(),
            username,
            password,
            totp_secret,
            account_hint: None,
            allow_auto_reuse: self.allow_auto_reuse,
        })
    }
}

/// Masks a string with `"•"` bullets preserving Unicode character count.
pub fn mask_secret_bullets(raw: &str) -> String {
    "•".repeat(raw.chars().count())
}

/// Ephemeral click coordinate draft for Card 4 (`ClickCaptcha`).
#[derive(Debug, Clone, Default)]
pub struct BotAssistClickDraft {
    pub points: Vec<NormalizedClickPoint>,
    pub image_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
}

impl BotAssistClickDraft {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_point(&mut self, point: NormalizedClickPoint, max_clicks: u8) {
        let clamped = point.clamped();
        let cap = usize::from(max_clicks.max(1));
        if cap == 1 {
            self.points.clear();
            self.points.push(clamped);
        } else if self.points.len() < cap {
            self.points.push(clamped);
        }
    }

    pub fn clear(&mut self) {
        self.points.clear();
    }
}

/// Converts a window-space pixel click position against `bounds` into normalized `[0.0, 1.0]` coordinates.
pub fn pixel_to_normalized_click_point(
    click_pos: Point<Pixels>,
    bounds: Bounds<Pixels>,
) -> NormalizedClickPoint {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 0.0 || h <= 0.0 {
        return NormalizedClickPoint::new(0.0, 0.0);
    }
    let nx = (f32::from(click_pos.x - bounds.origin.x) / w) as f64;
    let ny = (f32::from(click_pos.y - bounds.origin.y) / h) as f64;
    NormalizedClickPoint::new(nx, ny)
}

/// Computes deterministic display `(width, height)` in pixels for an `ElementRect` inside a card.
pub fn compute_captcha_display_size(rect: &ElementRect) -> (f32, f32) {
    let max_w = 296.0_f32;
    let raw_w = if rect.width.is_finite() && rect.width > 1.0 {
        rect.width as f32
    } else {
        296.0
    };
    let raw_h = if rect.height.is_finite() && rect.height > 1.0 {
        rect.height as f32
    } else {
        160.0
    };
    let aspect = (raw_w / raw_h).clamp(0.4, 3.2);
    let disp_w = raw_w.clamp(180.0, max_w);
    let disp_h = (disp_w / aspect).clamp(96.0, 220.0);
    (disp_w, disp_h)
}

/// User actions emitted by any of the Bot Assist GPUI cards.
#[derive(Debug, Clone)]
pub enum BotAssistCardAction {
    FocusLoginField {
        card_id: String,
        field: BotAssistLoginField,
    },
    ToggleShowPassword {
        card_id: String,
    },
    ToggleAutoReuse {
        card_id: String,
    },
    SubmitLogin {
        card_id: String,
    },
    ApproveReuse {
        card_id: String,
        approved: bool,
    },
    CancelCard {
        card_id: String,
    },
    ClickCaptchaPoint {
        card_id: String,
        point: NormalizedClickPoint,
    },
    ResetCaptchaClicks {
        card_id: String,
    },
    SubmitCaptchaClicks {
        card_id: String,
    },
    OpenBrowserPreview {
        card_id: String,
        session_id: String,
        target_url: String,
    },
    /// OpenBot `BrowserTakeoverCard` primary completion ("我已完成" / "I'm done"):
    /// returns browser control to the AI agent and resolves the takeover card.
    CompleteBrowserTakeover {
        card_id: String,
        session_id: String,
    },
    /// OpenBot `BrowserTakeoverCard` cancel ("取消" / "Cancel"):
    /// cancels the paused browser automation step and resolves the takeover card.
    CancelBrowserTakeover {
        card_id: String,
        session_id: String,
    },
    /// Jumps directly from an inline connector reconnect card into Marketplace > Apps > AppDetail.
    OpenConnectorPage {
        card_id: String,
        app_id: String,
    },
    /// Triggers one-click silent probe/refresh or re-authorization (or scope selection) for a connector.
    RefreshOrReauthConnector {
        card_id: String,
        app_id: String,
    },
    /// Toggles collapsed/expanded detail view of `BotAssistCard::BrowserSubagentActivity`.
    ToggleSubagentActivityExpanded {
        card_id: String,
    },
    /// Explicitly exports an isolated sandbox download file to the user's Downloads directory.
    ExportSubagentDownload {
        card_id: String,
        sandbox_path: String,
        file_name: String,
    },
    /// Updates optional denial note on a pending `BotAssistCard::BrowserDomainApproval` prompt.
    SetDomainApprovalDenyNote {
        card_id: String,
        note: Option<String>,
    },
    /// Submits AllowOnce / AllowAlways / Deny decision for a pending domain approval prompt.
    ResolveDomainApproval {
        card_id: String,
        approval_id: String,
        decision: OriginApprovalDecision,
    },
    /// User-initiated credential vault fill assist button during a Login takeover (`vault_available == true`).
    FillFromCredentialVault {
        card_id: String,
        session_id: String,
        origin: String,
    },
    /// Direct user click on the in-chat MiniApp Official AI Review authorization card (`Approve` / `Cancel`).
    MiniAppReviewConsent {
        card_id: String,
        draft_id: String,
        approved: bool,
    },
    /// User clicked "Retry Review" or "Retry Publish" on the in-chat MiniApp review card.
    MiniAppReviewRetry {
        card_id: String,
        draft_id: String,
    },
    /// User clicked "Auto-Fix with AI" on a NeedsFixes/Failed in-chat MiniApp review card.
    MiniAppReviewAskBotFix {
        card_id: String,
        draft_id: String,
    },
    /// User clicked "Open Now" on a Published in-chat MiniApp review card.
    MiniAppReviewOpenApp {
        app_id: String,
        slug: String,
    },
    /// User clicked "View App Store" on a Published / PrivatePublished in-chat MiniApp review card.
    MiniAppReviewOpenStore,
    /// User clicked "Configure AI Provider" when no usable local LLM is configured.
    MiniAppReviewOpenSettings,
    /// User clicked "Verify Domain Now" on an in-chat PendingDomainVerification card.
    MiniAppReviewVerifyDomain {
        card_id: String,
        draft_id: String,
        challenge_id: String,
        method: Option<String>,
    },
    /// User clicked "Copy Token" on an in-chat PendingDomainVerification card.
    MiniAppReviewCopyText {
        text: String,
        label: String,
    },
}

#[allow(clippy::too_many_arguments)]
pub fn render_bot_assist_card<V: 'static>(
    card: &BotAssistCardModel,
    login_draft: Option<&BotAssistLoginDraft>,
    active_login_field: Option<BotAssistLoginField>,
    ime_preedit: Option<&str>,
    click_draft: Option<&BotAssistClickDraft>,
    domain_prompt: Option<&DomainApprovalPromptState>,
    agent_name: Option<&str>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    if let Some(ref subagent_card) = card.subagent_card {
        return match subagent_card {
            BotAssistCard::BrowserSubagentActivity(act) => {
                render_browser_subagent_activity_card(act, palette, lang_id, cx, on_action)
            }
            BotAssistCard::BrowserDomainApproval(apr) => render_browser_domain_approval_card(
                apr,
                domain_prompt,
                palette,
                lang_id,
                cx,
                on_action,
            ),
            BotAssistCard::MiniAppReviewAuth(review) => {
                super::miniapp_review_card::render_miniapp_review_auth_card(
                    review, palette, lang_id, cx, on_action,
                )
            }
        };
    }
    match &card.payload {
        AssistCardPayload::VaultLogin {
            card_id,
            origin,
            site_title,
            suggested_reuse_policy,
            is_high_sensitivity,
            status,
            status_note,
            saved_account_hint,
            ..
        } => render_vault_login_card(
            card_id,
            origin,
            site_title,
            *suggested_reuse_policy,
            *is_high_sensitivity,
            *status,
            status_note.as_deref(),
            saved_account_hint.as_deref(),
            login_draft,
            active_login_field,
            ime_preedit,
            palette,
            cx,
            on_action,
        ),
        AssistCardPayload::ReuseConfirm {
            card_id,
            origin,
            account_hint,
            has_totp,
            require_biometric_hint,
            status,
            status_note,
            ..
        } => render_reuse_confirm_card(
            card_id,
            origin,
            account_hint,
            *has_totp,
            *require_biometric_hint,
            *status,
            status_note.as_deref(),
            cx,
            on_action,
        ),
        AssistCardPayload::QrLogin {
            card_id,
            session_id,
            origin,
            png_bytes,
            countdown_secs,
            refresh_interval_secs,
            poll_attempt,
            status,
            status_note,
            redirected_url,
            ..
        } => render_qr_login_card(
            card_id,
            session_id,
            origin,
            png_bytes,
            *countdown_secs,
            *refresh_interval_secs,
            *poll_attempt,
            *status,
            status_note.as_deref(),
            redirected_url.as_deref(),
            cx,
            on_action,
        ),
        AssistCardPayload::ClickCaptcha {
            card_id,
            origin,
            png_bytes,
            element_rect,
            instruction,
            max_clicks,
            status,
            status_note,
            ..
        } => render_click_captcha_card(
            card_id,
            origin,
            png_bytes,
            element_rect,
            instruction,
            *max_clicks,
            *status,
            status_note.as_deref(),
            click_draft,
            cx,
            on_action,
        ),
        AssistCardPayload::BrowserLivePreview {
            card_id,
            session_id,
            origin,
            target_url,
            page_title,
            status_label,
            reason,
            png_bytes,
            status,
            status_note,
            ..
        } => render_browser_live_preview_card(
            card_id,
            session_id,
            origin,
            target_url,
            page_title,
            status_label,
            reason.as_deref(),
            card.takeover_reason.as_ref(),
            png_bytes,
            *status,
            status_note.as_deref(),
            agent_name,
            palette,
            lang_id,
            cx,
            on_action,
        ),
        AssistCardPayload::ConnectorAction {
            card_id,
            app_id,
            connector_id,
            connector_name,
            account_label,
            issue_kind,
            error_code,
            reason,
            status,
            status_note,
            ..
        } => render_connector_action_card(
            card_id,
            app_id,
            connector_id,
            connector_name,
            account_label.as_deref(),
            *issue_kind,
            error_code.as_deref(),
            reason,
            *status,
            status_note.as_deref(),
            palette,
            lang_id,
            cx,
            on_action,
        ),
    }
}

fn card_shell_container(width_px: f32) -> Div {
    div()
        .w(px(width_px))
        .max_w(px(360.0))
        .p(px(12.0))
        .rounded(px(12.0))
        .bg(rgb(CARD_BG_DARK))
        .border_1()
        .border_color(rgb(CARD_BORDER_DARK))
        .flex()
        .flex_col()
        .gap(px(9.0))
}

fn render_card_header(
    badge_text: &str,
    title_text: &str,
    origin: &str,
    badge_color: u32,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .w(px(20.0))
                                .h(px(20.0))
                                .rounded(px(6.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(badge_color, 0.16))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon(IconName::Lock, 11.0, badge_color)),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(CARD_TEXT_PRIMARY))
                                .child(title_text.to_string()),
                        ),
                )
                .child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(badge_color, 0.14))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(badge_color, 0.32))
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(badge_color))
                        .child(badge_text.to_string()),
                ),
        )
        .child(
            div()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .bg(rgb(CARD_PILL_BG_DARK))
                .border_1()
                .border_color(rgb(CARD_BORDER_DARK))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0xCBD5E1))
                .truncate()
                .child(origin.to_string()),
        )
        .into_any_element()
}

fn render_collapsed_status_badge(
    ok: bool,
    headline: &str,
    subline: Option<String>,
) -> AnyElement {
    let tone = if ok { CARD_SUCCESS } else { CARD_TEXT_SECONDARY };
    div()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .bg(TdesktopThemePalette::rgba_with_alpha(tone, 0.12))
        .border_1()
        .border_color(TdesktopThemePalette::rgba_with_alpha(tone, 0.35))
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(tone))
                .child(headline.to_string()),
        )
        .when_some(subline, |el, sub| {
            el.child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(CARD_TEXT_SECONDARY))
                    .truncate()
                    .child(sub),
            )
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_vault_login_card<V: 'static>(
    card_id: &str,
    origin: &str,
    site_title: &str,
    suggested_reuse_policy: ReusePolicy,
    is_high_sensitivity: bool,
    status: AssistCardStatus,
    status_note: Option<&str>,
    saved_account_hint: Option<&str>,
    login_draft: Option<&BotAssistLoginDraft>,
    active_login_field: Option<BotAssistLoginField>,
    ime_preedit: Option<&str>,
    palette: &TdesktopThemePalette,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let header_title = if site_title.trim().is_empty() {
        "安全登录凭据".to_string()
    } else {
        format!("安全登录 · {}", site_title.trim())
    };
    let mut root = card_shell_container(328.0).child(render_card_header(
        "LOCAL VAULT",
        &header_title,
        origin,
        if is_high_sensitivity {
            CARD_AMBER
        } else {
            CARD_ACCENT
        },
    ));

    match status {
        AssistCardStatus::SavedAndLoggedIn | AssistCardStatus::Completed => {
            let hint_line = saved_account_hint
                .filter(|s| !s.trim().is_empty())
                .map(|h| format!("已绑定账号：{}", h));
            return root
                .child(render_collapsed_status_badge(
                    true,
                    "✓ 安全存储 · 登录信息已保存 / 已登录",
                    hint_line,
                ))
                .into_any_element();
        }
        AssistCardStatus::Cancelled | AssistCardStatus::Expired | AssistCardStatus::Denied => {
            let label = match status {
                AssistCardStatus::Expired => "登录卡片已过期",
                AssistCardStatus::Denied => "登录请求已拒绝",
                _ => "已取消本地凭据录入",
            };
            return root
                .child(render_collapsed_status_badge(
                    false,
                    label,
                    status_note.map(str::to_string),
                ))
                .into_any_element();
        }
        AssistCardStatus::ApprovedAndFilling => {
            return root
                .child(render_collapsed_status_badge(
                    true,
                    "✓ 正在本地安全填充并登录...",
                    status_note.map(str::to_string),
                ))
                .into_any_element();
        }
        AssistCardStatus::AwaitingUser | AssistCardStatus::TimedOutResumable => {}
    }

    let default_auto_reuse = !is_high_sensitivity && suggested_reuse_policy == ReusePolicy::AutoReuse;
    let allow_auto_reuse = login_draft
        .map(|d| d.allow_auto_reuse)
        .unwrap_or(default_auto_reuse);
    let show_password = login_draft.is_some_and(|d| d.show_password);
    let username_val = login_draft.map(|d| d.username.as_str()).unwrap_or("");
    let password_val = login_draft.map(|d| d.password.as_str()).unwrap_or("");
    let totp_val = login_draft.map(|d| d.totp_secret.as_str()).unwrap_or("");
    let err_note = login_draft.and_then(|d| d.error_note.as_deref());

    let mut preview_pal = *palette;
    preview_pal.accent = CARD_ACCENT;
    preview_pal.text_primary = CARD_TEXT_PRIMARY;
    preview_pal.text_secondary = CARD_TEXT_SECONDARY;

    let cid_u = card_id.to_string();
    let cid_p = card_id.to_string();
    let cid_eye = card_id.to_string();
    let cid_t = card_id.to_string();
    let cid_reuse = card_id.to_string();
    let cid_submit = card_id.to_string();
    let cid_cancel = card_id.to_string();

    let act_u = on_action.clone();
    let act_p = on_action.clone();
    let act_eye = on_action.clone();
    let act_t = on_action.clone();
    let act_reuse = on_action.clone();
    let act_submit = on_action.clone();
    let act_cancel = on_action;

    let user_focused = active_login_field == Some(BotAssistLoginField::Username);
    let pass_focused = active_login_field == Some(BotAssistLoginField::Password);
    let totp_focused = active_login_field == Some(BotAssistLoginField::TotpSecret);

    root = root
        .child(render_login_input_box(
            format!("bot-vault-user-{}", card_id),
            "账号 / 用户名",
            username_val,
            if user_focused { ime_preedit } else { None },
            "请输入账号、邮箱或手机号",
            user_focused,
            false,
            None,
            preview_pal,
            cx,
            move |this, cx| {
                act_u(
                    this,
                    InteractiveCardAction::BotAssist(BotAssistCardAction::FocusLoginField {
                        card_id: cid_u.clone(),
                        field: BotAssistLoginField::Username,
                    }),
                    cx,
                );
            },
        ))
        .child(render_login_input_box(
            format!("bot-vault-pass-{}", card_id),
            "密码",
            password_val,
            if pass_focused { ime_preedit } else { None },
            "仅保存在本地加密保险库",
            pass_focused,
            !show_password,
            Some((
                format!("bot-vault-eye-{}", card_id),
                if show_password { "隐藏" } else { "显示" },
                Box::new(move |this, cx| {
                    act_eye(
                        this,
                        InteractiveCardAction::BotAssist(BotAssistCardAction::ToggleShowPassword {
                            card_id: cid_eye.clone(),
                        }),
                        cx,
                    );
                }),
            )),
            preview_pal,
            cx,
            move |this, cx| {
                act_p(
                    this,
                    InteractiveCardAction::BotAssist(BotAssistCardAction::FocusLoginField {
                        card_id: cid_p.clone(),
                        field: BotAssistLoginField::Password,
                    }),
                    cx,
                );
            },
        ))
        .child(render_login_input_box(
            format!("bot-vault-totp-{}", card_id),
            "2FA TOTP 密钥（可选）",
            totp_val,
            if totp_focused { ime_preedit } else { None },
            "Base32 密钥或 otpauth:// URI",
            totp_focused,
            false,
            None,
            preview_pal,
            cx,
            move |this, cx| {
                act_t(
                    this,
                    InteractiveCardAction::BotAssist(BotAssistCardAction::FocusLoginField {
                        card_id: cid_t.clone(),
                        field: BotAssistLoginField::TotpSecret,
                    }),
                    cx,
                );
            },
        ))
        .child(
            div()
                .id(SharedString::from(format!("bot-vault-reuse-{}", card_id)))
                .cursor_pointer()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(rgb(CARD_FIELD_BG_DARK))
                .border_1()
                .border_color(rgb(if allow_auto_reuse && is_high_sensitivity {
                    CARD_AMBER
                } else {
                    CARD_BORDER_DARK
                }))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_reuse(
                            this,
                            InteractiveCardAction::BotAssist(BotAssistCardAction::ToggleAutoReuse {
                                card_id: cid_reuse.clone(),
                            }),
                            cx,
                        );
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .child(
                            div()
                                .w(px(15.0))
                                .h(px(15.0))
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(rgb(if allow_auto_reuse {
                                    CARD_ACCENT
                                } else {
                                    CARD_TEXT_SECONDARY
                                }))
                                .when(allow_auto_reuse, |el| {
                                    el.bg(rgb(CARD_ACCENT))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(tg_icon(IconName::SelectCheck, 9.0, 0xFFFFFF))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(CARD_TEXT_PRIMARY))
                                .child("允许 Bot 自动复用"),
                        ),
                )
                .when(is_high_sensitivity, |el| {
                    el.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(CARD_AMBER))
                            .child("⚠ 支付/云控制台高敏域名：建议每次弹窗确认"),
                    )
                }),
        );

    if let Some(err) = err_note {
        root = root.child(
            div()
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(CARD_DANGER, 0.14))
                .border_1()
                .border_color(TdesktopThemePalette::rgba_with_alpha(CARD_DANGER, 0.45))
                .text_size(px(11.0))
                .text_color(rgb(CARD_DANGER))
                .child(err.to_string()),
        );
    }

    if status == AssistCardStatus::TimedOutResumable {
        let timeout_msg = status_note
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("上轮已超时，补填后将自动保存并续跑");
        root = root.child(
            div()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(CARD_AMBER, 0.14))
                .border_1()
                .border_color(TdesktopThemePalette::rgba_with_alpha(CARD_AMBER, 0.45))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(CARD_AMBER))
                .child(timeout_msg.to_string()),
        );
    }

    root.child(
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .id(SharedString::from(format!("bot-vault-submit-{}", card_id)))
                    .flex_1()
                    .h(px(34.0))
                    .rounded(px(8.0))
                    .bg(rgb(CARD_ACCENT))
                    .hover(|s| s.opacity(0.9))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            act_submit(
                                this,
                                InteractiveCardAction::BotAssist(BotAssistCardAction::SubmitLogin {
                                    card_id: cid_submit.clone(),
                                }),
                                cx,
                            );
                        }),
                    )
                    .child("安全保存并登录"),
            )
            .child(
                div()
                    .id(SharedString::from(format!("bot-vault-cancel-{}", card_id)))
                    .px(px(11.0))
                    .h(px(34.0))
                    .rounded(px(8.0))
                    .bg(rgb(CARD_PILL_BG_DARK))
                    .border_1()
                    .border_color(rgb(CARD_BORDER_DARK))
                    .hover(|s| s.opacity(0.85))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(CARD_TEXT_SECONDARY))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            act_cancel(
                                this,
                                InteractiveCardAction::BotAssist(BotAssistCardAction::CancelCard {
                                    card_id: cid_cancel.clone(),
                                }),
                                cx,
                            );
                        }),
                    )
                    .child("取消"),
            ),
    )
    .into_any_element()
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn render_login_input_box<V: 'static>(
    id: String,
    label: &str,
    committed: &str,
    preedit: Option<&str>,
    placeholder: &str,
    focused: bool,
    masked: bool,
    trailing_toggle: Option<(String, &'static str, Box<dyn Fn(&mut V, &mut Context<V>) + 'static>)>,
    preview_pal: TdesktopThemePalette,
    cx: &mut Context<V>,
    on_focus: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(CARD_TEXT_SECONDARY))
                .child(label.to_string()),
        )
        .child(
            div()
                .id(SharedString::from(id))
                .cursor_text()
                .min_h(px(34.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(rgb(CARD_FIELD_BG_DARK))
                .border_1()
                .border_color(rgb(if focused {
                    CARD_ACCENT
                } else {
                    CARD_BORDER_DARK
                }))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        crate::components::ui::notify_caret_activity();
                        on_focus(this, cx);
                    }),
                )
                .child(crate::components::ui::render_single_line_input_text(
                    crate::components::ui::SingleLineInputProps {
                        text: committed,
                        preedit,
                        placeholder,
                        focused,
                        masked,
                        selected_all: false,
                        font_size_px: 12.5,
                        text_color: rgb(CARD_TEXT_PRIMARY),
                        placeholder_color: rgb(preview_pal.text_secondary),
                        caret_color: rgb(CARD_ACCENT),
                        preedit_color: rgb(CARD_TEXT_PRIMARY),
                        preedit_underline_color: TdesktopThemePalette::rgba_with_alpha(
                            CARD_ACCENT,
                            0.72,
                        ),
                        selection_bg: TdesktopThemePalette::rgba_with_alpha(CARD_ACCENT, 0.25),
                        anchor_key: crate::components::ui::ImeAnchorKey::BotAssistCard,
                    },
                ))
                .when_some(trailing_toggle, |el, (btn_id, btn_label, on_toggle)| {
                    el.child(
                        div()
                            .id(SharedString::from(btn_id))
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(5.0))
                            .bg(rgb(CARD_PILL_BG_DARK))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(CARD_TEXT_SECONDARY))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    on_toggle(this, cx);
                                }),
                            )
                            .child(btn_label),
                    )
                }),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_reuse_confirm_card<V: 'static>(
    card_id: &str,
    origin: &str,
    account_hint: &str,
    has_totp: bool,
    require_biometric_hint: bool,
    status: AssistCardStatus,
    status_note: Option<&str>,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let mut root = card_shell_container(318.0).child(render_card_header(
        "REUSE AUTH",
        "快捷复用确认",
        origin,
        CARD_AMBER,
    ));

    match status {
        AssistCardStatus::Completed | AssistCardStatus::SavedAndLoggedIn => {
            return root
                .child(render_collapsed_status_badge(
                    true,
                    "✓ 已授权本次填充登录",
                    Some(format!("账号：{}", account_hint)),
                ))
                .into_any_element();
        }
        AssistCardStatus::ApprovedAndFilling => {
            return root
                .child(render_collapsed_status_badge(
                    true,
                    "✓ 正在安全填充凭据...",
                    Some(format!("账号：{}", account_hint)),
                ))
                .into_any_element();
        }
        AssistCardStatus::Denied => {
            return root
                .child(render_collapsed_status_badge(
                    false,
                    "已拒绝本次登录复用",
                    status_note.map(str::to_string),
                ))
                .into_any_element();
        }
        AssistCardStatus::Expired | AssistCardStatus::Cancelled => {
            return root
                .child(render_collapsed_status_badge(
                    false,
                    if status == AssistCardStatus::Expired {
                        "授权请求已过期"
                    } else {
                        "已取消复用确认"
                    },
                    status_note.map(str::to_string),
                ))
                .into_any_element();
        }
        AssistCardStatus::AwaitingUser | AssistCardStatus::TimedOutResumable => {}
    }

    let cid_ok = card_id.to_string();
    let cid_no = card_id.to_string();
    let act_ok = on_action.clone();
    let act_no = on_action;

    root = root.child(
        div()
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .bg(rgb(CARD_FIELD_BG_DARK))
            .border_1()
            .border_color(rgb(CARD_BORDER_DARK))
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(CARD_TEXT_PRIMARY))
                            .child(account_hint.to_string()),
                    )
                    .when(has_totp, |el| {
                        el.child(
                            div()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(999.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(CARD_SUCCESS, 0.16))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(CARD_SUCCESS))
                                .child("2FA 自动算码"),
                        )
                    }),
            )
            .when(require_biometric_hint, |el| {
                el.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(CARD_AMBER))
                        .child("🔒 高敏站点需确认 · Touch ID / 本地安全鉴权"),
                )
            }),
    );

    if status == AssistCardStatus::TimedOutResumable {
        let note = status_note
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("上轮已超时，确认后将自动填充并续跑");
        root = root.child(
            div()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(CARD_AMBER, 0.14))
                .border_1()
                .border_color(TdesktopThemePalette::rgba_with_alpha(CARD_AMBER, 0.45))
                .text_size(px(11.0))
                .text_color(rgb(CARD_AMBER))
                .child(note.to_string()),
        );
    }

    root.child(
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .id(SharedString::from(format!("bot-reuse-allow-{}", card_id)))
                    .flex_1()
                    .h(px(34.0))
                    .rounded(px(8.0))
                    .bg(rgb(CARD_SUCCESS))
                    .hover(|s| s.opacity(0.9))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            act_ok(
                                this,
                                InteractiveCardAction::BotAssist(BotAssistCardAction::ApproveReuse {
                                    card_id: cid_ok.clone(),
                                    approved: true,
                                }),
                                cx,
                            );
                        }),
                    )
                    .child("允许本次登录"),
            )
            .child(
                div()
                    .id(SharedString::from(format!("bot-reuse-deny-{}", card_id)))
                    .px(px(14.0))
                    .h(px(34.0))
                    .rounded(px(8.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(CARD_DANGER, 0.16))
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(CARD_DANGER, 0.45))
                    .hover(|s| s.opacity(0.88))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(CARD_DANGER))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            act_no(
                                this,
                                InteractiveCardAction::BotAssist(BotAssistCardAction::ApproveReuse {
                                    card_id: cid_no.clone(),
                                    approved: false,
                                }),
                                cx,
                            );
                        }),
                    )
                    .child("拒绝"),
            ),
    )
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_qr_login_card<V: 'static>(
    card_id: &str,
    session_id: &str,
    origin: &str,
    png_bytes: &[u8],
    countdown_secs: u32,
    refresh_interval_secs: u32,
    poll_attempt: u32,
    status: AssistCardStatus,
    status_note: Option<&str>,
    redirected_url: Option<&str>,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let (header_badge, badge_color) = match status {
        AssistCardStatus::Completed | AssistCardStatus::SavedAndLoggedIn => {
            ("✓ 已完成".to_string(), CARD_SUCCESS)
        }
        AssistCardStatus::Expired => ("已超时".to_string(), CARD_DANGER),
        AssistCardStatus::Cancelled | AssistCardStatus::Denied => {
            ("已取消".to_string(), CARD_TEXT_SECONDARY)
        }
        _ => (format!("{}s", countdown_secs), CARD_ACCENT),
    };

    let root = card_shell_container(312.0).child(render_card_header(
        &header_badge,
        "二维码动态轮询",
        origin,
        badge_color,
    ));

    let cid_open = card_id.to_string();
    let sid_open = session_id.to_string();
    let url_open = redirected_url.unwrap_or(origin).to_string();
    let act_open = on_action.clone();
    let open_preview_btn = div()
        .id(SharedString::from(format!("bot-qr-open-preview-{}", card_id)))
        .w_full()
        .h(px(34.0))
        .rounded(px(8.0))
        .bg(rgb(CARD_ACCENT))
        .hover(|s| s.opacity(0.9))
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(0xFFFFFF))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                act_open(
                    this,
                    InteractiveCardAction::BotAssist(BotAssistCardAction::OpenBrowserPreview {
                        card_id: cid_open.clone(),
                        session_id: sid_open.clone(),
                        target_url: url_open.clone(),
                    }),
                    cx,
                );
            }),
        )
        .child(tg_icon(IconName::CommunityGlobe, 13.0, 0xFFFFFF))
        .child("打开预览");

    match status {
        AssistCardStatus::Completed | AssistCardStatus::SavedAndLoggedIn => {
            return root
                .child(render_collapsed_status_badge(
                    true,
                    "✓ 扫码登录成功，已唤醒 Bot",
                    redirected_url.map(str::to_string),
                ))
                .child(open_preview_btn)
                .into_any_element();
        }
        AssistCardStatus::Expired | AssistCardStatus::Cancelled | AssistCardStatus::Denied => {
            return root
                .child(render_collapsed_status_badge(
                    false,
                    if status == AssistCardStatus::Expired {
                        "二维码轮询已超时"
                    } else {
                        "已取消扫码登录"
                    },
                    status_note.map(str::to_string),
                ))
                .child(open_preview_btn)
                .into_any_element();
        }
        _ => {}
    }

    let qr_render_img = cached_png_render_image(png_bytes);
    let cid_cancel = card_id.to_string();
    let act_cancel = on_action;
    let refresh_note = if refresh_interval_secs <= 3 {
        "每 3 秒静默刷新防过期".to_string()
    } else {
        format!("每 {} 秒静默刷新防过期", refresh_interval_secs)
    };

    root.child(
        div()
            .w_full()
            .py(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(200.0))
                    .h(px(200.0))
                    .p(px(10.0))
                    .rounded(px(12.0))
                    .bg(rgb(0xFFFFFF))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_some(qr_render_img.clone(), |el, render_img| {
                        el.child(img(render_img).size_full().object_fit(ObjectFit::Contain))
                    })
                    .when(qr_render_img.is_none(), |el| {
                        el.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(0x475569))
                                .child(if png_bytes.is_empty() {
                                    "等待二维码图像..."
                                } else {
                                    "二维码加载失败，请点击下方「打开预览」扫码"
                                }),
                        )
                    }),
            ),
    )
    .child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(CARD_TEXT_SECONDARY))
                    .child(if poll_attempt > 0 {
                        format!("{} · #{}", refresh_note, poll_attempt)
                    } else {
                        refresh_note
                    }),
            )
            .child(
                div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(999.0))
                    .bg(rgb(CARD_PILL_BG_DARK))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(CARD_AMBER))
                    .child(format!("{}s", countdown_secs)),
            ),
    )
    .child(
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(div().flex_1().child(open_preview_btn))
            .child(
                div()
                    .id(SharedString::from(format!("bot-qr-cancel-{}", card_id)))
                    .px(px(14.0))
                    .h(px(34.0))
                    .rounded(px(8.0))
                    .bg(rgb(CARD_PILL_BG_DARK))
                    .border_1()
                    .border_color(rgb(CARD_BORDER_DARK))
                    .hover(|s| s.opacity(0.85))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(CARD_TEXT_SECONDARY))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            act_cancel(
                                this,
                                InteractiveCardAction::BotAssist(BotAssistCardAction::CancelCard {
                                    card_id: cid_cancel.clone(),
                                }),
                                cx,
                            );
                        }),
                    )
                    .child("取消"),
            ),
    )
    .into_any_element()
}

fn extract_browser_takeover_host(origin: &str, target_url: &str, is_zh: bool) -> String {
    let raw = if !target_url.trim().is_empty() {
        target_url.trim()
    } else {
        origin.trim()
    };
    if !raw.is_empty() {
        let stripped = raw
            .strip_prefix("https://")
            .or_else(|| raw.strip_prefix("http://"))
            .unwrap_or(raw);
        let authority = stripped
            .split(&['/', '?', '#'][..])
            .next()
            .unwrap_or("")
            .trim();
        let host = authority
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(authority);
        let host_no_port = if host.starts_with('[') {
            host
        } else {
            host.split(':').next().unwrap_or(host)
        };
        if !host_no_port.is_empty() {
            return host_no_port.to_string();
        }
    }
    if is_zh {
        "浏览器".to_string()
    } else {
        "the browser".to_string()
    }
}

/// Renders an OpenBot-aligned `BrowserTakeoverCard` (`ConversationPrompts.tsx` + `browser-takeover.css`).
///
/// Only shown in the conversation timeline when human takeover is required (`TakeoverRequested` /
/// `needs_takeover == true`), never on routine page navigation.
#[allow(clippy::too_many_arguments)]
fn render_browser_live_preview_card<V: 'static>(
    card_id: &str,
    session_id: &str,
    origin: &str,
    target_url: &str,
    page_title: &str,
    _status_label: &str,
    reason: Option<&str>,
    takeover_reason: Option<&TakeoverReason>,
    png_bytes: &[u8],
    status: AssistCardStatus,
    status_note: Option<&str>,
    agent_name: Option<&str>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let is_zh = lang_id.starts_with("zh");
    let is_dark = palette.mode.is_dark();
    let host = extract_browser_takeover_host(origin, target_url, is_zh);
    let actor = agent_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if is_zh { "助手" } else { "Assistant" });
    let display_title = if !page_title.trim().is_empty() {
        page_title.trim().to_string()
    } else if is_zh {
        "浏览器页面".to_string()
    } else {
        "Browser page".to_string()
    };

    let is_completed = matches!(
        status,
        AssistCardStatus::Completed | AssistCardStatus::SavedAndLoggedIn
    );
    let is_cancelled = matches!(
        status,
        AssistCardStatus::Cancelled | AssistCardStatus::Denied | AssistCardStatus::Expired
    );
    let is_pending = !is_completed && !is_cancelled;
    let banner_spec = takeover_reason.map(|r| takeover_banner_spec(r, is_zh));

    let title = if is_completed {
        if is_zh {
            format!("已在 {host} 上完成该步骤")
        } else {
            format!("Step completed on {host}")
        }
    } else if is_cancelled {
        if is_zh {
            format!("已在 {host} 上取消该步骤")
        } else {
            format!("Step cancelled on {host}")
        }
    } else if let Some(ref spec) = banner_spec {
        spec.title.clone()
    } else if is_zh {
        format!("请在 {host} 上完成该步骤")
    } else {
        format!("Complete the step on {host}")
    };

    let subtitle = if is_completed {
        if is_zh {
            format!("{actor} 正在继续。")
        } else {
            format!("{actor} is continuing.")
        }
    } else if is_cancelled {
        status_note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                if is_zh {
                    "浏览器步骤已取消。".to_string()
                } else {
                    "The browser step was cancelled.".to_string()
                }
            })
    } else if let Some(ref spec) = banner_spec {
        if let Some(custom_reason) = reason
            .map(str::trim)
            .filter(|r| {
                !r.is_empty()
                    && !r.starts_with("PAYMENT_REQUIRED:")
                    && !r.starts_with("CAPTCHA_CHALLENGE:")
                    && !r.starts_with("AUTH_REQUIRED:")
                    && !r.starts_with("SENSITIVE_ACTION:")
                    && !r.starts_with("DOMAIN_APPROVAL:")
                    && !spec.guidance.contains(*r)
            })
        {
            if is_zh {
                format!("{custom_reason}（{}）", spec.guidance)
            } else {
                format!("{custom_reason} ({})", spec.guidance)
            }
        } else {
            spec.guidance.clone()
        }
    } else if let Some(custom_reason) = reason.map(str::trim).filter(|r| !r.is_empty()) {
        custom_reason.to_string()
    } else if is_zh {
        format!("请打开页面完成登录、验证或授权，然后让 {actor} 继续。")
    } else {
        format!(
            "Open the page to finish the sign-in, verification, or consent. Then let {actor} continue."
        )
    };

    let outcome_badge: Option<(String, u32, u32)> = if is_completed {
        Some((
            if is_zh { "已完成" } else { "Done" }.to_string(),
            if is_dark { 0x34D399 } else { 0x059669 },
            if is_dark { 0x10B981 } else { 0x10B981 },
        ))
    } else if is_cancelled {
        Some((
            if is_zh { "已取消" } else { "Cancelled" }.to_string(),
            if is_dark { 0x94A3B8 } else { 0x64748B },
            if is_dark { 0x64748B } else { 0x94A3B8 },
        ))
    } else {
        None
    };

    let preview_img = cached_png_render_image(png_bytes);
    let has_preview_img = preview_img.is_some();
    let cid_open = card_id.to_string();
    let sid_open = session_id.to_string();
    let url_open = if !target_url.trim().is_empty() {
        target_url.to_string()
    } else {
        origin.to_string()
    };
    let cid_done = card_id.to_string();
    let sid_done = session_id.to_string();
    let cid_cancel = card_id.to_string();
    let sid_cancel = session_id.to_string();
    let cid_vault = card_id.to_string();
    let sid_vault = session_id.to_string();
    let origin_vault = takeover_reason
        .map(|r| r.origin().to_string())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| origin.to_string());
    let show_vault_fill = is_pending && banner_spec.as_ref().is_some_and(|s| s.show_vault_fill_button);
    let pending_badge_color = banner_spec
        .as_ref()
        .map(|s| s.accent_rgb)
        .unwrap_or(CARD_AMBER);
    let pending_badge_text = banner_spec
        .as_ref()
        .map(|s| s.badge_label.clone())
        .unwrap_or_else(|| if is_zh { "等待你操作" } else { "Waiting for you" }.to_string());
    let border_color_override = (is_pending && banner_spec.is_some())
        .then(|| TdesktopThemePalette::rgba_with_alpha(pending_badge_color, 0.55));
    let act_thumb = on_action.clone();
    let act_open = on_action.clone();
    let act_done = on_action.clone();
    let act_vault = on_action.clone();
    let act_cancel = on_action;

    let mut card = div()
        .id(SharedString::from(format!("fabushi-browser-takeover-{}", card_id)))
        .w_full()
        .max_w(px(540.0))
        .p(px(14.0))
        .rounded(px(16.0))
        .bg(ob.bg_surface_raised())
        .border_1()
        .border_color(border_color_override.unwrap_or_else(|| ob.border_hairline()))
        .flex()
        .flex_col()
        .gap(px(10.0))
        // Header row: title + outcome badge (or structured takeover badge)
        .child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(ob.text_secondary())
                                .child(subtitle),
                        ),
                )
                .when_some(outcome_badge, |el, (label, fg_hex, bg_hex)| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(bg_hex, 0.14))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(fg_hex))
                            .child(label),
                    )
                })
                .when(is_pending, |el| {
                    let pending_fg = if is_dark {
                        pending_badge_color
                    } else if pending_badge_color == CARD_AMBER {
                        0xB45309
                    } else {
                        pending_badge_color
                    };
                    el.child(
                        div()
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(pending_badge_color, 0.15))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(
                                pending_badge_color,
                                0.35,
                            ))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .rounded_full()
                                    .bg(rgb(pending_fg)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pending_fg))
                                    .child(pending_badge_text),
                            ),
                    )
                }),
        )
        // Preview figure (`browser-takeover-preview`: caption bar + 16:10 viewport)
        .child(
            div()
                .w_full()
                .rounded(px(12.0))
                .overflow_hidden()
                .border_1()
                .border_color(ob.border_hairline())
                .bg(ob.bg_control())
                .flex()
                .flex_col()
                // Caption bar (`browser-takeover-preview-bar`)
                .child(
                    div()
                        .w_full()
                        .h(px(32.0))
                        .px(px(10.0))
                        .bg(ob.bg_surface())
                        .border_b_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(crate::views::browser::openbot_browser_icon(
                            crate::views::browser::OpenBotBrowserIcon::Monitor,
                            13.0,
                            ob.text_muted(),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .truncate()
                                .child(display_title.clone()),
                        )
                        .child(
                            div()
                                .max_w(px(160.0))
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .truncate()
                                .child(host.clone()),
                        ),
                )
                // Clickable 16:10 screenshot viewport (`browser-takeover-preview-viewport`)
                .child(
                    div()
                        .id(SharedString::from(format!("bot-browser-thumb-{}", card_id)))
                        .w_full()
                        .h(px(184.0))
                        .overflow_hidden()
                        .bg(ob.bg_control())
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener({
                                let cid = cid_open.clone();
                                let sid = sid_open.clone();
                                let url = url_open.clone();
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_thumb(
                                        this,
                                        InteractiveCardAction::BotAssist(
                                            BotAssistCardAction::OpenBrowserPreview {
                                                card_id: cid.clone(),
                                                session_id: sid.clone(),
                                                target_url: url.clone(),
                                            },
                                        ),
                                        cx,
                                    );
                                }
                            }),
                        )
                        .when_some(preview_img, |el, render_img| {
                            el.child(img(render_img).size_full().object_fit(ObjectFit::Cover))
                        })
                        .when(!has_preview_img, |el| {
                            el.child(
                                div()
                                    .px(px(16.0))
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(crate::views::browser::openbot_browser_icon(
                                        crate::views::browser::OpenBotBrowserIcon::Monitor,
                                        24.0,
                                        ob.text_muted(),
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ob.text_secondary())
                                            .truncate()
                                            .child(display_title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(ob.text_muted())
                                            .truncate()
                                            .child(host.clone()),
                                    ),
                            )
                        }),
                ),
        );

    // Action footer (`取消` / optional `从密码库填入` / `打开` / `我已完成`) shown while pending
    if is_pending {
        card = card.child(
            div()
                .w_full()
                .pt(px(2.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .when(show_vault_fill, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!("bot-browser-vault-fill-{}", card_id)))
                            .h(px(32.0))
                            .px(px(12.0))
                            .rounded(px(8.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(CARD_AMBER, 0.14))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(CARD_AMBER, 0.42))
                            .hover(|s| s.opacity(0.88))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(5.0))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if is_dark { 0xFBBF24 } else { 0xB45309 }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_vault(
                                        this,
                                        InteractiveCardAction::BotAssist(
                                            BotAssistCardAction::FillFromCredentialVault {
                                                card_id: cid_vault.clone(),
                                                session_id: sid_vault.clone(),
                                                origin: origin_vault.clone(),
                                            },
                                        ),
                                        cx,
                                    );
                                }),
                            )
                            .child(if is_zh {
                                "从密码库填入"
                            } else {
                                "Fill from Vault"
                            }),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("bot-browser-cancel-{}", card_id)))
                        .h(px(32.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_cancel(
                                    this,
                                    InteractiveCardAction::BotAssist(
                                        BotAssistCardAction::CancelBrowserTakeover {
                                            card_id: cid_cancel.clone(),
                                            session_id: sid_cancel.clone(),
                                        },
                                    ),
                                    cx,
                                );
                            }),
                        )
                        .child(if is_zh { "取消" } else { "Cancel" }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "bot-browser-open-preview-{}",
                            card_id
                        )))
                        .h(px(32.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .bg(ob.accent())
                        .hover(|s| s.bg(ob.accent_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(5.0))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_open(
                                    this,
                                    InteractiveCardAction::BotAssist(
                                        BotAssistCardAction::OpenBrowserPreview {
                                            card_id: cid_open.clone(),
                                            session_id: sid_open.clone(),
                                            target_url: url_open.clone(),
                                        },
                                    ),
                                    cx,
                                );
                            }),
                        )
                        .child(crate::views::browser::openbot_browser_icon(
                            crate::views::browser::OpenBotBrowserIcon::Maximize2,
                            12.0,
                            rgb(0xFFFFFF).into(),
                        ))
                        .child(if is_zh { "打开" } else { "Open" }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("bot-browser-done-{}", card_id)))
                        .h(px(32.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_strong_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_done(
                                    this,
                                    InteractiveCardAction::BotAssist(
                                        BotAssistCardAction::CompleteBrowserTakeover {
                                            card_id: cid_done.clone(),
                                            session_id: sid_done.clone(),
                                        },
                                    ),
                                    cx,
                                );
                            }),
                        )
                        .child(if is_zh { "我已完成" } else { "I’m done" }),
                ),
        );
    }

    card.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_click_captcha_card<V: 'static>(
    card_id: &str,
    origin: &str,
    png_bytes: &[u8],
    element_rect: &ElementRect,
    instruction: &str,
    max_clicks: u8,
    status: AssistCardStatus,
    status_note: Option<&str>,
    click_draft: Option<&BotAssistClickDraft>,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let root = card_shell_container(324.0).child(render_card_header(
        "CLICK CAPTCHA",
        "静态点选验证",
        origin,
        CARD_ACCENT,
    ));

    match status {
        AssistCardStatus::Completed | AssistCardStatus::SavedAndLoggedIn => {
            return root
                .child(render_collapsed_status_badge(
                    true,
                    "✓ 验证点击已提交，已继续任务",
                    status_note.map(str::to_string),
                ))
                .into_any_element();
        }
        AssistCardStatus::Expired | AssistCardStatus::Cancelled | AssistCardStatus::Denied => {
            return root
                .child(render_collapsed_status_badge(
                    false,
                    if status == AssistCardStatus::Expired {
                        "点选验证已过期"
                    } else {
                        "已取消点选验证"
                    },
                    status_note.map(str::to_string),
                ))
                .into_any_element();
        }
        _ => {}
    }

    let (disp_w, disp_h) = compute_captcha_display_size(element_rect);
    let cap_img = cached_png_render_image(png_bytes);
    let points: Vec<NormalizedClickPoint> =
        click_draft.map(|d| d.points.clone()).unwrap_or_default();
    let bounds_arc = click_draft
        .map(|d| d.image_bounds.clone())
        .unwrap_or_else(|| Arc::new(Mutex::new(None)));
    let bounds_for_canvas = bounds_arc.clone();
    let bounds_for_click = bounds_arc;

    let cid_click = card_id.to_string();
    let cid_reset = card_id.to_string();
    let cid_submit = card_id.to_string();
    let act_click = on_action.clone();
    let act_reset = on_action.clone();
    let act_submit = on_action;

    let mut image_box = div()
        .id(SharedString::from(format!("bot-captcha-img-{}", card_id)))
        .relative()
        .w(px(disp_w))
        .h(px(disp_h))
        .rounded(px(8.0))
        .overflow_hidden()
        .bg(rgb(CARD_FIELD_BG_DARK))
        .border_1()
        .border_color(rgb(CARD_BORDER_DARK))
        .cursor_crosshair()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let measured = *bounds_for_click.lock();
                let target_bounds = measured
                    .filter(|b| f32::from(b.size.width) > 1.0 && f32::from(b.size.height) > 1.0)
                    .unwrap_or_else(|| {
                        Bounds::new(Point::default(), size(px(disp_w), px(disp_h)))
                    });
                let pt = pixel_to_normalized_click_point(ev.position, target_bounds);
                act_click(
                    this,
                    InteractiveCardAction::BotAssist(BotAssistCardAction::ClickCaptchaPoint {
                        card_id: cid_click.clone(),
                        point: pt,
                    }),
                    cx,
                );
            }),
        )
        .child(
            canvas(
                move |bounds, _window, _cx| {
                    *bounds_for_canvas.lock() = Some(bounds);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
        .when_some(cap_img.clone(), |el, src| {
            el.child(img(src).size_full().object_fit(ObjectFit::Fill))
        })
        .when(cap_img.is_none(), |el| {
            el.child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.0))
                    .text_color(rgb(CARD_TEXT_SECONDARY))
                    .child("暂无验证截图"),
            )
        });

    for (idx, pt) in points.iter().enumerate() {
        let pin_x = (pt.norm_x as f32 * disp_w - 10.0).clamp(0.0, (disp_w - 20.0).max(0.0));
        let pin_y = (pt.norm_y as f32 * disp_h - 10.0).clamp(0.0, (disp_h - 20.0).max(0.0));
        image_box = image_box.child(
            div()
                .absolute()
                .left(px(pin_x))
                .top(px(pin_y))
                .w(px(20.0))
                .h(px(20.0))
                .rounded_full()
                .bg(rgb(CARD_ACCENT))
                .border_2()
                .border_color(rgb(0xFFFFFF))
                .shadow_sm()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0xFFFFFF))
                .child(format!("{}", idx + 1)),
        );
    }

    let click_count = points.len();
    let max_label = max_clicks.max(1);

    root.when(!instruction.trim().is_empty(), |el| {
        el.child(
            div()
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .bg(rgb(CARD_FIELD_BG_DARK))
                .text_size(px(11.5))
                .text_color(rgb(CARD_TEXT_PRIMARY))
                .child(instruction.to_string()),
        )
    })
    .child(div().w_full().flex().justify_center().child(image_box))
    .child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(10.5))
            .text_color(rgb(CARD_TEXT_SECONDARY))
            .child(format!("点击顺序：{} / {}", click_count, max_label))
            .child("按顺序点击后提交"),
    )
    .child(
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .id(SharedString::from(format!("bot-captcha-reset-{}", card_id)))
                    .px(px(14.0))
                    .h(px(32.0))
                    .rounded(px(8.0))
                    .bg(rgb(CARD_PILL_BG_DARK))
                    .border_1()
                    .border_color(rgb(CARD_BORDER_DARK))
                    .hover(|s| s.opacity(0.85))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(CARD_TEXT_SECONDARY))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            act_reset(
                                this,
                                InteractiveCardAction::BotAssist(
                                    BotAssistCardAction::ResetCaptchaClicks {
                                        card_id: cid_reset.clone(),
                                    },
                                ),
                                cx,
                            );
                        }),
                    )
                    .child("重置"),
            )
            .child(
                div()
                    .id(SharedString::from(format!("bot-captcha-submit-{}", card_id)))
                    .flex_1()
                    .h(px(32.0))
                    .rounded(px(8.0))
                    .bg(rgb(if click_count > 0 {
                        CARD_ACCENT
                    } else {
                        CARD_PILL_BG_DARK
                    }))
                    .when(click_count > 0, |el| el.hover(|s| s.opacity(0.9)).cursor_pointer())
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(if click_count > 0 {
                        0xFFFFFF
                    } else {
                        CARD_TEXT_SECONDARY
                    }))
                    .when(click_count > 0, |el| {
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_submit(
                                    this,
                                    InteractiveCardAction::BotAssist(
                                        BotAssistCardAction::SubmitCaptchaClicks {
                                            card_id: cid_submit.clone(),
                                        },
                                    ),
                                    cx,
                                );
                            }),
                        )
                    })
                    .child("提交验证"),
            ),
    )
    .into_any_element()
}

/// Renders an OpenBot-aligned interactive Connector Reconnect / Recovery Card inline in chat.
///
/// Surfaces connector issues detected by AI (`401 Bad credentials`, missing repo scope, not
/// connected, or upstream error) and lets the user jump directly to that connector's page or
/// trigger one-click refresh / re-authorization.
#[allow(clippy::too_many_arguments)]
fn render_connector_action_card<V: 'static>(
    card_id: &str,
    app_id: &str,
    connector_id: &str,
    connector_name: &str,
    account_label: Option<&str>,
    issue_kind: ConnectorIssueKind,
    error_code: Option<&str>,
    reason: &str,
    status: AssistCardStatus,
    status_note: Option<&str>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let is_zh = lang_id.starts_with("zh");
    let is_dark = palette.mode.is_dark();

    let is_completed = matches!(
        status,
        AssistCardStatus::Completed | AssistCardStatus::SavedAndLoggedIn
    );
    let is_cancelled = matches!(
        status,
        AssistCardStatus::Cancelled | AssistCardStatus::Denied | AssistCardStatus::Expired
    );
    let is_pending = !is_completed && !is_cancelled;

    let display_name = if connector_name.trim().is_empty() {
        connector_id
    } else {
        connector_name.trim()
    };

    let (badge_label, badge_fg, badge_bg) = if is_completed {
        (
            if is_zh { "已恢复连接" } else { "Reconnected" },
            if is_dark { 0x34D399 } else { 0x059669 },
            0x10B981,
        )
    } else if is_cancelled {
        (
            if is_zh { "已忽略" } else { "Dismissed" },
            if is_dark { 0x94A3B8 } else { 0x64748B },
            0x64748B,
        )
    } else {
        match issue_kind {
            ConnectorIssueKind::AuthExpired => (
                if is_zh { "需要重新授权" } else { "Re-auth needed" },
                if is_dark { 0xFBBF24 } else { 0xB45309 },
                0xF59E0B,
            ),
            ConnectorIssueKind::NotConnected => (
                if is_zh { "尚未连接" } else { "Not connected" },
                if is_dark { 0x60A5FA } else { 0x2563EB },
                0x3B82F6,
            ),
            ConnectorIssueKind::MissingScope => (
                if is_zh { "缺少权限" } else { "Missing scope" },
                if is_dark { 0xFBBF24 } else { 0xB45309 },
                0xF59E0B,
            ),
            ConnectorIssueKind::ConnectionError => (
                if is_zh { "连接异常" } else { "Connection error" },
                if is_dark { 0xF87171 } else { 0xDC2626 },
                0xEF4444,
            ),
        }
    };

    let title = if is_completed {
        if is_zh {
            format!("{display_name} 连接器已恢复正常")
        } else {
            format!("{display_name} connector reconnected")
        }
    } else if is_cancelled {
        if is_zh {
            format!("已忽略 {display_name} 连接提醒")
        } else {
            format!("Dismissed {display_name} connector notice")
        }
    } else {
        match issue_kind {
            ConnectorIssueKind::AuthExpired => {
                if is_zh {
                    format!("{display_name} 授权已过期，需要重新连接")
                } else {
                    format!("{display_name} authorization expired")
                }
            }
            ConnectorIssueKind::NotConnected => {
                if is_zh {
                    format!("请先连接 {display_name} 连接器")
                } else {
                    format!("Connect {display_name} to continue")
                }
            }
            ConnectorIssueKind::MissingScope => {
                if is_zh {
                    format!("{display_name} 需要补充仓库或权限授权")
                } else {
                    format!("{display_name} needs additional permissions")
                }
            }
            ConnectorIssueKind::ConnectionError => {
                if is_zh {
                    format!("{display_name} 连接器出现异常")
                } else {
                    format!("{display_name} connector error")
                }
            }
        }
    };

    let brand_accent: u32 = match connector_id.to_ascii_lowercase().as_str() {
        "github" => if is_dark { 0xE2E8F0 } else { 0x18181B },
        "slack" => 0x4A154B,
        "discord" => 0x5865F2,
        "telegram" => 0x229ED9,
        "whatsapp" => 0x25D366,
        "x" => if is_dark { 0xE2E8F0 } else { 0x0F172A },
        _ => 0x4F46E5,
    };
    let brand_badge_fg: u32 = match connector_id.to_ascii_lowercase().as_str() {
        "github" | "x" if is_dark => 0x0F172A,
        _ => 0xFFFFFF,
    };
    let icon_glyph = match connector_id.to_ascii_lowercase().as_str() {
        "github" => "GH",
        "slack" => "SL",
        "discord" => "DC",
        "telegram" => "TG",
        "whatsapp" => "WA",
        "x" => "X",
        "onepassword" => "1P",
        "bitwarden" => "BW",
        "protonpass" => "PP",
        _ => "MCP",
    };

    let acct_subtitle = account_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("{display_name} · {s}"))
        .unwrap_or_else(|| format!("{display_name} · {app_id}"));

    let secondary_btn_label = if issue_kind == ConnectorIssueKind::MissingScope
        && connector_id.eq_ignore_ascii_case("github")
    {
        if is_zh {
            "选择仓库权限"
        } else {
            "Select repositories"
        }
    } else if issue_kind == ConnectorIssueKind::NotConnected {
        if is_zh { "一键连接" } else { "Connect now" }
    } else if is_zh {
        "刷新 / 重新授权"
    } else {
        "Refresh / Re-auth"
    };

    let primary_btn_label = if is_zh {
        "前往连接器页面"
    } else {
        "Open Connector Page"
    };

    let cid_open_box = card_id.to_string();
    let aid_open_box = app_id.to_string();
    let cid_open_btn = card_id.to_string();
    let aid_open_btn = app_id.to_string();
    let cid_reauth = card_id.to_string();
    let aid_reauth = app_id.to_string();
    let cid_cancel = card_id.to_string();
    let act_open_box = on_action.clone();
    let act_open_btn = on_action.clone();
    let act_reauth = on_action.clone();
    let act_cancel = on_action;

    let mut card = div()
        .id(SharedString::from(format!("openbot-connector-card-{}", card_id)))
        .w_full()
        .max_w(px(540.0))
        .p(px(14.0))
        .rounded(px(16.0))
        .bg(ob.bg_surface_raised())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_col()
        .gap(px(10.0))
        // Header row: connector icon + title/account + status pill
        .child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .w(px(34.0))
                                .h(px(34.0))
                                .rounded(px(10.0))
                                .bg(rgb(brand_accent))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(brand_badge_fg))
                                .child(icon_glyph),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .truncate()
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(ob.text_muted())
                                        .truncate()
                                        .child(acct_subtitle),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(TdesktopThemePalette::rgba_with_alpha(badge_bg, 0.14))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(badge_bg, 0.28))
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .w(px(6.0))
                                .h(px(6.0))
                                .rounded_full()
                                .bg(rgb(badge_fg)),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(badge_fg))
                                .child(badge_label),
                        ),
                ),
        );

    // Clickable detail panel: clicking jumps directly to the connector's Marketplace page
    let detail_text = if let Some(note) = status_note.map(str::trim).filter(|s| !s.is_empty()) {
        note.to_string()
    } else if !reason.trim().is_empty() {
        reason.trim().to_string()
    } else if is_zh {
        "点击前往连接器页面查看状态并重新完成授权。".to_string()
    } else {
        "Click to open the connector page and restore authorization.".to_string()
    };

    card = card.child(
        div()
            .id(SharedString::from(format!("openbot-connector-body-{}", card_id)))
            .w_full()
            .px(px(12.0))
            .py(px(10.0))
            .rounded(px(12.0))
            .bg(ob.bg_control())
            .border_1()
            .border_color(ob.border_hairline())
            .hover(|s| s.bg(ob.bg_control_hover()))
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    act_open_box(
                        this,
                        InteractiveCardAction::BotAssist(BotAssistCardAction::OpenConnectorPage {
                            card_id: cid_open_box.clone(),
                            app_id: aid_open_box.clone(),
                        }),
                        cx,
                    );
                }),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(ob.text_secondary())
                    .child(detail_text),
            )
            .when(is_pending, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .when_some(
                            error_code.map(str::trim).filter(|s| !s.is_empty()),
                            |row, code| {
                                row.child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(5.0))
                                        .bg(ob.bg_surface())
                                        .border_1()
                                        .border_color(ob.border_hairline())
                                        .text_size(px(10.5))
                                        .text_color(ob.text_muted())
                                        .child(code.to_string()),
                                )
                            },
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.accent())
                                .child(if is_zh {
                                    "点击卡片直接跳转连接器页面 →"
                                } else {
                                    "Click card to open connector page →"
                                }),
                        ),
                )
            }),
    );

    if is_pending {
        card = card.child(
            div()
                .w_full()
                .pt(px(2.0))
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(
                    div()
                        .id(SharedString::from(format!("openbot-connector-dismiss-{}", card_id)))
                        .h(px(32.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_cancel(
                                    this,
                                    InteractiveCardAction::BotAssist(
                                        BotAssistCardAction::CancelCard {
                                            card_id: cid_cancel.clone(),
                                        },
                                    ),
                                    cx,
                                );
                            }),
                        )
                        .child(if is_zh { "忽略" } else { "Dismiss" }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("openbot-connector-reauth-{}", card_id)))
                        .h(px(32.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_strong_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_reauth(
                                    this,
                                    InteractiveCardAction::BotAssist(
                                        BotAssistCardAction::RefreshOrReauthConnector {
                                            card_id: cid_reauth.clone(),
                                            app_id: aid_reauth.clone(),
                                        },
                                    ),
                                    cx,
                                );
                            }),
                        )
                        .child(secondary_btn_label),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("openbot-connector-open-{}", card_id)))
                        .h(px(32.0))
                        .px(px(13.0))
                        .rounded(px(8.0))
                        .bg(ob.accent())
                        .hover(|s| s.bg(ob.accent_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(5.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_open_btn(
                                    this,
                                    InteractiveCardAction::BotAssist(
                                        BotAssistCardAction::OpenConnectorPage {
                                            card_id: cid_open_btn.clone(),
                                            app_id: aid_open_btn.clone(),
                                        },
                                    ),
                                    cx,
                                );
                            }),
                        )
                        .child(primary_btn_label),
                ),
        );
    }

    card.into_any_element()
}

/// Renders collapsible `BotAssistCard::BrowserSubagentActivity` in the chat timeline.
fn render_browser_subagent_activity_card<V: 'static>(
    card: &BrowserSubagentActivityCard,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let is_zh = lang_id.starts_with("zh");
    let summary = card.summary_line(is_zh);
    let badge_color = match card.status {
        AssistCardStatus::Completed | AssistCardStatus::SavedAndLoggedIn => CARD_SUCCESS,
        AssistCardStatus::Denied | AssistCardStatus::Cancelled | AssistCardStatus::Expired => {
            CARD_DANGER
        }
        _ => CARD_ACCENT,
    };
    let badge_label = if !card.status_label.trim().is_empty() {
        card.status_label.clone()
    } else if card.status == AssistCardStatus::Completed {
        if is_zh { "已完成" } else { "Done" }.to_string()
    } else if is_zh {
        "运行中".to_string()
    } else {
        "Running".to_string()
    };

    let cid_toggle = card.card_id.clone();
    let cid_open = card.card_id.clone();
    let sid_open = card.browser_session_id.clone();
    let origin_open = card.current_origin.clone();
    let act_toggle = on_action.clone();
    let act_open = on_action.clone();

    let mut root = div()
        .id(SharedString::from(format!(
            "fabushi-subagent-activity-{}",
            card.card_id
        )))
        .w_full()
        .max_w(px(540.0))
        .p(px(12.0))
        .rounded(px(14.0))
        .bg(ob.bg_surface_raised())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .id(SharedString::from(format!(
                    "fabushi-subagent-toggle-{}",
                    card.card_id
                )))
                .cursor_pointer()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_toggle(
                            this,
                            InteractiveCardAction::BotAssist(
                                BotAssistCardAction::ToggleSubagentActivityExpanded {
                                    card_id: cid_toggle.clone(),
                                },
                            ),
                            cx,
                        );
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .child(tg_icon(
                            if card.expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                            12.0,
                            palette.text_secondary,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(summary),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded_full()
                        .bg(TdesktopThemePalette::rgba_with_alpha(badge_color, 0.16))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(badge_color))
                        .child(badge_label),
                ),
        );

    if card.expanded {
        let mut details = div().w_full().flex().flex_col().gap(px(8.0));

        // Step list
        let mut step_list = div()
            .w_full()
            .p(px(8.0))
            .rounded(px(10.0))
            .bg(ob.bg_control())
            .border_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_col()
            .gap(px(5.0));
        if card.steps.is_empty() {
            step_list = step_list.child(
                div()
                    .text_size(px(11.5))
                    .text_color(ob.text_muted())
                    .child(if is_zh {
                        "等待浏览器子代理执行步骤…"
                    } else {
                        "Waiting for browser subagent steps…"
                    }),
            );
        } else {
            for step in &card.steps {
                let target_suffix = step
                    .target
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|t| format!(" · {t}"))
                    .unwrap_or_default();
                let line = format!("#{} {}{}", step.step_index + 1, step.operation, target_suffix);
                step_list = step_list.child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(ob.text_primary())
                                .child(line),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .text_color(ob.text_muted())
                                .child(step.status.clone()),
                        ),
                );
            }
        }
        details = details.child(step_list);

        // Latest screenshot preview
        if let Some(shot_img) = cached_png_render_image(&card.latest_screenshot_png) {
            details = details.child(
                div()
                    .w_full()
                    .h(px(156.0))
                    .rounded(px(10.0))
                    .overflow_hidden()
                    .border_1()
                    .border_color(ob.border_hairline())
                    .bg(ob.bg_control())
                    .child(img(shot_img).size_full().object_fit(ObjectFit::Cover)),
            );
        }

        // Isolated sandbox downloads list with explicit Save to Downloads export button
        if !card.downloads.is_empty() {
            let mut dl_box = div()
                .w_full()
                .p(px(8.0))
                .rounded(px(10.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_secondary())
                        .child(if is_zh {
                            "隔离下载清单（未自动写入系统下载目录）"
                        } else {
                            "Isolated Sandbox Downloads"
                        }),
                );
            for (idx, dl) in card.downloads.iter().enumerate() {
                let cid_exp = card.card_id.clone();
                let spath = dl.sandbox_path.clone();
                let fname = dl.file_name.clone();
                let act_exp = on_action.clone();
                let meta_line = format!(
                    "{} · SHA-256 {}",
                    format_download_size(dl.size_bytes),
                    format_sha256_short(&dl.sha256)
                );
                dl_box = dl_box.child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(dl.file_name.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(10.5))
                                        .text_color(ob.text_muted())
                                        .child(meta_line),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "fabushi-subagent-dl-export-{}-{idx}",
                                    card.card_id
                                )))
                                .flex_shrink_0()
                                .h(px(26.0))
                                .px(px(9.0))
                                .rounded(px(7.0))
                                .bg(if dl.exported_to_user_dir {
                                    TdesktopThemePalette::rgba_with_alpha(CARD_SUCCESS, 0.16)
                                } else {
                                    ob.bg_surface()
                                })
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if dl.exported_to_user_dir {
                                    rgb(CARD_SUCCESS).into()
                                } else {
                                    ob.text_primary()
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        act_exp(
                                            this,
                                            InteractiveCardAction::BotAssist(
                                                BotAssistCardAction::ExportSubagentDownload {
                                                    card_id: cid_exp.clone(),
                                                    sandbox_path: spath.clone(),
                                                    file_name: fname.clone(),
                                                },
                                            ),
                                            cx,
                                        );
                                    }),
                                )
                                .child(if dl.exported_to_user_dir {
                                    if is_zh { "已保存" } else { "Saved" }
                                } else if is_zh {
                                    "保存到下载目录"
                                } else {
                                    "Save to Downloads"
                                }),
                        ),
                );
            }
            details = details.child(dl_box);
        }

        // Open Live Browser footer button
        details = details.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_end()
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "fabushi-subagent-open-live-{}",
                            card.card_id
                        )))
                        .h(px(28.0))
                        .px(px(11.0))
                        .rounded(px(8.0))
                        .bg(ob.accent())
                        .hover(|s| s.bg(ob.accent_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(5.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                act_open(
                                    this,
                                    InteractiveCardAction::BotAssist(
                                        BotAssistCardAction::OpenBrowserPreview {
                                            card_id: cid_open.clone(),
                                            session_id: sid_open.clone(),
                                            target_url: origin_open.clone(),
                                        },
                                    ),
                                    cx,
                                );
                            }),
                        )
                        .child(if is_zh {
                            "打开实时浏览器"
                        } else {
                            "Open Live Browser"
                        }),
                ),
        );

        root = root.child(details);
    }

    root.into_any_element()
}

/// Renders `BotAssistCard::BrowserDomainApproval` with `format_osc8_target` anti-spoofing
/// registrable-domain highlight, IDN/bidi warning banner, 500ms `InputGuard` lock, and
/// AllowOnce / AllowAlways / Deny (with optional note) controls.
fn render_browser_domain_approval_card<V: 'static>(
    card: &BrowserDomainApprovalCard,
    domain_prompt: Option<&DomainApprovalPromptState>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, InteractiveCardAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let is_zh = lang_id.starts_with("zh");
    let display = card.display_info();
    let is_pending = matches!(
        card.status,
        AssistCardStatus::AwaitingUser | AssistCardStatus::TimedOutResumable
    );
    let now = Instant::now();
    // Fail-closed: if the 500ms InputGuard has not been armed yet, keep buttons disabled.
    let unlocked = is_domain_approval_prompt_unlocked(domain_prompt, now);
    let active_deny_note = domain_prompt
        .map(|p| p.deny_note.as_str())
        .unwrap_or("");
    let accent = if display.has_spoof_warning {
        CARD_DANGER
    } else {
        CARD_ACCENT
    };

    let mut root = div()
        .id(SharedString::from(format!(
            "fabushi-domain-approval-{}",
            card.approval_id
        )))
        .w_full()
        .max_w(px(540.0))
        .p(px(14.0))
        .rounded(px(14.0))
        .bg(ob.bg_surface_raised())
        .border_1()
        .border_color(TdesktopThemePalette::rgba_with_alpha(accent, 0.5))
        .flex()
        .flex_col()
        .gap(px(9.0))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(if is_zh {
                            "Fabushi 浏览器域名访问授权"
                        } else {
                            "Fabushi Browser Domain Approval"
                        }),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded_full()
                        .bg(TdesktopThemePalette::rgba_with_alpha(accent, 0.16))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(accent))
                        .child(if card.is_loopback {
                            if is_zh { "本机回环开发" } else { "Localhost Dev" }
                        } else if display.has_spoof_warning {
                            if is_zh { "高危域名告警" } else { "Spoofing Warning" }
                        } else if is_zh {
                            "首次访问确认"
                        } else {
                            "First Visit"
                        }),
                ),
        )
        // Highlighted registrable domain block
        .child(
            div()
                .w_full()
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(9.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_baseline()
                        .when(!display.host_prefix.is_empty(), |row| {
                            row.child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(ob.text_muted())
                                    .child(display.host_prefix.clone()),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(14.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(accent))
                                .child(display.registrable.clone()),
                        )
                        .when(!display.host_suffix.is_empty(), |row| {
                            row.child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(ob.text_secondary())
                                    .child(display.host_suffix.clone()),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .truncate()
                        .child(display.url_display.clone()),
                ),
        );

    if let Some(warning) = display.warning_text {
        root = root.child(
            div()
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(CARD_DANGER, 0.14))
                .border_1()
                .border_color(TdesktopThemePalette::rgba_with_alpha(CARD_DANGER, 0.45))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(CARD_DANGER))
                        .child(warning),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_secondary())
                        .child(format!("Punycode: {}", display.punycode_host)),
                ),
        );
    }

    if !is_pending {
        let resolved_ok = matches!(
            card.status,
            AssistCardStatus::Completed | AssistCardStatus::SavedAndLoggedIn
        );
        let note = card
            .status_note
            .clone()
            .unwrap_or_else(|| {
                if resolved_ok {
                    if is_zh { "已授权继续" } else { "Approved" }.to_string()
                } else if is_zh {
                    "已拒绝访问".to_string()
                } else {
                    "Denied".to_string()
                }
            });
        return root
            .child(render_collapsed_status_badge(resolved_ok, &note, None))
            .into_any_element();
    }

    if !unlocked {
        let rem = domain_prompt
            .map(|p| p.remaining_guard_ms(now))
            .unwrap_or(ACTIVATION_DELAY_MS);
        root = root.child(
            div()
                .text_size(px(11.0))
                .text_color(ob.text_muted())
                .child(if is_zh {
                    format!("安全防误点保护中（{rem}ms 后解锁确认按钮）…")
                } else {
                    format!("Anti-misclick guard active ({rem}ms)…")
                }),
        );
    }

    // Optional quick denial note chips
    let quick_notes: &[&str] = if is_zh {
        &["不要访问第三方站点", "请改用官方网站", "暂不需要打开此页"]
    } else {
        &[
            "Do not visit third-party sites",
            "Use the official site instead",
            "Not needed for this task",
        ]
    };
    let mut note_row = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(5.0))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(ob.text_muted())
                .child(if is_zh {
                    "可选拒绝备注："
                } else {
                    "Optional deny note:"
                }),
        );
    for (idx, preset) in quick_notes.iter().enumerate() {
        let selected = active_deny_note == *preset;
        let cid_note = card.card_id.clone();
        let next_note = (!selected).then(|| (*preset).to_string());
        let act_note = on_action.clone();
        note_row = note_row.child(
            div()
                .id(SharedString::from(format!(
                    "fabushi-domain-deny-note-{}-{idx}",
                    card.approval_id
                )))
                .cursor_pointer()
                .px(px(7.0))
                .py(px(2.0))
                .rounded_full()
                .bg(if selected {
                    TdesktopThemePalette::rgba_with_alpha(CARD_DANGER, 0.16)
                } else {
                    ob.bg_control()
                })
                .border_1()
                .border_color(if selected {
                    TdesktopThemePalette::rgba_with_alpha(CARD_DANGER, 0.45)
                } else {
                    ob.border_hairline()
                })
                .text_size(px(10.5))
                .text_color(if selected {
                    rgb(CARD_DANGER).into()
                } else {
                    ob.text_secondary()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_note(
                            this,
                            InteractiveCardAction::BotAssist(
                                BotAssistCardAction::SetDomainApprovalDenyNote {
                                    card_id: cid_note.clone(),
                                    note: next_note.clone(),
                                },
                            ),
                            cx,
                        );
                    }),
                )
                .child(*preset),
        );
    }
    root = root.child(note_row);

    let cid_once = card.card_id.clone();
    let aid_once = card.approval_id.clone();
    let cid_always = card.card_id.clone();
    let aid_always = card.approval_id.clone();
    let cid_deny = card.card_id.clone();
    let aid_deny = card.approval_id.clone();
    let deny_note_payload = (!active_deny_note.trim().is_empty()).then(|| active_deny_note.to_string());
    let act_once = on_action.clone();
    let act_always = on_action.clone();
    let act_deny = on_action;

    let mut deny_btn = div()
        .id(SharedString::from(format!(
            "fabushi-domain-deny-{}",
            card.approval_id
        )))
        .h(px(30.0))
        .px(px(11.0))
        .rounded(px(8.0))
        .bg(TdesktopThemePalette::rgba_with_alpha(CARD_DANGER, 0.14))
        .border_1()
        .border_color(TdesktopThemePalette::rgba_with_alpha(CARD_DANGER, 0.4))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(CARD_DANGER))
        .child(if is_zh { "拒绝" } else { "Deny" });

    let mut once_btn = div()
        .id(SharedString::from(format!(
            "fabushi-domain-allow-once-{}",
            card.approval_id
        )))
        .h(px(30.0))
        .px(px(11.0))
        .rounded(px(8.0))
        .bg(ob.bg_control())
        .border_1()
        .border_color(ob.border_strong_hairline())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ob.text_primary())
        .child(if is_zh { "本次允许" } else { "Allow Once" });

    let mut always_btn = div()
        .id(SharedString::from(format!(
            "fabushi-domain-allow-always-{}",
            card.approval_id
        )))
        .h(px(30.0))
        .px(px(11.0))
        .rounded(px(8.0))
        .bg(ob.accent())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(0xFFFFFF))
        .child(if is_zh {
            "永久加入白名单"
        } else {
            "Allow Always"
        });

    if unlocked {
        deny_btn = deny_btn.cursor_pointer().hover(|s| s.opacity(0.85)).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                act_deny(
                    this,
                    InteractiveCardAction::BotAssist(
                        BotAssistCardAction::ResolveDomainApproval {
                            card_id: cid_deny.clone(),
                            approval_id: aid_deny.clone(),
                            decision: OriginApprovalDecision::Deny {
                                note: deny_note_payload.clone(),
                            },
                        },
                    ),
                    cx,
                );
            }),
        );
        once_btn = once_btn
            .cursor_pointer()
            .hover(|s| s.bg(ob.bg_control_hover()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    act_once(
                        this,
                        InteractiveCardAction::BotAssist(
                            BotAssistCardAction::ResolveDomainApproval {
                                card_id: cid_once.clone(),
                                approval_id: aid_once.clone(),
                                decision: OriginApprovalDecision::AllowOnce,
                            },
                        ),
                        cx,
                    );
                }),
            );
        always_btn = always_btn
            .cursor_pointer()
            .hover(|s| s.bg(ob.accent_hover()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    act_always(
                        this,
                        InteractiveCardAction::BotAssist(
                            BotAssistCardAction::ResolveDomainApproval {
                                card_id: cid_always.clone(),
                                approval_id: aid_always.clone(),
                                decision: OriginApprovalDecision::AllowAlways,
                            },
                        ),
                        cx,
                    );
                }),
            );
    } else {
        deny_btn = deny_btn.opacity(0.45);
        once_btn = once_btn.opacity(0.45);
        always_btn = always_btn.opacity(0.45);
    }

    root = root.child(
        div()
            .w_full()
            .pt(px(2.0))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(deny_btn)
            .child(once_btn)
            .child(always_btn),
    );

    root.into_any_element()
}
