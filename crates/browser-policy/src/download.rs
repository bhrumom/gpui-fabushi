//! Download filename sanitization, bidi stripping, executable-type detection, and URL allow-list
//! shared identically by `browser-pane` (app) and `opencode-browser-engine` (sidecar).

/// Maximum character count for a sanitized download filename (preserving the trailing extension).
pub const MAX_DOWNLOAD_NAME_CHARS: usize = 120;
/// Maximum character count for a reported download MIME type.
const MAX_DOWNLOAD_MIME_CHARS: usize = 128;

/// Returns `true` for Unicode bidirectional formatting controls and BOM/ZWNBSP that can spoof
/// filenames (for example `invoice_\u{202E}fdp.exe`).
pub fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Sanitizes an untrusted download filename (`suggested_name`) for safe UI display and cross-OS
/// filesystem storage:
/// - Bounds input scanning before allocating,
/// - Strips Unicode bidi overrides/isolates/marks (`U+202A..=U+202E`, `U+2066..=U+2069`,
///   `U+200E`, `U+200F`, `U+061C`, `U+FEFF`),
/// - Replaces filesystem-unsafe characters (`< > : " / \ | ? *`) and control characters with `_`,
/// - Drops leading spaces and trailing dots/spaces,
/// - Preserves at most the trailing `MAX_DOWNLOAD_NAME_CHARS` (120) characters (keeping the real
///   extension intact),
/// - Replaces empty, `"."`, or `".."` with `"file"`,
/// - Prefixes `_` onto Windows reserved device names (`CON`, `NUL.txt`, `COM1`, `COM¹`, etc.).
pub fn sanitize_download_name(raw: &str) -> String {
    // Bound work on hostile multi-megabyte `Content-Disposition` filenames while keeping the tail
    // (where the extension lives).
    let bounded = tail_bytes(raw, 4096);
    let cleaned: String = bounded
        .chars()
        .filter(|&c| !is_bidi_control(c))
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_start_matches(' ').trim_end_matches(['.', ' ']);
    let chars: Vec<char> = trimmed.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(MAX_DOWNLOAD_NAME_CHARS)..]
        .iter()
        .collect();
    let tail = tail.trim_start_matches(' ').trim_end_matches(['.', ' ']);
    if tail.is_empty() || tail == "." || tail == ".." {
        return "file".to_owned();
    }
    let stem = tail.split('.').next().unwrap_or_default().trim_end();
    if crate::is_windows_device_name(stem) {
        let mut out = String::with_capacity(tail.len().min(MAX_DOWNLOAD_NAME_CHARS) + 1);
        out.push('_');
        if tail.chars().count() >= MAX_DOWNLOAD_NAME_CHARS {
            // Drop the first character after prefixing `_` (e.g. `CON...exe` -> `_ON...exe`)
            // so the trailing extension is never truncated.
            for c in tail.chars().skip(1) {
                out.push(c);
            }
        } else {
            out.push_str(tail);
        }
        return out.trim_end_matches(['.', ' ']).to_owned();
    }
    tail.to_owned()
}

/// Sanitizes and bounds a reported download MIME type for wire transport and UI display.
pub fn sanitize_download_mime(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|&c| !is_bidi_control(c) && !c.is_control())
        .take(MAX_DOWNLOAD_MIME_CHARS)
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        "application/octet-stream".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Returns `true` when `name` ends in an OS executable, script, installer, bundle, shortcut, or
/// disk-image extension that must never be written silently or suggested un-neutralized.
pub fn is_dangerous_download_extension(name: &str) -> bool {
    let clean = sanitize_download_name(name);
    let Some((stem, ext)) = clean.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() || ext.is_empty() {
        return false;
    }
    let ext = ext.to_ascii_lowercase();
    matches!(
        ext.as_str(),
        // Windows executables, installers, scripts, shortcuts, disk images
        "exe"
            | "bat"
            | "cmd"
            | "com"
            | "cpl"
            | "pif"
            | "scr"
            | "ps1"
            | "psm1"
            | "psd1"
            | "ps1xml"
            | "msi"
            | "msp"
            | "mst"
            | "msix"
            | "msixbundle"
            | "appx"
            | "appxbundle"
            | "lnk"
            | "url"
            | "scf"
            | "inf"
            | "ins"
            | "isp"
            | "reg"
            | "msc"
            | "vbs"
            | "vbe"
            | "vb"
            | "wsf"
            | "wsh"
            | "hta"
            | "jse"
            | "chm"
            | "sct"
            | "wsc"
            | "application"
            | "gadget"
            | "diagcab"
            | "settingcontent-ms"
            | "library-ms"
            | "searchconnector-ms"
            | "shb"
            | "shs"
            | "dll"
            | "sys"
            | "drv"
            | "ocx"
            | "jar"
            | "jnlp"
            | "iso"
            | "img"
            | "vhd"
            | "vhdx"
            // macOS bundles, installers, scripts, internet/terminal launchers
            | "app"
            | "dmg"
            | "pkg"
            | "mpkg"
            | "command"
            | "tool"
            | "action"
            | "workflow"
            | "terminal"
            | "scpt"
            | "applescript"
            | "osa"
            | "inetloc"
            | "webloc"
            | "fileloc"
            // Linux / Unix scripts, packages, desktop launchers
            | "sh"
            | "bash"
            | "zsh"
            | "csh"
            | "ksh"
            | "run"
            | "desktop"
            | "appimage"
            | "deb"
            | "rpm"
    )
}

/// Returns `true` when `mime` denotes a directly-executable binary, installer, or OS shell script.
pub fn is_dangerous_download_mime(mime: &str) -> bool {
    let base = mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    matches!(
        base.as_str(),
        "application/x-msdownload"
            | "application/x-msdos-program"
            | "application/x-dosexec"
            | "application/x-executable"
            | "application/x-mach-binary"
            | "application/x-elf"
            | "application/x-sharedlib"
            | "application/x-msi"
            | "application/x-ms-shortcut"
            | "application/x-bat"
            | "application/x-csh"
            | "application/x-sh"
            | "application/x-shellscript"
            | "text/x-shellscript"
            | "application/hta"
            | "application/x-apple-diskimage"
            | "application/java-archive"
            | "application/x-java-jnlp-file"
            | "application/x-powershell"
            | "application/vnd.microsoft.portable-executable"
    )
}

/// Returns `true` when either the sanitized filename extension or the MIME type is executable.
pub fn is_dangerous_download(name: &str, mime: &str) -> bool {
    is_dangerous_download_extension(name) || is_dangerous_download_mime(mime)
}

/// Strict allow-list for download URLs (`can_download`, `on_before_download`, and `SaveImage`).
///
/// Allows only:
/// - `http:` / `https:` without embedded credentials,
/// - safe `data:` URLs (excluding HTML, XHTML, script, active/base64 SVG, control/bidi headers,
///   and dangerous executable MIME types),
/// - `blob:` URLs whose inner origin is `null/` or credential-free `http:`/`https:`.
///
/// Unconditionally rejects `file:`, `oc-preview:`, `chrome-extension:`, `chrome:`, `devtools:`,
/// credentialed `http(s):`, `blob:chrome-extension:`, `blob:oc-preview:`, and `blob:file:`.
pub fn download_url_allowed(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    if crate::destination_origin(trimmed).is_some() {
        return true;
    }
    if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        return is_safe_data_download_url(&trimmed[5..]);
    }
    if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("blob:"))
    {
        let rest = &trimmed[5..];
        let is_null_blob = rest
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("null/"));
        return is_null_blob || crate::destination_origin(rest).is_some();
    }
    false
}

/// Maximum byte length scanned for inline non-base64 `data:image/svg+xml` download payloads;
/// oversized inline SVG `data:` URLs fail closed (legitimate large exports use `blob:` URLs).
const MAX_INLINE_SVG_DATA_SCAN_BYTES: usize = 256 * 1024;

fn is_safe_data_download_url(after_colon: &str) -> bool {
    let Some((meta, payload)) = after_colon.split_once(',') else {
        return false;
    };
    if meta.chars().any(|c| is_bidi_control(c) || c.is_control()) {
        return false;
    }
    let mut parts = meta.split(';');
    let raw_mime = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
    let is_base64 = parts.any(|p| p.trim().eq_ignore_ascii_case("base64"));

    // RFC 2397 defaults an omitted media type (`data:,hello`) to `text/plain;charset=US-ASCII`.
    if raw_mime.is_empty() {
        return true;
    }
    if is_dangerous_download_mime(&raw_mime) {
        return false;
    }
    if matches!(
        raw_mime.as_str(),
        "text/html"
            | "application/xhtml+xml"
            | "text/javascript"
            | "application/javascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "application/ecmascript"
            | "text/vbscript"
            | "application/x-vbscript"
            | "multipart/related"
    ) {
        return false;
    }
    if raw_mime == "image/svg+xml" {
        if is_base64 || payload.len() > MAX_INLINE_SVG_DATA_SCAN_BYTES {
            return false;
        }
        return !svg_data_payload_has_active_content(payload);
    }
    true
}

fn svg_data_payload_has_active_content(payload: &str) -> bool {
    let decoded = percent_decode_ascii_lower(payload);
    if decoded.contains("<script")
        || decoded.contains("<foreignobject")
        || decoded.contains("<iframe")
        || decoded.contains("<object")
        || decoded.contains("<embed")
        || decoded.contains("javascript:")
        || decoded.contains("vbscript:")
        || decoded.contains("data:text/html")
        || decoded.contains("&#")
    {
        return true;
    }
    let bytes = decoded.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        let boundary = i == 0
            || bytes[i - 1].is_ascii_whitespace()
            || matches!(bytes[i - 1], b'<' | b'/' | b'"' | b'\'');
        if boundary && bytes[i] == b'o' && bytes[i + 1] == b'n' && bytes[i + 2].is_ascii_alphabetic()
        {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                j += 1;
            }
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn percent_decode_ascii_lower(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            let b = (hi << 4) | lo;
            if b.is_ascii() {
                out.push((b as char).to_ascii_lowercase());
            } else {
                out.push(' ');
            }
            i += 3;
            continue;
        }
        if bytes[i].is_ascii() {
            out.push((bytes[i] as char).to_ascii_lowercase());
        } else {
            out.push(' ');
        }
        i += 1;
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn tail_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len() - max_bytes;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}
