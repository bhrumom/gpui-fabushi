//! Standard plugin archive extraction (`.zip`, `.tar.gz`/`.tgz`, `.tar`, and legacy `.fapp`),
//! single-root stripping, OS/VCS junk filtering, and portable Agent Plugin metadata types.

use std::collections::BTreeMap;
use std::io::{Cursor, Read};

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use super::manifest::validate_safe_archive_rel_path;
use super::package::{
    INTEGRITY_PATH, MAX_FAPP_COMPRESSED_BYTES, MAX_FAPP_COMPRESSION_RATIO, MAX_FAPP_FILES,
    MAX_FAPP_RATIO_THRESHOLD_BYTES, MAX_FAPP_SINGLE_FILE_BYTES, MAX_FAPP_UNCOMPRESSED_BYTES,
    PackageError, SIGNATURE_PATH,
};
use super::package_verify::verify_raw_zip_central_directory;
use crate::marketplace::{McpKeyValue, McpServerConfig, McpTransport};

/// Legacy `.fapp` MIME type still accepted for backward compatibility with older clients/records.
pub const FABUSHI_LEGACY_FAPP_MIME_TYPE: &str = "application/vnd.fabushi.app+zip";

/// Supported standard archive filename suffixes (case-insensitive).
pub const FABUSHI_PLUGIN_ARCHIVE_EXTENSIONS: &[&str] = &["zip", "tar.gz", "tgz", "tar", "fapp"];

/// Returns `true` when `filename` ends with a supported standard plugin archive suffix.
pub fn is_supported_plugin_archive_filename(filename: &str) -> bool {
    let lower = filename.trim().to_ascii_lowercase();
    lower.ends_with(".zip")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar")
        || lower.ends_with(".fapp")
}

/// Detected container format of an uploaded plugin archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginArchiveFormat {
    Zip,
    TarGz,
    Tar,
    LegacyFapp,
}

impl PluginArchiveFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::TarGz => "tar.gz",
            Self::Tar => "tar",
            Self::LegacyFapp => "fapp",
        }
    }
}

/// Auto-detected semantic kind of a plugin archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginPackageKind {
    /// Native Fabushi offline UI / WASM / full-capability plugin (`manifest.json`).
    FabushiApp,
    /// Portable Agent Plugin / Codex / Claude / Cursor bundle (`plugin.json`, `.codex-plugin/`, `mcp.json`).
    AgentPlugin,
    /// Plain static HTML/JS/CSS web bundle (`index.html` without `manifest.json`).
    StaticWebApp,
    /// Pure skill bundle containing one or more `SKILL.md` instruction files.
    SkillPack,
    /// Zero-token or hybrid scheduled automation plugin pack (`automations.json` + optional `scripts/`, `SKILL.md`, `ui/`, or `logic/plugin.wasm`).
    AutomationPack,
}

impl PluginPackageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FabushiApp => "fabushiApp",
            Self::AgentPlugin => "agentPlugin",
            Self::StaticWebApp => "staticWebApp",
            Self::SkillPack => "skillPack",
            Self::AutomationPack => "automationPack",
        }
    }

    pub fn display_label(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::FabushiApp, true) => "Fabushi 应用插件",
            (Self::FabushiApp, false) => "Fabushi App Plugin",
            (Self::AgentPlugin, true) => "Agent / Codex 标准插件",
            (Self::AgentPlugin, false) => "Agent / Codex Plugin",
            (Self::StaticWebApp, true) => "静态网页插件",
            (Self::StaticWebApp, false) => "Static Web Plugin",
            (Self::SkillPack, true) => "AI 技能包",
            (Self::SkillPack, false) => "AI Skill Pack",
            (Self::AutomationPack, true) => "自动化插件包",
            (Self::AutomationPack, false) => "Automation Plugin",
        }
    }
}

/// Discovered `SKILL.md` asset inside an archive, already verified by `scan_skill_content`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSkillAsset {
    pub slug: String,
    pub title: String,
    pub description: String,
    pub rel_path: String,
    pub content: String,
}

/// Discovered MCP server entry from `mcp.json` or `.mcp.json` inside an archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginMcpServerSpec {
    pub id: String,
    pub name: String,
    pub transport: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_type: Option<String>,
    #[serde(default)]
    pub requires_local_execution: bool,
}

impl PluginMcpServerSpec {
    /// Converts this discovered plugin MCP spec into a canonical [`McpServerConfig`] ready
    /// for registration in Fabushi's unified MCP Hub.
    pub fn to_marketplace_config(&self, plugin_slug: &str) -> McpServerConfig {
        let transport = match self.transport.to_ascii_lowercase().as_str() {
            "stdio" => McpTransport::Stdio,
            "sse" => McpTransport::Sse,
            _ => McpTransport::Http,
        };
        let clean_plugin = sanitize_slug(plugin_slug, "plugin");
        let clean_server = sanitize_slug(&self.id, "server");
        McpServerConfig {
            id: format!("plugin-{clean_plugin}-{clean_server}"),
            name: self.name.clone(),
            transport,
            url: self.url.clone(),
            command: self.command.clone(),
            args: self.args.clone(),
            env: self
                .env
                .iter()
                .map(|(k, v)| McpKeyValue {
                    key: k.clone(),
                    value: v.clone(),
                })
                .collect(),
            headers: self
                .headers
                .iter()
                .map(|(k, v)| McpKeyValue {
                    key: k.clone(),
                    value: v.clone(),
                })
                .collect(),
            enabled: true,
        }
    }
}

/// Discovered lifecycle hook entry from `hooks/hooks.json` inside an archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginHookSpec {
    pub event: String,
    pub command: String,
    pub rel_path: String,
    pub requires_trust_review: bool,
}

/// Extracted, junk-filtered, and single-root-normalized archive contents in memory.
#[derive(Debug, Clone)]
pub struct ExtractedPluginArchive {
    pub format: PluginArchiveFormat,
    pub files: BTreeMap<String, Vec<u8>>,
    pub stripped_root_dir: Option<String>,
    pub skipped_junk_count: usize,
    pub had_integrity_or_signature: bool,
}

/// Detects the archive container format from magic bytes (and optional filename hint).
pub fn detect_archive_format(
    bytes: &[u8],
    file_name_hint: Option<&str>,
) -> Option<PluginArchiveFormat> {
    if bytes.len() >= 4
        && (&bytes[0..4] == b"PK\x03\x04"
            || &bytes[0..4] == b"PK\x05\x06"
            || &bytes[0..4] == b"PK\x07\x08")
    {
        let is_legacy = file_name_hint
            .map(str::trim)
            .is_some_and(|n| n.to_ascii_lowercase().ends_with(".fapp"));
        return Some(if is_legacy {
            PluginArchiveFormat::LegacyFapp
        } else {
            PluginArchiveFormat::Zip
        });
    }
    if bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B {
        return Some(PluginArchiveFormat::TarGz);
    }
    if bytes.len() >= 263 && &bytes[257..262] == b"ustar" {
        return Some(PluginArchiveFormat::Tar);
    }
    None
}

/// Sanitizes an arbitrary string into a valid kebab-case slug (`^[a-z0-9][a-z0-9-]{0,63}$`).
pub(super) fn sanitize_slug(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    let truncated: String = trimmed.chars().take(48).collect();
    let final_slug = truncated.trim_end_matches('-').to_string();
    if final_slug.is_empty() {
        fallback.to_string()
    } else {
        final_slug
    }
}

pub(super) fn is_ignorable_archive_junk_path(rel_path: &str) -> bool {
    for seg in rel_path.split('/') {
        if matches!(
            seg,
            "__MACOSX"
                | ".DS_Store"
                | "Thumbs.db"
                | "desktop.ini"
                | ".git"
                | ".gitignore"
                | ".hg"
                | ".svn"
                | ".vscode"
                | ".idea"
                | "node_modules"
                | "target"
                | "__pycache__"
        ) || seg.starts_with("._")
        {
            return true;
        }
    }
    false
}

fn normalize_raw_archive_path(raw: &str) -> Result<String, String> {
    if raw.contains('\0') || raw.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return Err("path contains NUL or control character".to_string());
    }
    let replaced = raw.replace('\\', "/");
    if replaced.starts_with('/') {
        return Err("absolute archive path rejected".to_string());
    }
    let bytes = replaced.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err("drive-prefixed archive path rejected".to_string());
    }
    let trimmed = replaced.trim_end_matches('/');
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() {
            return Err("empty path segment rejected".to_string());
        }
        if seg == "." {
            if parts.is_empty() {
                continue;
            }
            return Err("internal '.' path segment rejected".to_string());
        }
        if seg == ".." {
            return Err("path traversal segment '..' rejected".to_string());
        }
        if browser_policy::is_windows_device_name(seg.split('.').next().unwrap_or(seg)) {
            return Err(format!("reserved device name `{seg}`"));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err("empty archive path".to_string());
    }
    validate_safe_archive_rel_path(&parts.join("/"))
}

const RESERVED_PLUGIN_ROOT_DIRS: &[&str] = &[
    "skills",
    "ui",
    "assets",
    "logic",
    "workflows",
    "automations",
    "hooks",
    "scripts",
    "references",
    "dist",
    "public",
    "src",
    ".codex-plugin",
    ".claude-plugin",
    ".cursor-plugin",
    ".codebuddy-plugin",
    ".agents",
];

fn strip_single_top_level_dir(
    files: BTreeMap<String, Vec<u8>>,
) -> (BTreeMap<String, Vec<u8>>, Option<String>) {
    if files.is_empty() {
        return (files, None);
    }
    let mut shared_prefix: Option<&str> = None;
    for path in files.keys() {
        let Some((first, rest)) = path.split_once('/') else {
            return (files, None);
        };
        if rest.is_empty() || RESERVED_PLUGIN_ROOT_DIRS.contains(&first) {
            return (files, None);
        }
        match shared_prefix {
            None => shared_prefix = Some(first),
            Some(existing) if existing == first => {}
            Some(_) => return (files, None),
        }
    }
    let Some(prefix) = shared_prefix.map(str::to_string) else {
        return (files, None);
    };
    let strip_pat = format!("{prefix}/");
    let mut stripped = BTreeMap::new();
    for (path, data) in files {
        let rel = path.strip_prefix(&strip_pat).unwrap_or(&path).to_string();
        stripped.insert(rel, data);
    }
    (stripped, Some(prefix))
}

struct BoundedBombReader<R> {
    inner: R,
    compressed_len: u64,
    total_read: u64,
    max_total: u64,
}

impl<R: Read> Read for BoundedBombReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n == 0 {
            return Ok(0);
        }
        self.total_read = self.total_read.saturating_add(n as u64);
        if self.total_read > self.max_total {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "tar uncompressed stream exceeds maximum allowed bytes",
            ));
        }
        let denom = self.compressed_len.max(1);
        if self.total_read > MAX_FAPP_RATIO_THRESHOLD_BYTES
            && self.total_read > denom.saturating_mul(MAX_FAPP_COMPRESSION_RATIO)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "tar compression ratio exceeded zip-bomb limit",
            ));
        }
        Ok(n)
    }
}

fn extract_zip_entries_lenient_junk(
    bytes: &[u8],
) -> Result<(BTreeMap<String, Vec<u8>>, usize), PackageError> {
    verify_raw_zip_central_directory(bytes)?;
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).map_err(|e| PackageError::Zip(e.to_string()))?;
    if archive.len() > MAX_FAPP_FILES.saturating_mul(2) {
        return Err(PackageError::TooManyFiles {
            count: archive.len(),
            max: MAX_FAPP_FILES,
        });
    }

    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_uncompressed = 0usize;
    let mut skipped_junk = 0usize;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| PackageError::Zip(format!("entry #{i}: {e}")))?;
        let raw_name = entry
            .name()
            .map_err(|e| PackageError::UnsafeArchiveEntry {
                path: format!("entry#{i}"),
                reason: format!("invalid UTF-8 archive entry name: {e}"),
            })?
            .into_owned();
        if let Some(mode) = entry.unix_mode() {
            if (mode & 0o170000) == 0o120000 {
                return Err(PackageError::UnsafeArchiveEntry {
                    path: raw_name,
                    reason: "symlink entry rejected".to_string(),
                });
            }
        }
        let trimmed = raw_name.trim_end_matches(['/', '\\']);
        if trimmed.is_empty() || trimmed == "." {
            continue;
        }
        let clean_path = normalize_raw_archive_path(&raw_name).map_err(|reason| {
            PackageError::UnsafeArchiveEntry {
                path: raw_name.clone(),
                reason,
            }
        })?;
        if is_ignorable_archive_junk_path(&clean_path) {
            skipped_junk = skipped_junk.saturating_add(1);
            continue;
        }
        if entry.is_dir() {
            continue;
        }
        if files.contains_key(&clean_path) {
            return Err(PackageError::DuplicateArchiveEntry { path: clean_path });
        }
        if files.len() >= MAX_FAPP_FILES {
            return Err(PackageError::TooManyFiles {
                count: files.len() + 1,
                max: MAX_FAPP_FILES,
            });
        }

        let compressed_size = entry.compressed_size();
        let remaining_total = MAX_FAPP_UNCOMPRESSED_BYTES.saturating_sub(total_uncompressed);
        let ratio_cap = MAX_FAPP_RATIO_THRESHOLD_BYTES
            .max(compressed_size.max(1).saturating_mul(MAX_FAPP_COMPRESSION_RATIO));
        let hard_cap = (MAX_FAPP_SINGLE_FILE_BYTES as u64)
            .min(remaining_total as u64)
            .min(ratio_cap);
        let mut buf = Vec::new();
        entry
            .by_ref()
            .take(hard_cap.saturating_add(1))
            .read_to_end(&mut buf)?;
        let uncompressed_len = buf.len() as u64;
        if buf.len() > MAX_FAPP_SINGLE_FILE_BYTES {
            return Err(PackageError::SingleFileTooLarge {
                path: clean_path,
                max: MAX_FAPP_SINGLE_FILE_BYTES,
            });
        }
        if total_uncompressed.saturating_add(buf.len()) > MAX_FAPP_UNCOMPRESSED_BYTES {
            return Err(PackageError::TotalUncompressedTooLarge {
                max: MAX_FAPP_UNCOMPRESSED_BYTES,
            });
        }
        let denom = compressed_size.max(1);
        if uncompressed_len > hard_cap
            || (uncompressed_len > MAX_FAPP_RATIO_THRESHOLD_BYTES
                && uncompressed_len > denom.saturating_mul(MAX_FAPP_COMPRESSION_RATIO))
        {
            return Err(PackageError::ZipBombSuspected {
                path: clean_path,
                ratio: uncompressed_len.div_ceil(denom),
            });
        }
        total_uncompressed = total_uncompressed.saturating_add(buf.len());
        files.insert(clean_path, buf);
    }

    Ok((files, skipped_junk))
}

fn extract_tar_stream<R: Read>(
    reader: R,
    compressed_len: u64,
) -> Result<(BTreeMap<String, Vec<u8>>, usize), PackageError> {
    let bounded = BoundedBombReader {
        inner: reader,
        compressed_len,
        total_read: 0,
        max_total: (MAX_FAPP_UNCOMPRESSED_BYTES as u64).saturating_add(64 * 1024 * 1024),
    };
    let mut archive = tar::Archive::new(bounded);
    let entries = archive
        .entries()
        .map_err(|e| PackageError::Zip(format!("invalid tar archive: {e}")))?;

    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_uncompressed = 0usize;
    let mut skipped_junk = 0usize;

    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| {
            let msg = e.to_string();
            if msg.contains("zip-bomb") {
                PackageError::ZipBombSuspected {
                    path: "tar-stream".to_string(),
                    ratio: MAX_FAPP_COMPRESSION_RATIO + 1,
                }
            } else if msg.contains("exceeds maximum allowed bytes") {
                PackageError::TotalUncompressedTooLarge {
                    max: MAX_FAPP_UNCOMPRESSED_BYTES,
                }
            } else {
                PackageError::Zip(format!("tar entry error: {msg}"))
            }
        })?;
        let entry_type = entry.header().entry_type();
        let raw_path = entry
            .path()
            .map_err(|e| PackageError::UnsafeArchiveEntry {
                path: "<tar-entry>".to_string(),
                reason: format!("invalid tar path: {e}"),
            })?
            .to_string_lossy()
            .into_owned();

        if entry_type.is_symlink() || entry_type.is_hard_link() {
            return Err(PackageError::UnsafeArchiveEntry {
                path: raw_path,
                reason: "symlink or hardlink entry rejected in tar archive".to_string(),
            });
        }
        if entry_type.is_dir() {
            continue;
        }
        if !entry_type.is_file() {
            return Err(PackageError::UnsafeArchiveEntry {
                path: raw_path,
                reason: format!("unsupported tar entry type `{entry_type:?}`"),
            });
        }

        let trimmed = raw_path.trim_end_matches(['/', '\\']);
        if trimmed.is_empty() || trimmed == "." {
            continue;
        }
        let clean_path = normalize_raw_archive_path(&raw_path).map_err(|reason| {
            PackageError::UnsafeArchiveEntry {
                path: raw_path.clone(),
                reason,
            }
        })?;
        if is_ignorable_archive_junk_path(&clean_path) {
            skipped_junk = skipped_junk.saturating_add(1);
            continue;
        }
        if files.contains_key(&clean_path) {
            return Err(PackageError::DuplicateArchiveEntry { path: clean_path });
        }
        if files.len() >= MAX_FAPP_FILES {
            return Err(PackageError::TooManyFiles {
                count: files.len() + 1,
                max: MAX_FAPP_FILES,
            });
        }

        let remaining = MAX_FAPP_UNCOMPRESSED_BYTES.saturating_sub(total_uncompressed);
        let cap = MAX_FAPP_SINGLE_FILE_BYTES.min(remaining);
        let mut buf = Vec::new();
        entry
            .by_ref()
            .take((cap as u64).saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(|e| {
                let msg = e.to_string();
                if msg.contains("zip-bomb") {
                    PackageError::ZipBombSuspected {
                        path: clean_path.clone(),
                        ratio: MAX_FAPP_COMPRESSION_RATIO + 1,
                    }
                } else {
                    PackageError::Io(e)
                }
            })?;
        if buf.len() > MAX_FAPP_SINGLE_FILE_BYTES {
            return Err(PackageError::SingleFileTooLarge {
                path: clean_path,
                max: MAX_FAPP_SINGLE_FILE_BYTES,
            });
        }
        if total_uncompressed.saturating_add(buf.len()) > MAX_FAPP_UNCOMPRESSED_BYTES {
            return Err(PackageError::TotalUncompressedTooLarge {
                max: MAX_FAPP_UNCOMPRESSED_BYTES,
            });
        }
        total_uncompressed = total_uncompressed.saturating_add(buf.len());
        files.insert(clean_path, buf);
    }

    Ok((files, skipped_junk))
}

/// Safely extracts any supported standard plugin archive (`.zip`, `.tar.gz`/`.tgz`, `.tar`, or
/// legacy `.fapp`), enforcing full anti-traversal, symlink rejection, and zip-bomb caps while
/// filtering Finder/Windows/VCS junk and stripping a single wrapper root folder when present.
pub fn extract_standard_archive(
    bytes: &[u8],
    file_name_hint: Option<&str>,
) -> Result<ExtractedPluginArchive, PackageError> {
    if bytes.is_empty() {
        return Err(PackageError::Zip("archive is empty".to_string()));
    }
    if bytes.len() > MAX_FAPP_COMPRESSED_BYTES {
        return Err(PackageError::ArchiveTooLarge {
            size: bytes.len(),
            max: MAX_FAPP_COMPRESSED_BYTES,
        });
    }
    let format = detect_archive_format(bytes, file_name_hint).ok_or_else(|| {
        PackageError::Zip(
            "unsupported archive format (expected standard .zip, .tar.gz / .tgz, or .tar)"
                .to_string(),
        )
    })?;

    let (raw_files, skipped_junk_count) = match format {
        PluginArchiveFormat::Zip | PluginArchiveFormat::LegacyFapp => {
            extract_zip_entries_lenient_junk(bytes)?
        }
        PluginArchiveFormat::TarGz => {
            let gz = GzDecoder::new(Cursor::new(bytes));
            extract_tar_stream(gz, bytes.len() as u64)?
        }
        PluginArchiveFormat::Tar => extract_tar_stream(Cursor::new(bytes), bytes.len() as u64)?,
    };

    let (files, stripped_root_dir) = strip_single_top_level_dir(raw_files);
    if files.is_empty() {
        return Err(PackageError::Zip(
            "archive contains no valid plugin files".to_string(),
        ));
    }
    let had_integrity_or_signature =
        files.contains_key(INTEGRITY_PATH) || files.contains_key(SIGNATURE_PATH);

    Ok(ExtractedPluginArchive {
        format,
        files,
        stripped_root_dir,
        skipped_junk_count,
        had_integrity_or_signature,
    })
}
