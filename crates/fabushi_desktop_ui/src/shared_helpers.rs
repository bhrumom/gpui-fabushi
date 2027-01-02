//! Pure shared helpers and enums lifted out of `fabushi_desktop` so extracted feature crates
//! (`bots`, `browser`, `community`, `content_hub`) remain strictly acyclic.

use std::path::{Path, PathBuf};

/// Clamps `idx` down to the nearest valid UTF-8 character boundary in `s`.
pub fn clamp_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

const PEER_COLORS: [u32; 7] = [
    0xE17076, 0xFAA774, 0xA695E7, 0x7BC862, 0x6EC9CB, 0x65AADD, 0xEE7AAE,
];

pub fn peer_avatar_color(id: u64) -> u32 {
    PEER_COLORS[(id as usize) % PEER_COLORS.len()]
}

pub fn derive_initials(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() >= 2 {
        let two: String = words
            .iter()
            .filter_map(|w| {
                w.chars()
                    .find(|c| c.is_alphanumeric())
                    .or_else(|| w.chars().next())
            })
            .take(2)
            .collect();
        if !two.is_empty() {
            return two.to_uppercase();
        }
    }
    let single = words.first().copied().unwrap_or(trimmed);
    let alnum: Vec<char> = single.chars().filter(|c| c.is_alphanumeric()).collect();
    if !alnum.is_empty() {
        if alnum.iter().all(|c| c.is_ascii_digit()) {
            return alnum.into_iter().take(2).collect();
        }
        return alnum[0].to_uppercase().collect();
    }
    single
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default()
}

/// Resolves the current desktop user's home directory across macOS, Linux, and Windows.
pub fn resolve_local_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()))
        .map(PathBuf::from)
}

/// Opens a local file or directory with the OS file manager / default handler.
pub fn open_path_with_os(path: &Path, reveal_parent: bool) {
    let target = if reveal_parent {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("open");
        if reveal_parent && path.is_file() {
            cmd.arg("-R").arg(path);
        } else {
            cmd.arg(target);
        }
        let _ = cmd.spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("explorer");
        if reveal_parent && path.is_file() {
            cmd.arg(format!("/select,{}", path.display()));
        } else {
            cmd.arg(target);
        }
        let _ = cmd.spawn();
    }
}

/// Validates an external browser URL (`http://` or `https://`), rejecting control characters,
/// whitespace, dangerous raw characters, and (on Windows `cmd /C start`) shell metacharacters.
pub fn validate_external_browser_url_for_os(
    url: &str,
    windows_cmd_strict: bool,
) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Empty external URL".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("External URL contains forbidden control or whitespace characters".to_string());
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, '"' | '\'' | '<' | '>' | '|' | '^' | '`' | '\\'))
    {
        return Err("External URL contains unsafe characters".to_string());
    }
    if windows_cmd_strict && trimmed.chars().any(|c| matches!(c, '&' | '%')) {
        return Err("External URL contains unsafe Windows shell metacharacters".to_string());
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err("Only http:// and https:// URLs with a valid host can be opened externally".to_string());
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(
            "Only http:// and https:// URLs with a valid host can be opened externally".to_string(),
        );
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map(|(_, hp)| hp).unwrap_or(authority);
    let host_valid = if let Some(after_open) = host_port.strip_prefix('[') {
        after_open
            .split_once(']')
            .is_some_and(|(ipv6, port_part)| {
                !ipv6.is_empty()
                    && (port_part.is_empty()
                        || port_part
                            .strip_prefix(':')
                            .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())))
            })
    } else {
        let (host, port_opt) = match host_port.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (host_port, None),
        };
        !host.is_empty()
            && port_opt.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    };
    if !host_valid {
        return Err(
            "Only http:// and https:// URLs with a valid host can be opened externally".to_string(),
        );
    }
    Ok(trimmed.to_string())
}

/// Validates an external browser URL for the current target OS.
pub fn validate_external_browser_url(url: &str) -> Result<String, String> {
    validate_external_browser_url_for_os(url, cfg!(target_os = "windows"))
}

/// Opens an `http://` or `https://` URL in the user's default system browser.
pub fn open_external_url_in_system_browser(url: &str) -> Result<(), String> {
    let validated = validate_external_browser_url(url)?;
    #[cfg(target_os = "macos")]
    let spawn_res = std::process::Command::new("open").arg(&validated).spawn();
    #[cfg(target_os = "linux")]
    let spawn_res = std::process::Command::new("xdg-open")
        .arg(&validated)
        .spawn();
    #[cfg(target_os = "windows")]
    let spawn_res = std::process::Command::new("cmd")
        .args(["/C", "start", "", &validated])
        .spawn();
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let spawn_res: std::io::Result<std::process::Child> = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "Unsupported OS for external browser launch",
    ));

    spawn_res
        .map(|_| ())
        .map_err(|e| format!("无法打开系统浏览器: {e}"))
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Leniently decodes valid `%XX` byte sequences (leaving malformed `%` literals intact)
/// and converts the resulting bytes via `String::from_utf8_lossy`.
pub fn lenient_percent_decode_once(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Collapses arbitrary-depth repeated `%25` chains (`%252525...61` -> `%2561`) in a single O(N)
/// scan so even 100x-nested percent-encoding converges in <= 2 decode passes with zero DoS risk.
/// Safe for UTF-8 because `%`, `2`, and `5` are single-byte ASCII (`< 0x80`).
pub fn collapse_repeated_percent25_chains(input: &str) -> String {
    if !input.contains("%25") {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 4 < bytes.len()
            && bytes[i + 1] == b'2'
            && bytes[i + 2] == b'5'
            && bytes[i + 3] == b'2'
            && bytes[i + 4] == b'5'
        {
            out.extend_from_slice(b"%25");
            i += 3;
            while i + 1 < bytes.len() && bytes[i] == b'2' && bytes[i + 1] == b'5' {
                i += 2;
            }
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Sanitizes a bot username handle, stripping leading `@` and whitespace and rejecting empty,
/// dot-only (e.g. `.`, `..`), or otherwise malformed slugs so UI never displays `@.` or `@`.
pub fn sanitize_miniapp_bot_username(raw: &str) -> Option<&str> {
    let clean = raw.trim().trim_start_matches('@').trim();
    if clean.is_empty()
        || clean.starts_with('.')
        || clean.ends_with('.')
        || !clean.chars().any(|c| c.is_ascii_alphanumeric())
        || clean
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'))
    {
        return None;
    }
    Some(clean)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotSlashCommandItem {
    pub command: String,
    pub description: String,
    pub bot_username: String,
    pub avatar_initials: String,
    pub avatar_color: u32,
}

/// Legacy category filter enum retained for API/test compatibility; the unified 刷一刷 feed
/// streams all UI plugins, 3D worlds, games, and interactive code scenes without a category bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ImmersiveFeedFilter {
    #[default]
    All,
    CodeScenes,
    Games,
    Books,
    Moments,
}

impl ImmersiveFeedFilter {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::CodeScenes => "code_scenes",
            Self::Games => "games",
            Self::Books => "books",
            Self::Moments => "moments",
        }
    }

    pub fn label(self, lang: &str) -> &'static str {
        let zh = lang.starts_with("zh");
        match self {
            Self::All => {
                if zh {
                    "全部"
                } else {
                    "All"
                }
            }
            Self::CodeScenes => {
                if zh {
                    "互动场景"
                } else {
                    "Scenes"
                }
            }
            Self::Games => {
                if zh {
                    "游戏"
                } else {
                    "Games"
                }
            }
            Self::Books => {
                if zh {
                    "书籍"
                } else {
                    "Books"
                }
            }
            Self::Moments => {
                if zh {
                    "动态"
                } else {
                    "Moments"
                }
            }
        }
    }
}

/// Sub-tabs displayed inside the Settings -> Plugins management page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsPluginsTab {
    #[default]
    Plugins,
    Apps,
    Assistants,
    Mcp,
    Skills,
}

/// Collapses internal whitespace and newlines into single spaces.
pub fn collapse_single_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Concise single-line preview helper for compact browser dock summary pills.
pub fn format_compact_queue_preview_text(raw_text: &str, is_zh: bool) -> String {
    let trimmed = raw_text.trim();
    let mut lines = trimmed.lines();
    if let Some(first_line) = lines.next().map(str::trim) {
        if let Some(rest) = first_line.strip_prefix("The workflow ") {
            if let Some(quoted) = rest.strip_suffix(" gives you one step.").map(str::trim) {
                let title = if quoted.len() >= 2
                    && ((quoted.starts_with('"') && quoted.ends_with('"'))
                        || (quoted.starts_with('\'') && quoted.ends_with('\'')))
                {
                    collapse_single_line(&quoted[1..quoted.len() - 1])
                } else {
                    collapse_single_line(quoted)
                };
                let body = lines.collect::<Vec<_>>().join(" ");
                let body_clean = collapse_single_line(&body);
                if !title.is_empty() && !body_clean.is_empty() {
                    return format!("[{title}] {body_clean}");
                }
                if !title.is_empty() {
                    return title;
                }
            }
        }
    }
    let clean = collapse_single_line(trimmed);
    if clean.is_empty() {
        return if is_zh { "（空消息）" } else { "(empty)" }.to_string();
    }
    clean
}

pub fn line_range_at(text: &str, byte_idx: usize) -> std::ops::Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let pos = clamp_char_boundary(text, byte_idx);
    let line_start = text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[pos..]
        .find('\n')
        .map(|off| pos + off)
        .unwrap_or(text.len());
    line_start..line_end
}

pub fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(s, idx);
    if idx == 0 {
        return 0;
    }
    let mut p = idx - 1;
    while p > 0 && !s.is_char_boundary(p) {
        p -= 1;
    }
    p
}

pub fn next_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut n = idx + 1;
    while n < s.len() && !s.is_char_boundary(n) {
        n += 1;
    }
    n
}
