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

/// Desktop-native browser subagent timeline cards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BotAssistCard {
    /// Collapsible step/artifact summary card for a browser subagent session.
    BrowserSubagentActivity(BrowserSubagentActivityCard),
    /// First-visit domain approval prompt card with IDN anti-spoofing and 500ms InputGuard.
    BrowserDomainApproval(BrowserDomainApprovalCard),
}

impl BotAssistCard {
    pub fn card_id(&self) -> &str {
        match self {
            Self::BrowserSubagentActivity(c) => &c.card_id,
            Self::BrowserDomainApproval(c) => &c.card_id,
        }
    }

    pub fn status(&self) -> AssistCardStatus {
        match self {
            Self::BrowserSubagentActivity(c) => c.status,
            Self::BrowserDomainApproval(c) => c.status,
        }
    }

    pub fn origin(&self) -> &str {
        match self {
            Self::BrowserSubagentActivity(c) => &c.current_origin,
            Self::BrowserDomainApproval(c) => &c.origin,
        }
    }

    pub fn browser_session_id(&self) -> &str {
        match self {
            Self::BrowserSubagentActivity(c) => &c.browser_session_id,
            Self::BrowserDomainApproval(c) => &c.browser_session_id,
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
    let _ = (login_draft, active_login_field, ime_preedit, click_draft, domain_prompt, agent_name, lang_id, cx, on_action);
    let _ = card;
    div()
        .id("bot-assist-card")
        .w_full()
        .p(px(12.0))
        .rounded(px(12.0))
        .bg(rgb(palette.card_bg))
        .border_1()
        .border_color(rgb(palette.border_fg))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(palette.text_primary))
                .child("Fabushi Assist Card"),
        )
        .into_any_element()
}
