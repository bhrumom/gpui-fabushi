//! Atomic file writes, SQLite sidecar `0600` permission hardening, and UTF-8 safe slicing helpers.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use opencode_core::enforce_owner_only_0600;
use uuid::Uuid;

/// Atomically writes `bytes` to `path` using a sibling temporary file in the same directory,
/// `File::sync_all()`, optional `0600` owner-only permissions, and `fs::rename()`.
///
/// If any step fails before rename, the temporary file is removed best-effort.
pub fn write_file_atomic(path: &Path, bytes: &[u8], owner_only_0600: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("fabushi");
    let tmp_path = parent.join(format!(".{file_name}.tmp-{}", Uuid::new_v4().simple()));

    let write_res: io::Result<()> = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if owner_only_0600 {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);

        if owner_only_0600 {
            enforce_owner_only_0600(&tmp_path).map_err(|e| io::Error::other(e.to_string()))?;
        }
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

/// Returns the SQLite WAL and SHM sidecar paths (`<db>-wal`, `<db>-shm`) for `db_path`.
pub fn sqlite_sidecar_paths(db_path: &Path) -> [PathBuf; 2] {
    let mut wal = OsString::from(db_path.as_os_str());
    wal.push("-wal");
    let mut shm = OsString::from(db_path.as_os_str());
    shm.push("-shm");
    [PathBuf::from(wal), PathBuf::from(shm)]
}

/// Enforces `0600` owner-only permissions on `db_path` AND any existing `-wal` / `-shm` sidecars.
pub fn harden_sqlite_permissions(db_path: &Path) -> Result<(), String> {
    enforce_owner_only_0600(db_path).map_err(|e| format!("{}: {e}", db_path.display()))?;
    for sidecar in sqlite_sidecar_paths(db_path) {
        if sidecar.exists() {
            enforce_owner_only_0600(&sidecar)
                .map_err(|e| format!("{}: {e}", sidecar.display()))?;
        }
    }
    Ok(())
}

/// Finds the largest byte index `<= max_bytes` that lies on a UTF-8 character boundary of `s`.
///
/// Compatible with Rust 1.85+ (does not rely on `str::floor_char_boundary` stabilized later).
#[inline]
pub fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// Safely truncates `s` to at most `max_bytes` bytes without splitting a multi-byte UTF-8 codepoint.
#[inline]
pub fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    &s[..floor_char_boundary(s, max_bytes)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_file_atomic_writes_and_sets_0600_mode() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("secret.json");
        write_file_atomic(&target, b"{\"ok\":true}", true).expect("atomic write");
        assert_eq!(fs::read_to_string(&target).expect("read"), "{\"ok\":true}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn harden_sqlite_permissions_updates_wal_and_shm_sidecars() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("state.db");
        let [wal, shm] = sqlite_sidecar_paths(&db);
        fs::write(&db, b"db").expect("db");
        fs::write(&wal, b"wal").expect("wal");
        fs::write(&shm, b"shm").expect("shm");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&wal, fs::Permissions::from_mode(0o644)).expect("chmod wal");
            fs::set_permissions(&shm, fs::Permissions::from_mode(0o644)).expect("chmod shm");
        }

        harden_sqlite_permissions(&db).expect("harden");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&db, &wal, &shm] {
                let mode = fs::metadata(p).expect("meta").permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "expected 0600 on {}", p.display());
            }
        }
    }

    #[test]
    fn floor_char_boundary_handles_multibyte_cjk_and_emoji_safely() {
        let s = "法布施🚀Fabushi";
        for cap in 0..=s.len() + 4 {
            let cut = truncate_utf8_bytes(s, cap);
            assert!(cut.len() <= cap);
            assert!(s.starts_with(cut));
        }
    }
}
