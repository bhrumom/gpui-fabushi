//! Zero-dependency Linux Landlock ABI 3+ filesystem write guard, memory-backed `tmpfs`/`ramfs`
//! verification, and child-subreaper `/proc` descendant helpers.
//!
//! Eliminates the "missing `bwrap`" degradation gap on modern Linux hosts (kernel >= 5.19 / ABI 3+):
//! - Probes real kernel Landlock ABI via `SYS_landlock_create_ruleset` (444) with
//!   `LANDLOCK_CREATE_RULESET_VERSION`.
//! - Applies strict write-only confinement inside forked child processes (`pre_exec`) via
//!   `PR_SET_NO_NEW_PRIVS`, `SYS_landlock_create_ruleset` (444), `SYS_landlock_add_rule` (445)
//!   with `O_PATH | O_NOFOLLOW`, and `SYS_landlock_restrict_self` (446) — restricting all writes,
//!   creations, unlinks, renames, and truncations strictly to explicit writable directories,
//!   `/dev/null`, and `/dev/shm`!
//! - Verifies `tmpfs` (`0x01021994`) / `ramfs` (`0x858458f6`) via `statfs` before materializing
//!   ephemeral runtime secrets so secrets never touch persistent disk.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Minimum required Linux Landlock ABI version (ABI 3 adds `LANDLOCK_ACCESS_FS_TRUNCATE`).
pub const MIN_LANDLOCK_ABI_VERSION: u32 = 3;
/// Linux `TMPFS_MAGIC` (`statfs.f_type`).
pub const LINUX_TMPFS_MAGIC: u64 = 0x0102_1994;
/// Linux `RAMFS_MAGIC` (`statfs.f_type`).
pub const LINUX_RAMFS_MAGIC: u64 = 0x8584_58f6;

#[cfg(target_os = "linux")]
const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
#[cfg(target_os = "linux")]
const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
#[cfg(target_os = "linux")]
const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;
#[cfg(target_os = "linux")]
const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1;
#[cfg(target_os = "linux")]
const LANDLOCK_RULE_PATH_BENEATH: u32 = 1;

/// All ABI-3 directory & file mutation/write rights (read/exec remain allowed).
#[cfg(target_os = "linux")]
const LANDLOCK_ABI3_WRITE_MASK: u64 = (1 << 1)
    | (1 << 4)
    | (1 << 5)
    | (1 << 6)
    | (1 << 7)
    | (1 << 8)
    | (1 << 9)
    | (1 << 10)
    | (1 << 11)
    | (1 << 12)
    | (1 << 13)
    | (1 << 14);

/// File-only write rights valid for non-directory device files such as `/dev/null`.
#[cfg(target_os = "linux")]
const LANDLOCK_FILE_WRITE_MASK: u64 = (1 << 1) | (1 << 14);

#[cfg(target_os = "linux")]
#[repr(C)]
struct LandlockRulesetAttr {
    handled_access_fs: u64,
}

#[cfg(target_os = "linux")]
#[repr(C, packed)]
struct LandlockPathBeneathAttr {
    allowed_access: u64,
    parent_fd: libc::c_int,
}

/// Probe result describing host Linux Landlock ABI 3+ readiness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandlockProbeStatus {
    pub supported: bool,
    pub abi_version: Option<u32>,
    pub detail: String,
}

/// Result of verifying whether a path resides on memory-backed `tmpfs` or `ramfs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFsStatus {
    pub path: PathBuf,
    pub is_memory_backed: bool,
    pub fs_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_magic_hex: Option<String>,
}

/// Errors produced when enforcing Linux Landlock write isolation.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LandlockError {
    #[error("landlock_unavailable: {reason}")]
    Unavailable { reason: String },
    #[error("landlock_syscall_failed ({step}): errno {errno}")]
    SyscallFailed { step: &'static str, errno: i32 },
    #[error("landlock_invalid_path: `{path}` cannot be opened safely with O_PATH|O_NOFOLLOW")]
    InvalidPath { path: String },
}

/// Probes the running Linux kernel for Landlock ABI version (>= 3 required for `TRUNCATE`).
pub fn probe_landlock_abi() -> LandlockProbeStatus {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)` is a pure
        // read-only kernel ABI query that never dereferences NULL and mutates no process state.
        let rc = unsafe {
            libc::syscall(
                SYS_LANDLOCK_CREATE_RULESET,
                std::ptr::null::<libc::c_void>(),
                0usize,
                LANDLOCK_CREATE_RULESET_VERSION,
            )
        };
        if rc >= 0 {
            let abi = rc as u32;
            let supported = abi >= MIN_LANDLOCK_ABI_VERSION;
            let detail = if supported {
                format!("Linux Landlock ABI v{abi} active (supports WRITE + REFER + TRUNCATE)")
            } else {
                format!(
                    "Linux Landlock ABI v{abi} is below minimum required ABI v{MIN_LANDLOCK_ABI_VERSION} (fail-closed)"
                )
            };
            return LandlockProbeStatus {
                supported,
                abi_version: Some(abi),
                detail,
            };
        }
        let errno = std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(-1);
        LandlockProbeStatus {
            supported: false,
            abi_version: None,
            detail: format!("Linux Landlock unavailable on this kernel (errno={errno})"),
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        LandlockProbeStatus {
            supported: false,
            abi_version: None,
            detail: format!(
                "Landlock is Linux-only (current host OS is `{}`)",
                std::env::consts::OS
            ),
        }
    }
}

/// Restricts the CURRENT Linux process (intended for `Command::pre_exec` right before `execve`)
/// so filesystem writes/creates/unlinks/renames/truncates are permitted ONLY beneath
/// `writable_dirs`, `/dev/shm` (if present), and `/dev/null`.
///
/// Fails closed on non-Linux hosts or kernels lacking Landlock ABI >= 3.
pub fn enforce_landlock_write_guard_current_process(
    writable_dirs: &[PathBuf],
) -> Result<(), LandlockError> {
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let probe = probe_landlock_abi();
        if !probe.supported {
            return Err(LandlockError::Unavailable {
                reason: probe.detail,
            });
        }

        let attr = LandlockRulesetAttr {
            handled_access_fs: LANDLOCK_ABI3_WRITE_MASK,
        };
        // SAFETY: `attr` is a valid `#[repr(C)]` LandlockRulesetAttr struct matching kernel ABI.
        let ruleset_fd = unsafe {
            libc::syscall(
                SYS_LANDLOCK_CREATE_RULESET,
                &attr as *const LandlockRulesetAttr,
                std::mem::size_of::<LandlockRulesetAttr>(),
                0u32,
            )
        };
        if ruleset_fd < 0 {
            return Err(LandlockError::SyscallFailed {
                step: "landlock_create_ruleset",
                errno: std::io::Error::last_os_error().raw_os_error().unwrap_or(-1),
            });
        }
        let ruleset_fd = ruleset_fd as libc::c_int;

        let add_path_rule = |path: &Path, is_dir: bool, mask: u64| -> Result<(), LandlockError> {
            let cstr = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
                LandlockError::InvalidPath {
                    path: path.display().to_string(),
                }
            })?;
            let mut flags = libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW;
            if is_dir {
                flags |= libc::O_DIRECTORY;
            }
            // SAFETY: `cstr` is NUL-terminated; `O_PATH | O_NOFOLLOW` never follows symlinks.
            let fd = unsafe { libc::open(cstr.as_ptr(), flags) };
            if fd < 0 {
                return Err(LandlockError::InvalidPath {
                    path: path.display().to_string(),
                });
            }
            let rule = LandlockPathBeneathAttr {
                allowed_access: mask,
                parent_fd: fd,
            };
            // SAFETY: `rule` is a valid packed `LandlockPathBeneathAttr` referencing live `fd`.
            let rc = unsafe {
                libc::syscall(
                    SYS_LANDLOCK_ADD_RULE,
                    ruleset_fd,
                    LANDLOCK_RULE_PATH_BENEATH,
                    &rule as *const LandlockPathBeneathAttr,
                    0u32,
                )
            };
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
            // SAFETY: `fd` was opened immediately above and is closed unconditionally.
            unsafe {
                libc::close(fd);
            }
            if rc < 0 {
                return Err(LandlockError::SyscallFailed {
                    step: "landlock_add_rule",
                    errno: err,
                });
            }
            Ok(())
        };

        let mut result = Ok(());
        for dir in writable_dirs {
            let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
            if let Err(e) = add_path_rule(&canonical, true, LANDLOCK_ABI3_WRITE_MASK) {
                result = Err(e);
                break;
            }
        }
        if result.is_ok() {
            let dev_null = Path::new("/dev/null");
            if dev_null.exists() {
                result = add_path_rule(dev_null, false, LANDLOCK_FILE_WRITE_MASK);
            }
        }
        if result.is_ok() {
            let dev_shm = Path::new("/dev/shm");
            if dev_shm.is_dir() {
                let _ = add_path_rule(dev_shm, true, LANDLOCK_ABI3_WRITE_MASK);
            }
        }

        if result.is_ok() {
            // SAFETY: `PR_SET_NO_NEW_PRIVS` (38) is required before `landlock_restrict_self`.
            let pr = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
            if pr != 0 {
                result = Err(LandlockError::SyscallFailed {
                    step: "prctl(PR_SET_NO_NEW_PRIVS)",
                    errno: std::io::Error::last_os_error().raw_os_error().unwrap_or(-1),
                });
            }
        }

        if result.is_ok() {
            // SAFETY: `ruleset_fd` is valid and `NO_NEW_PRIVS` is enabled on this thread/process.
            let rc = unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset_fd, 0u32) };
            if rc != 0 {
                result = Err(LandlockError::SyscallFailed {
                    step: "landlock_restrict_self",
                    errno: std::io::Error::last_os_error().raw_os_error().unwrap_or(-1),
                });
            }
        }

        // SAFETY: always close `ruleset_fd` after restriction or failure.
        unsafe {
            libc::close(ruleset_fd);
        }
        result
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = writable_dirs;
        Err(LandlockError::Unavailable {
            reason: format!(
                "Landlock write guard requires Linux (host OS `{}`)",
                std::env::consts::OS
            ),
        })
    }
}

/// Pre-canonicalized NUL-terminated Landlock rule prepared BEFORE `fork()` so `pre_exec`
/// performs zero heap allocations and remains strictly async-signal-safe.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone)]
pub struct PreparedLandlockRule {
    path_cstr: std::ffi::CString,
    is_dir: bool,
    access_mask: u64,
}

/// Prepares canonicalized Landlock rules prior to `Command::spawn` for `pre_exec` enforcement.
#[cfg(target_os = "linux")]
pub fn prepare_landlock_rules(writable_dirs: &[PathBuf]) -> Vec<PreparedLandlockRule> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let mut rules = Vec::with_capacity(writable_dirs.len() + 2);
    for dir in writable_dirs {
        let canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        if let Ok(cstr) = CString::new(canon.as_os_str().as_bytes()) {
            rules.push(PreparedLandlockRule {
                path_cstr: cstr,
                is_dir: true,
                access_mask: LANDLOCK_ABI3_WRITE_MASK,
            });
        }
    }
    if Path::new("/dev/null").exists() {
        if let Ok(cstr) = CString::new("/dev/null") {
            rules.push(PreparedLandlockRule {
                path_cstr: cstr,
                is_dir: false,
                access_mask: LANDLOCK_FILE_WRITE_MASK,
            });
        }
    }
    if Path::new("/dev/shm").is_dir() {
        if let Ok(cstr) = CString::new("/dev/shm") {
            rules.push(PreparedLandlockRule {
                path_cstr: cstr,
                is_dir: true,
                access_mask: LANDLOCK_ABI3_WRITE_MASK,
            });
        }
    }
    rules
}

/// Async-signal-safe Landlock ABI 3+ applicator intended exclusively for `Command::pre_exec`.
/// Performs zero heap allocations and fails closed with `std::io::Error` if restriction fails.
#[cfg(target_os = "linux")]
pub fn apply_prepared_landlock_in_child(rules: &[PreparedLandlockRule]) -> std::io::Result<()> {
    let attr = LandlockRulesetAttr {
        handled_access_fs: LANDLOCK_ABI3_WRITE_MASK,
    };
    // SAFETY: `attr` matches kernel `landlock_ruleset_attr` layout; raw syscall is async-signal-safe.
    let ruleset_fd = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            &attr as *const LandlockRulesetAttr,
            std::mem::size_of::<LandlockRulesetAttr>(),
            0u32,
        )
    };
    if ruleset_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let ruleset_fd = ruleset_fd as libc::c_int;

    let mut err: Option<std::io::Error> = None;
    for r in rules {
        let mut flags = libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW;
        if r.is_dir {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: `r.path_cstr` is a pre-allocated NUL-terminated path; `open` is async-signal-safe.
        let fd = unsafe { libc::open(r.path_cstr.as_ptr(), flags) };
        if fd < 0 {
            err = Some(std::io::Error::last_os_error());
            break;
        }
        let rule = LandlockPathBeneathAttr {
            allowed_access: r.access_mask,
            parent_fd: fd,
        };
        // SAFETY: packed `LandlockPathBeneathAttr` referencing valid `fd`; syscall is async-signal-safe.
        let rc = unsafe {
            libc::syscall(
                SYS_LANDLOCK_ADD_RULE,
                ruleset_fd,
                LANDLOCK_RULE_PATH_BENEATH,
                &rule as *const LandlockPathBeneathAttr,
                0u32,
            )
        };
        let add_err = if rc < 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        // SAFETY: `fd` opened above.
        unsafe {
            libc::close(fd);
        }
        if let Some(e) = add_err {
            err = Some(e);
            break;
        }
    }

    if err.is_none() {
        // SAFETY: `PR_SET_NO_NEW_PRIVS` required before `landlock_restrict_self`.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            err = Some(std::io::Error::last_os_error());
        }
    }
    if err.is_none() {
        // SAFETY: `ruleset_fd` is valid and `NO_NEW_PRIVS` is set.
        if unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset_fd, 0u32) } != 0 {
            err = Some(std::io::Error::last_os_error());
        }
    }
    // SAFETY: always close ruleset fd.
    unsafe {
        libc::close(ruleset_fd);
    }
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Verifies whether `path` resides on a memory-backed `tmpfs` or `ramfs` filesystem so ephemeral
/// runtime credentials never touch persistent disk.
pub fn verify_tmpfs_or_ramfs(path: &Path) -> MemoryFsStatus {
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let Ok(cstr) = CString::new(path.as_os_str().as_bytes()) else {
            return MemoryFsStatus {
                path: path.to_path_buf(),
                is_memory_backed: false,
                fs_kind: "invalid_path".to_string(),
                fs_magic_hex: None,
            };
        };
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: `cstr` is NUL-terminated and `st` is a valid zeroed `libc::statfs`.
        let rc = unsafe { libc::statfs(cstr.as_ptr(), &mut st as *mut libc::statfs) };
        if rc != 0 {
            return MemoryFsStatus {
                path: path.to_path_buf(),
                is_memory_backed: false,
                fs_kind: "statfs_failed".to_string(),
                fs_magic_hex: None,
            };
        }
        let magic = st.f_type as u64;
        let (is_mem, kind) = if magic == LINUX_TMPFS_MAGIC {
            (true, "tmpfs")
        } else if magic == LINUX_RAMFS_MAGIC {
            (true, "ramfs")
        } else {
            (false, "persistent_or_other")
        };
        MemoryFsStatus {
            path: path.to_path_buf(),
            is_memory_backed: is_mem,
            fs_kind: kind.to_string(),
            fs_magic_hex: Some(format!("0x{magic:08x}")),
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        MemoryFsStatus {
            path: path.to_path_buf(),
            is_memory_backed: false,
            fs_kind: format!("unsupported_on_{}", std::env::consts::OS),
            fs_magic_hex: None,
        }
    }
}

/// Parses whitespace-separated child PIDs from Linux `/proc/<pid>/task/<tid>/children`.
pub fn parse_proc_children_pids(content: &str) -> Vec<u32> {
    content
        .split_whitespace()
        .filter_map(|tok| tok.parse::<u32>().ok())
        .filter(|&pid| pid > 0)
        .collect()
}

/// Probes whether Linux `PR_GET_CHILD_SUBREAPER` / `/proc/self/task/<pid>/children` is available.
pub fn probe_subreaper_diagnostics() -> (bool, String) {
    #[cfg(target_os = "linux")]
    {
        let pid = std::process::id();
        let children_path = format!("/proc/self/task/{pid}/children");
        let proc_readable = Path::new(&children_path).exists();
        let detail = if proc_readable {
            "Linux PR_SET_CHILD_SUBREAPER + /proc/self/task/<tid>/children available".to_string()
        } else {
            "Linux PR_SET_CHILD_SUBREAPER supported (/proc children file absent; falling back to killpg)".to_string()
        };
        (true, detail)
    }

    #[cfg(not(target_os = "linux"))]
    {
        (
            false,
            format!(
                "POSIX process-group killpg active (PR_SET_CHILD_SUBREAPER is Linux-only; host `{}`)",
                std::env::consts::OS
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_children_and_checks_dev_shm_tmpfs() {
        assert_eq!(parse_proc_children_pids("102 4096\n8192 "), vec![102, 4096, 8192]);
        assert_eq!(parse_proc_children_pids("0 bad 42"), vec![42]);

        #[cfg(target_os = "linux")]
        {
            if Path::new("/dev/shm").is_dir() {
                let st = verify_tmpfs_or_ramfs(Path::new("/dev/shm"));
                assert!(st.is_memory_backed, "expected /dev/shm to be tmpfs/ramfs: {st:?}");
            }
            let probe = probe_landlock_abi();
            assert!(!probe.detail.is_empty());
        }
    }
}
