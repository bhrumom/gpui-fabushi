//! Per-session role-segregated sandbox path policy and single-segment filename validation.
//!
//! Enforces strict filename confinement and OS-level `O_NOFOLLOW` / reparse-point containment
//! via [`crate::verify_within_root`] and [`crate::verify_local_path`].

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{
    LocalPathError, VerifiedLocalPath, is_bidi_control, is_clsid_folder_name,
    is_dangerous_download_extension, is_windows_device_name, verify_local_path, verify_within_root,
};

/// Maximum number of files permitted in a single sandboxed upload tool call.
pub const MAX_UPLOAD_FILES_PER_CALL: usize = 8;

/// Maximum single-file size (25 MiB) permitted for in-memory / inline-buffer uploads
/// (e.g. `stage_upload_bytes`, MiniApp/WebMCP/WS JSON/Base64 payload channels).
pub const MAX_UPLOAD_FILE_BYTES: u64 = 25 * 1024 * 1024;

/// Maximum combined transfer size (25 MiB) across all files in an in-memory upload call.
pub const MAX_UPLOAD_TOTAL_BYTES: u64 = 25 * 1024 * 1024;

/// Maximum single-file size (2 GiB) permitted for disk-streamed native browser uploads
/// (`DOM.setFileInputFiles` / `Input.dispatchDragEvent` / `SessionSandbox::stage_upload_from_path`),
/// where Chromium streams bytes directly from disk without buffering into IPC/JSON RAM.
pub const MAX_BROWSER_DISK_UPLOAD_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Maximum combined size (4 GiB) across all files in a single disk-streamed browser upload call.
pub const MAX_BROWSER_DISK_UPLOAD_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Maximum UTF-8 byte length for a single-segment sandbox filename.
const MAX_SANDBOX_FILENAME_BYTES: usize = 255;

/// Role-segregated subdirectory inside a browser subagent session sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxRole {
    /// Host-staged upload files for `<input type="file">`. The browser subagent must never read
    /// file contents here and may only reference single-segment filenames; cleared on cross-origin
    /// navigation or turn completion.
    Uploads,
    /// Host-provided read-only reference files and browser screenshots.
    References,
    /// Isolated per-session browser download directory (never mirrors to user `~/Downloads` by default).
    Downloads,
}

impl SandboxRole {
    /// Canonical subdirectory name under the session sandbox root.
    pub const fn dir_name(self) -> &'static str {
        match self {
            Self::Uploads => "uploads",
            Self::References => "references",
            Self::Downloads => "downloads",
        }
    }
}

/// Errors produced by sandbox filename, size/count, and physical containment checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxPathError {
    /// Filename contains `/`, `\`, `..`, NUL, control/bidi chars, empty/hidden dotfile, drive
    /// prefix, Windows reserved device name, or filesystem-unsafe characters.
    InvalidFileName,
    /// Target path or intermediate directory escapes `sandbox_root` (e.g., via symlink/junction).
    OutsideSandboxRoot,
    /// Upload batch exceeds [`MAX_UPLOAD_FILES_PER_CALL`].
    TooManyFiles { max: usize },
    /// Single file exceeds [`MAX_UPLOAD_FILE_BYTES`].
    FileTooLarge { max_bytes: u64 },
    /// Download target has a dangerous executable/script/installer extension.
    DangerousDownloadBlocked,
    /// Underlying filesystem lookup error (e.g., missing sandbox directory or missing upload file).
    Io(String),
}

impl fmt::Display for SandboxPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFileName => f.write_str("invalid single-segment sandbox filename"),
            Self::OutsideSandboxRoot => {
                f.write_str("path resolves outside the sandbox root or traverses a symlink")
            }
            Self::TooManyFiles { max } => {
                write!(f, "too many files in a single upload call (max {max})")
            }
            Self::FileTooLarge { max_bytes } => {
                write!(f, "file exceeds maximum allowed size ({max_bytes} bytes)")
            }
            Self::DangerousDownloadBlocked => {
                f.write_str("dangerous executable or installer download blocked")
            }
            Self::Io(msg) => write!(f, "sandbox I/O error: {msg}"),
        }
    }
}

impl std::error::Error for SandboxPathError {}

/// Validates that `count` does not exceed [`MAX_UPLOAD_FILES_PER_CALL`].
pub const fn validate_upload_batch_count(count: usize) -> Result<(), SandboxPathError> {
    if count > MAX_UPLOAD_FILES_PER_CALL {
        return Err(SandboxPathError::TooManyFiles {
            max: MAX_UPLOAD_FILES_PER_CALL,
        });
    }
    Ok(())
}

/// Validates that `size_bytes` does not exceed [`MAX_UPLOAD_FILE_BYTES`].
pub const fn validate_upload_file_size(size_bytes: u64) -> Result<(), SandboxPathError> {
    if size_bytes > MAX_UPLOAD_FILE_BYTES {
        return Err(SandboxPathError::FileTooLarge {
            max_bytes: MAX_UPLOAD_FILE_BYTES,
        });
    }
    Ok(())
}

/// Validates that `total_bytes` across an in-memory upload call does not exceed
/// [`MAX_UPLOAD_TOTAL_BYTES`].
pub const fn validate_upload_total_size(total_bytes: u64) -> Result<(), SandboxPathError> {
    if total_bytes > MAX_UPLOAD_TOTAL_BYTES {
        return Err(SandboxPathError::FileTooLarge {
            max_bytes: MAX_UPLOAD_TOTAL_BYTES,
        });
    }
    Ok(())
}

/// Validates that `size_bytes` for a disk-streamed browser upload file does not exceed
/// [`MAX_BROWSER_DISK_UPLOAD_FILE_BYTES`] (2 GiB).
pub const fn validate_browser_disk_upload_file_size(
    size_bytes: u64,
) -> Result<(), SandboxPathError> {
    if size_bytes > MAX_BROWSER_DISK_UPLOAD_FILE_BYTES {
        return Err(SandboxPathError::FileTooLarge {
            max_bytes: MAX_BROWSER_DISK_UPLOAD_FILE_BYTES,
        });
    }
    Ok(())
}

/// Validates that `total_bytes` across a disk-streamed browser upload call does not exceed
/// [`MAX_BROWSER_DISK_UPLOAD_TOTAL_BYTES`] (4 GiB).
pub const fn validate_browser_disk_upload_total_size(
    total_bytes: u64,
) -> Result<(), SandboxPathError> {
    if total_bytes > MAX_BROWSER_DISK_UPLOAD_TOTAL_BYTES {
        return Err(SandboxPathError::FileTooLarge {
            max_bytes: MAX_BROWSER_DISK_UPLOAD_TOTAL_BYTES,
        });
    }
    Ok(())
}

/// Strictly validates a single-segment filename for sandbox operations.
///
/// Rejects:
/// - Empty strings, leading/trailing spaces, trailing dots, or names > 255 bytes
/// - Hidden dotfiles (`.` / `..` / any leading `.`) and any embedded `..`
/// - Path separators (`/`, `\`), drive/ADS colons (`:`), and Windows reserved punctuation (`< > " | ? *`)
/// - NUL (`\0`), Unicode/ASCII control characters, bidi formatting controls, and zero-width characters
/// - Windows reserved DOS device names (`CON`, `PRN`, `AUX`, `NUL`, `COM0`–`COM9`/`COM¹`–`COM³`,
///   `LPT0`–`LPT9`/`LPT¹`–`LPT³`, with or without extensions)
/// - Windows shell namespace CLSID suffixes (`.{GUID}`)
pub fn validate_single_segment_filename(name: &str) -> Result<String, SandboxPathError> {
    if name.is_empty()
        || name.len() > MAX_SANDBOX_FILENAME_BYTES
        || name.starts_with(' ')
        || name.ends_with(' ')
        || name.starts_with('.')
        || name.ends_with('.')
        || name.contains("..")
    {
        return Err(SandboxPathError::InvalidFileName);
    }

    for c in name.chars() {
        if c == '\0'
            || c.is_control()
            || is_bidi_control(c)
            || matches!(c, '\u{200B}'..='\u{200D}' | '\u{2060}')
            || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        {
            return Err(SandboxPathError::InvalidFileName);
        }
    }

    let stem = name.split('.').next().unwrap_or(name);
    if is_windows_device_name(stem) || is_clsid_folder_name(name) {
        return Err(SandboxPathError::InvalidFileName);
    }

    Ok(name.to_owned())
}

/// Resolves and physically verifies `sandbox_root/<role>/<single_filename>` without following any
/// symlinks, junctions, or disallowed reparse points.
///
/// - For [`SandboxRole::Uploads`] and [`SandboxRole::References`], the leaf must already exist as
///   a regular file strictly inside the role directory.
/// - For [`SandboxRole::Downloads`], dangerous executable/installer extensions are rejected with
///   [`SandboxPathError::DangerousDownloadBlocked`], and the leaf may either be an existing regular
///   file or a not-yet-created target path (never a symlink or directory).
pub fn resolve_sandbox_file(
    sandbox_root: &Path,
    role: SandboxRole,
    single_filename: &str,
) -> Result<VerifiedLocalPath, SandboxPathError> {
    let clean_name = validate_single_segment_filename(single_filename)?;

    if role == SandboxRole::Downloads && is_dangerous_download_extension(&clean_name) {
        return Err(SandboxPathError::DangerousDownloadBlocked);
    }

    let root_str = sandbox_root
        .to_str()
        .ok_or(SandboxPathError::OutsideSandboxRoot)?;

    let verified_root = match verify_local_path(root_str) {
        Ok(v) if v.is_dir => v,
        Ok(_) => return Err(SandboxPathError::OutsideSandboxRoot),
        Err(LocalPathError::NotFound) => {
            return Err(SandboxPathError::Io(format!(
                "sandbox root does not exist: {root_str}"
            )));
        }
        Err(_) => return Err(SandboxPathError::OutsideSandboxRoot),
    };

    let role_dir = Path::new(&verified_root.path).join(role.dir_name());
    let role_dir_str = role_dir
        .to_str()
        .ok_or(SandboxPathError::OutsideSandboxRoot)?;

    let verified_role_path = verify_within_root(role_dir_str, &verified_root.path, false)
        .ok_or(SandboxPathError::OutsideSandboxRoot)?;

    let verified_role = match verify_local_path(&verified_role_path) {
        Ok(v) if v.is_dir => v,
        Ok(_) => return Err(SandboxPathError::OutsideSandboxRoot),
        Err(LocalPathError::NotFound) => {
            return Err(SandboxPathError::Io(format!(
                "sandbox role directory '{}' does not exist",
                role.dir_name()
            )));
        }
        Err(_) => return Err(SandboxPathError::OutsideSandboxRoot),
    };

    let target_path = Path::new(&verified_role.path).join(&clean_name);
    let target_str = target_path
        .to_str()
        .ok_or(SandboxPathError::OutsideSandboxRoot)?;

    match role {
        SandboxRole::Uploads | SandboxRole::References => {
            if let Some(canonical) = verify_within_root(target_str, &verified_role.path, true) {
                return Ok(VerifiedLocalPath {
                    path: canonical,
                    is_dir: false,
                    is_file: true,
                });
            }
            match verify_local_path(target_str) {
                Err(LocalPathError::NotFound) => Err(SandboxPathError::Io(format!(
                    "sandbox file '{clean_name}' does not exist"
                ))),
                _ => Err(SandboxPathError::OutsideSandboxRoot),
            }
        }
        SandboxRole::Downloads => {
            let canonical = verify_within_root(target_str, &verified_role.path, false)
                .ok_or(SandboxPathError::OutsideSandboxRoot)?;
            match verify_local_path(&canonical) {
                Ok(v) if v.is_file => Ok(v),
                Ok(_) => Err(SandboxPathError::OutsideSandboxRoot),
                Err(LocalPathError::NotFound) => Ok(VerifiedLocalPath {
                    path: canonical,
                    is_dir: false,
                    is_file: false,
                }),
                Err(_) => Err(SandboxPathError::OutsideSandboxRoot),
            }
        }
    }
}
