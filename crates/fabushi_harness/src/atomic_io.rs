//! Atomic file writes, SQLite sidecar `0600` permission hardening, and UTF-8 safe slicing helpers.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[cfg(not(unix))]
use opencode_core::enforce_owner_only_0600;
use uuid::Uuid;

const MAX_TMP_PREFIX_BYTES: usize = 120;

/// Atomically writes `bytes` to `path` using a sibling temporary file in the same directory,
/// `File::sync_all()`, optional `0600` owner-only permissions on the open FD, `fs::rename()`,
/// and parent-directory `fsync` for crash durability.
///
/// If any step fails before rename, the temporary file is removed best-effort.
pub fn write_file_atomic(path: &Path, bytes: &[u8], owner_only_0600: bool) -> io::Result<()> {
    write_file_atomic_impl(path, bytes, owner_only_0600, || Ok(()))
}

fn write_file_atomic_impl<F>(
    path: &Path,
    bytes: &[u8],
    owner_only_0600: bool,
    before_sync_hook: F,
) -> io::Result<()>
where
    F: FnOnce() -> io::Result<()>,
{
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "atomic write path contains embedded NUL byte",
        ));
    }
    let raw_file_name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("atomic write target `{}` has no file name", path.display()),
        )
    })?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("atomic write target `{}` is a directory", path.display()),
            ));
        }
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let file_name_lossy = raw_file_name.to_string_lossy();
    let trimmed_prefix = truncate_utf8_bytes(&file_name_lossy, MAX_TMP_PREFIX_BYTES);
    let prefix = if trimmed_prefix.is_empty() {
        "fabushi"
    } else {
        trimmed_prefix
    };
    let tmp_path = parent.join(format!(".{prefix}.tmp-{}", Uuid::new_v4().simple()));

    let mut renamed = false;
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
        before_sync_hook()?;
        file.sync_all()?;

        #[cfg(unix)]
        if owner_only_0600 {
            use std::os::unix::fs::PermissionsExt;
            // Apply 0600 via fchmod on the open FD to override umask without a path TOCTOU window.
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        drop(file);

        #[cfg(not(unix))]
        if owner_only_0600 {
            enforce_owner_only_0600(&tmp_path).map_err(|e| io::Error::other(e.to_string()))?;
        }
        rename_atomic_target(&tmp_path, path)?;
        renamed = true;
        sync_parent_dir(parent)?;
        Ok(())
    })();

    if write_res.is_err() && !renamed {
        if let Err(err) = fs::remove_file(&tmp_path) {
            if err.kind() != io::ErrorKind::NotFound {
                tracing::warn!(
                    tmp_path = %tmp_path.display(),
                    error = %err,
                    "failed cleaning temporary atomic write file"
                );
            }
        }
    }
    write_res
}

#[cfg(windows)]
const WINDOWS_ERROR_ACCESS_DENIED: i32 = 5;
#[cfg(windows)]
const WINDOWS_ERROR_SHARING_VIOLATION: i32 = 32;

#[cfg(windows)]
fn is_transient_windows_fs_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
        || matches!(
            err.raw_os_error(),
            Some(WINDOWS_ERROR_ACCESS_DENIED) | Some(WINDOWS_ERROR_SHARING_VIOLATION)
        )
}

#[cfg(not(windows))]
fn rename_atomic_target(tmp_path: &Path, path: &Path) -> io::Result<()> {
    fs::rename(tmp_path, path)
}

#[cfg(windows)]
fn rename_atomic_target(tmp_path: &Path, path: &Path) -> io::Result<()> {
    const MAX_ATTEMPTS: u32 = 16;
    const MAX_BACKOFF_MS: u64 = 15;

    let mut attempt: u32 = 0;
    loop {
        match fs::rename(tmp_path, path) {
            Ok(()) => return Ok(()),
            Err(err) if attempt + 1 < MAX_ATTEMPTS && is_transient_windows_fs_error(&err) => {
                attempt += 1;
                let delay_ms = u64::from(attempt).min(MAX_BACKOFF_MS);
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) -> io::Result<()> {
    match fs::File::open(parent) {
        Ok(dir) => match dir.sync_all() {
            Ok(()) => Ok(()),
            // Virtual/network filesystems (e.g., tmpfs/FUSE variants) may reject fsync on dirs.
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
                ) || err.raw_os_error() == Some(libc::EINVAL)
                    || err.raw_os_error() == Some(libc::EROFS) =>
            {
                Ok(())
            }
            Err(err) => Err(err),
        },
        Err(err) => Err(err),
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) -> io::Result<()> {
    Ok(())
}

/// Returns the SQLite WAL and SHM sidecar paths (`<db>-wal`, `<db>-shm`) for `db_path`.
pub fn sqlite_sidecar_paths(db_path: &Path) -> [PathBuf; 2] {
    let mut wal = OsString::from(db_path.as_os_str());
    wal.push("-wal");
    let mut shm = OsString::from(db_path.as_os_str());
    shm.push("-shm");
    [PathBuf::from(wal), PathBuf::from(shm)]
}

/// Enforces `0600` owner-only permissions on `db_path` AND any existing `-wal` / `-shm` sidecars,
/// refusing symlinks (closed against symlink-chmod attacks) and tolerating benign SQLite sidecar
/// removal races (`NotFound`).
pub fn harden_sqlite_permissions(db_path: &Path) -> Result<(), String> {
    harden_single_non_symlink(db_path)?;
    for sidecar in sqlite_sidecar_paths(db_path) {
        harden_single_non_symlink(&sidecar)?;
    }
    Ok(())
}

fn harden_single_non_symlink(target: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("{}: {err}", target.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!(
            "{}: refusing to chmod symlink during SQLite permission hardening",
            target.display()
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(target)
        {
            Ok(file) => {
                file.set_permissions(fs::Permissions::from_mode(0o600))
                    .map_err(|e| format!("{}: {e}", target.display()))?;
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) if err.raw_os_error() == Some(libc::ELOOP) => Err(format!(
                "{}: refusing to chmod symlink during SQLite permission hardening",
                target.display()
            )),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                // File may currently be mode 0000 while owned by us; re-verify non-symlink before chmod.
                let recheck = match fs::symlink_metadata(target) {
                    Ok(m) => m,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                    Err(e) => return Err(format!("{}: {e}", target.display())),
                };
                if recheck.file_type().is_symlink() {
                    return Err(format!(
                        "{}: refusing to chmod symlink during SQLite permission hardening",
                        target.display()
                    ));
                }
                match fs::set_permissions(target, fs::Permissions::from_mode(0o600)) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(format!("{}: {e}", target.display())),
                }
            }
            Err(err) => Err(format!("{}: {err}", target.display())),
        }
    }

    #[cfg(not(unix))]
    {
        match enforce_owner_only_0600(target) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("{}: {e}", target.display())),
        }
    }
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
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};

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

    #[cfg(not(windows))]
    fn read_target_for_concurrent_test(path: &Path) -> io::Result<String> {
        fs::read_to_string(path)
    }

    #[cfg(windows)]
    fn read_target_for_concurrent_test(path: &Path) -> io::Result<String> {
        const MAX_ATTEMPTS: u32 = 20;

        let mut attempt: u32 = 0;
        loop {
            match fs::read_to_string(path) {
                Ok(contents) => return Ok(contents),
                Err(err)
                    if attempt + 1 < MAX_ATTEMPTS && is_transient_windows_fs_error(&err) =>
                {
                    attempt += 1;
                    if attempt <= 4 {
                        std::thread::yield_now();
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    #[test]
    fn concurrent_atomic_writers_never_expose_partial_or_zero_byte_reads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("state.json");
        let initial = format!("{{\"writer\":99,\"pad\":\"{}\"}}", "X".repeat(8192));
        write_file_atomic(&target, initial.as_bytes(), true).expect("seed");

        let barrier = Arc::new(Barrier::new(8));
        let done = Arc::new(AtomicBool::new(false));
        let mut writers = Vec::new();
        for wid in 0..6 {
            let p = target.clone();
            let b = Arc::clone(&barrier);
            writers.push(std::thread::spawn(move || {
                b.wait();
                let ch = char::from(b'A' + wid as u8);
                let pad = ch.to_string().repeat(8192);
                for iter in 0..25 {
                    let payload = format!("{{\"writer\":{wid},\"iter\":{iter},\"pad\":\"{pad}\"}}");
                    write_file_atomic(&p, payload.as_bytes(), true).expect("atomic write");
                }
            }));
        }

        let mut readers = Vec::new();
        for _ in 0..2 {
            let p = target.clone();
            let b = Arc::clone(&barrier);
            let done_r = Arc::clone(&done);
            readers.push(std::thread::spawn(move || {
                b.wait();
                let mut observed = 0usize;
                while !done_r.load(Ordering::Acquire) || observed < 20 {
                    let raw =
                        read_target_for_concurrent_test(&p).expect("reader must always find target");
                    assert!(!raw.is_empty(), "reader observed 0-byte torn file");
                    let parsed: serde_json::Value =
                        serde_json::from_str(&raw).expect("reader observed partial/corrupt JSON");
                    assert_eq!(parsed["pad"].as_str().map(str::len), Some(8192));
                    observed += 1;
                }
            }));
        }

        for w in writers {
            w.join().expect("writer join");
        }
        done.store(true, Ordering::Release);
        for r in readers {
            r.join().expect("reader join");
        }

        // Verify zero leftover temporary files.
        let leftover: Vec<_> = fs::read_dir(dir.path())
            .expect("readdir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftover.is_empty(), "leftover tmp files: {leftover:?}");
    }

    #[test]
    fn mid_write_fault_preserves_existing_target_and_cleans_temp_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("config.json");
        write_file_atomic(&target, b"{\"version\":1}", true).expect("seed");

        let err = write_file_atomic_impl(&target, b"{\"version\":2}", true, || {
            Err(io::Error::new(io::ErrorKind::Interrupted, "injected disk IO jitter"))
        })
        .expect_err("injected failure must propagate");
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert_eq!(
            fs::read_to_string(&target).expect("read original"),
            "{\"version\":1}"
        );

        let leftover: Vec<_> = fs::read_dir(dir.path())
            .expect("readdir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftover.is_empty(), "temp file leaked after write failure");
    }

    #[test]
    fn write_file_atomic_handles_long_multibyte_filenames_and_rejects_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        // 75 x 3-byte CJK chars = 225 bytes (< 255 NAME_MAX, but +38 byte tmp suffix would exceed 255!).
        let long_name = format!("{}.json", "法".repeat(73));
        assert!(long_name.len() > 220 && long_name.len() < 250);
        let long_target = dir.path().join(&long_name);
        write_file_atomic(&long_target, b"ok", true).expect("long UTF-8 filename must succeed");
        assert_eq!(fs::read_to_string(&long_target).expect("read"), "ok");

        // Writing over an existing directory must fail loudly before creating temp files.
        let sub = dir.path().join("subdir");
        fs::create_dir_all(&sub).expect("mkdir");
        let err = write_file_atomic(&sub, b"bad", false).expect_err("directory target must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn harden_sqlite_permissions_blocks_symlink_sidecar_and_tolerates_vanishing_wal() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("state.db");
        let [wal, _shm] = sqlite_sidecar_paths(&db);
        fs::write(&db, b"db").expect("db");

        let external = dir.path().join("external.txt");
        fs::write(&external, b"do-not-chmod").expect("external");
        fs::set_permissions(&external, fs::Permissions::from_mode(0o644)).expect("chmod 644");
        symlink(&external, &wal).expect("symlink wal");

        let err = harden_sqlite_permissions(&db).expect_err("symlink sidecar must be rejected");
        assert!(err.contains("symlink"), "unexpected error: {err}");
        let ext_mode = fs::metadata(&external).expect("meta").permissions().mode() & 0o777;
        assert_eq!(ext_mode, 0o644, "symlink target permissions must not be modified");

        // Remove symlink and verify benign missing sidecars + :memory: succeed cleanly.
        fs::remove_file(&wal).expect("unlink symlink");
        harden_sqlite_permissions(&db).expect("missing sidecars ok");
        harden_sqlite_permissions(Path::new(":memory:")).expect(":memory: ok");
    }

    #[cfg(windows)]
    #[test]
    fn windows_transient_fs_error_classifier_matches_access_denied_and_sharing_violation() {
        assert!(is_transient_windows_fs_error(&io::Error::new(
            io::ErrorKind::PermissionDenied,
            "access denied"
        )));
        assert!(is_transient_windows_fs_error(
            &io::Error::from_raw_os_error(WINDOWS_ERROR_ACCESS_DENIED)
        ));
        assert!(is_transient_windows_fs_error(
            &io::Error::from_raw_os_error(WINDOWS_ERROR_SHARING_VIOLATION)
        ));
        assert!(!is_transient_windows_fs_error(&io::Error::new(
            io::ErrorKind::NotFound,
            "missing"
        )));
        assert!(!is_transient_windows_fs_error(&io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid"
        )));
    }
}
