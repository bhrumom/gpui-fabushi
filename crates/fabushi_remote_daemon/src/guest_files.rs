//! Strictly confined, bounded file upload/download and path-traversal protection
//! for `fabushi-guestd`.
//!
//! Security invariants:
//! - Rejects absolute paths, `..` parent traversal, backslashes, NUL bytes, and drive prefixes.
//! - Rejects any symlink along intermediate directory components or target files.
//! - Canonicalizes root and parent directory before every read or write.
//! - Uses strictly bounded reads (`Read::take`) so oversized files can never cause OOM.

use crate::auth::constant_time_eq_secret;
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

/// Hard maximum size for a single guest file upload or download (16 MiB).
pub const MAX_GUEST_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum relative path length in bytes.
const MAX_REL_PATH_BYTES: usize = 1024;

/// Validates a relative path component-by-component, returning a clean normalized `PathBuf`
/// with zero `..`, root, prefix, backslash, or NUL bytes.
pub fn sanitize_relative_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("relative path must not be empty".to_string());
    }
    if trimmed.len() > MAX_REL_PATH_BYTES {
        return Err(format!(
            "relative path exceeds maximum length of {MAX_REL_PATH_BYTES} bytes"
        ));
    }
    if trimmed.contains('\0') {
        return Err("path contains forbidden NUL byte".to_string());
    }
    if trimmed.contains('\\') {
        return Err("path contains forbidden backslash separator".to_string());
    }
    if trimmed.starts_with('/') || trimmed.starts_with('~') {
        return Err(format!("absolute or home-relative path '{trimmed}' is forbidden"));
    }
    // Reject Windows drive-letter prefixes like `C:foo` even on Unix hosts.
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(format!("drive-prefixed path '{trimmed}' is forbidden"));
    }

    let mut clean = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(part) => {
                let s = part.to_string_lossy();
                if s.is_empty() || s == "." || s == ".." {
                    return Err(format!("forbidden path component '{s}'"));
                }
                clean.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("path traversal rejected for '{trimmed}'"));
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err("relative path resolved to empty path".to_string());
    }
    Ok(clean)
}

/// Ensures `root` exists as a real directory (not a symlink) and returns its canonical path.
pub fn ensure_canonical_root(root: &Path) -> Result<PathBuf, String> {
    if !root.exists() {
        std::fs::create_dir_all(root).map_err(|err| {
            format!(
                "failed to create guest workspace root '{}': {err}",
                root.display()
            )
        })?;
    }
    let meta = std::fs::symlink_metadata(root).map_err(|err| {
        format!(
            "failed to stat guest workspace root '{}': {err}",
            root.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "guest workspace root '{}' must be a real directory (not a symlink)",
            root.display()
        ));
    }
    std::fs::canonicalize(root).map_err(|err| {
        format!(
            "failed to canonicalize guest workspace root '{}': {err}",
            root.display()
        )
    })
}

/// Verifies that no existing path component from `canonical_root` down to `rel_path` is a symlink.
pub fn reject_symlinks_along_path(canonical_root: &Path, rel_path: &Path) -> Result<(), String> {
    let mut current = canonical_root.to_path_buf();
    for comp in rel_path.components() {
        let Component::Normal(part) = comp else {
            return Err("non-normal component in sanitized relative path".to_string());
        };
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "symlink traversal blocked at '{}'",
                        current.display()
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // Remaining segments do not exist yet.
                break;
            }
            Err(err) => {
                return Err(format!(
                    "failed to inspect path component '{}': {err}",
                    current.display()
                ));
            }
        }
    }
    Ok(())
}

/// Metadata returned on bounded file upload/download operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestFileResult {
    pub relative_path: String,
    pub size_bytes: usize,
    pub sha256_hex: String,
}

/// Writes `bytes` strictly inside `root/<raw_rel_path>` with symlink checks, canonical parent
/// verification, bounded size enforcement, and optional expected SHA-256 verification.
pub fn write_confined_file(
    root: &Path,
    raw_rel_path: &str,
    bytes: &[u8],
    expected_sha256: Option<&str>,
) -> Result<GuestFileResult, String> {
    if bytes.len() > MAX_GUEST_FILE_BYTES {
        return Err(format!(
            "file upload size {} bytes exceeds maximum {MAX_GUEST_FILE_BYTES} bytes",
            bytes.len()
        ));
    }

    let actual_hex = hex::encode(Sha256::digest(bytes));
    if let Some(expected) = expected_sha256.map(str::trim).filter(|s| !s.is_empty()) {
        let expected_lower = expected.to_ascii_lowercase();
        if !constant_time_eq_secret(actual_hex.as_bytes(), expected_lower.as_bytes()) {
            return Err(format!(
                "SHA-256 mismatch for '{raw_rel_path}': expected {expected_lower}, got {actual_hex}"
            ));
        }
    }

    let canonical_root = ensure_canonical_root(root)?;
    let rel = sanitize_relative_path(raw_rel_path)?;
    reject_symlinks_along_path(&canonical_root, &rel)?;

    let target = canonical_root.join(&rel);
    let parent = target
        .parent()
        .ok_or_else(|| "target path missing parent directory".to_string())?;
    if !parent.exists() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create parent directories: {err}"))?;
    }
    reject_symlinks_along_path(&canonical_root, &rel)?;

    let canonical_parent = std::fs::canonicalize(parent)
        .map_err(|err| format!("failed to canonicalize parent directory: {err}"))?;
    if !canonical_parent.starts_with(&canonical_root) {
        return Err(format!(
            "canonical destination '{}' escapes workspace root '{}'",
            canonical_parent.display(),
            canonical_root.display()
        ));
    }

    if let Ok(meta) = std::fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() || meta.is_dir() {
            return Err(format!(
                "refusing to overwrite symlink or directory at '{}'",
                rel.display()
            ));
        }
    }

    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&target)
        .map_err(|err| format!("failed to open '{}' for write: {err}", rel.display()))?;
    file.write_all(bytes)
        .map_err(|err| format!("failed to write '{}': {err}", rel.display()))?;
    file.sync_data()
        .map_err(|err| format!("failed to sync '{}': {err}", rel.display()))?;

    Ok(GuestFileResult {
        relative_path: rel.to_string_lossy().replace('\\', "/"),
        size_bytes: bytes.len(),
        sha256_hex: actual_hex,
    })
}

/// Reads a bounded file strictly from inside `root/<raw_rel_path>`, rejecting path traversal,
/// symlinks, directories, and files larger than `MAX_GUEST_FILE_BYTES`.
pub fn read_confined_file(root: &Path, raw_rel_path: &str) -> Result<(Vec<u8>, GuestFileResult), String> {
    let canonical_root = ensure_canonical_root(root)?;
    let rel = sanitize_relative_path(raw_rel_path)?;
    reject_symlinks_along_path(&canonical_root, &rel)?;

    let target = canonical_root.join(&rel);
    let meta = std::fs::symlink_metadata(&target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            format!("not_found: file '{}' does not exist", rel.display())
        } else {
            format!("failed to stat '{}': {err}", rel.display())
        }
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "refusing to read non-regular file or symlink '{}'",
            rel.display()
        ));
    }

    let canonical_target = std::fs::canonicalize(&target)
        .map_err(|err| format!("failed to canonicalize '{}': {err}", rel.display()))?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err(format!(
            "canonical file '{}' escapes workspace root",
            rel.display()
        ));
    }

    let file = std::fs::File::open(&canonical_target)
        .map_err(|err| format!("failed to open '{}': {err}", rel.display()))?;
    let mut limited = file.take((MAX_GUEST_FILE_BYTES as u64) + 1);
    let mut buf = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
    let mut chunk = [0u8; 8192];
    loop {
        let n = limited
            .read(&mut chunk)
            .map_err(|err| format!("failed reading '{}': {err}", rel.display()))?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > MAX_GUEST_FILE_BYTES {
            return Err(format!(
                "file '{}' exceeds maximum download size of {MAX_GUEST_FILE_BYTES} bytes",
                rel.display()
            ));
        }
    }

    let sha256_hex = hex::encode(Sha256::digest(&buf));
    let info = GuestFileResult {
        relative_path: rel.to_string_lossy().replace('\\', "/"),
        size_bytes: buf.len(),
        sha256_hex,
    };
    Ok((buf, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_relative_path_rejects_traversal_and_absolute_paths() {
        for bad in [
            "",
            "   ",
            "/etc/passwd",
            "../secret.txt",
            "a/../../secret.txt",
            "a\\b\\c",
            "C:Windows/System32",
            "~/.ssh/id_rsa",
            "foo\0bar",
        ] {
            assert!(
                sanitize_relative_path(bad).is_err(),
                "path '{bad}' must be rejected"
            );
        }
        assert_eq!(
            sanitize_relative_path("subdir/hello.txt").unwrap(),
            PathBuf::from("subdir/hello.txt")
        );
    }

    #[test]
    fn confined_upload_download_roundtrip_and_sha_mismatch() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let payload = b"fabushi-guest-file-payload";
        let sha = hex::encode(Sha256::digest(payload));

        let err = write_confined_file(tmp.path(), "docs/a.txt", payload, Some("0000"))
            .expect_err("wrong sha must fail");
        assert!(err.contains("SHA-256 mismatch"));

        let res = write_confined_file(tmp.path(), "docs/a.txt", payload, Some(&sha))
            .expect("upload ok");
        assert_eq!(res.relative_path, "docs/a.txt");
        assert_eq!(res.size_bytes, payload.len());
        assert_eq!(res.sha256_hex, sha);

        let (read_bytes, info) = read_confined_file(tmp.path(), "docs/a.txt").expect("download");
        assert_eq!(read_bytes, payload);
        assert_eq!(info.sha256_hex, sha);
    }

    #[cfg(unix)]
    #[test]
    fn confined_file_ops_block_symlink_escape() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let outside = tempfile::TempDir::new().expect("outside");
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, b"top-secret").unwrap();

        let link = tmp.path().join("escape_link");
        symlink(outside.path(), &link).unwrap();

        let err = read_confined_file(tmp.path(), "escape_link/secret.txt")
            .expect_err("symlink read must fail");
        assert!(err.contains("symlink"));

        let err_w = write_confined_file(tmp.path(), "escape_link/pwn.txt", b"x", None)
            .expect_err("symlink write must fail");
        assert!(err_w.contains("symlink"));
    }
}
