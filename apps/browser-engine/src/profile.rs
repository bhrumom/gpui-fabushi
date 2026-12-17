//! Where Chromium keeps cookies, logins and site data.
//!
//! The engine that holds the lock on its profile (`FABUSHI_BROWSER_PROFILE`, with read-only env
//! fallback to `OPENCODE_BROWSER_PROFILE`; else `Fabushi/browser-profile` in Application Support
//! on macOS, `%LOCALAPPDATA%\Fabushi\browser-profile` on Windows, `$XDG_STATE_HOME/fabushi/browser-profile`
//! on Linux) keeps it across launches, so sign-ins stick. CEF allows one process per profile, so a
//! second engine running at the same time gets a throwaway profile beside it
//! (`<profile>-throwaway\pid-<pid>`), deleted when it exits.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Bounded wait when acquiring `engine.lock` on the lasting profile so a newly spawned sidecar
/// waits for a gracefully exiting sibling engine's `CefRuntime::drop` cleanup instead of
/// prematurely falling back to a throwaway profile.
const PROFILE_LOCK_RETRY_TIMEOUT: Duration = Duration::from_secs(5);
const PROFILE_LOCK_RETRY_STEP: Duration = Duration::from_millis(25);

pub struct Profile {
    /// CEF's `root_cache_path`.
    pub root: PathBuf,
    /// The lasting profile root (even when running on a throwaway profile), used to locate
    /// sibling ephemeral isolated downloads and validate human Save destinations.
    pub lasting_root: PathBuf,
    /// Sibling directory outside `root` for ephemeral isolated-context agent downloads.
    pub isolated_downloads_base: PathBuf,
    /// CEF's `cache_path`: the profile itself, inside `root`.
    pub cache: PathBuf,
    /// Deleted on exit (the throwaway profile).
    pub temporary: bool,
    /// Human-readable reason when `temporary == true` (reported to host via `EngineMsg::Ready`).
    pub fallback_reason: Option<String>,
    _lock: Option<File>,
}

impl Profile {
    pub fn open() -> Self {
        let lasting_root = resolve_lasting_profile_root();
        let isolated_downloads_base = isolated_downloads_dir(&lasting_root);
        let lasting_lock = acquire_lock_with_retry(&lasting_root, PROFILE_LOCK_RETRY_TIMEOUT);
        let mut fallback_reason: Option<String> = None;

        #[cfg(target_os = "macos")]
        let lasting_lock = match lasting_lock {
            Some(lock) => match crate::mac_app::decide_cookie_key_for_profile(&lasting_root, true) {
                Ok(()) => Some(lock),
                Err(why) => {
                    eprintln!("engine-profile: {why}; this run uses a throwaway profile");
                    fallback_reason = Some(why);
                    None
                }
            },
            None => {
                // Still initialize `COOKIE_KEY` read-only without mutating the locked lasting dir.
                let _ = crate::mac_app::decide_cookie_key_for_profile(&lasting_root, false);
                eprintln!(
                    "engine-profile: lasting profile '{}' is locked by another live engine; this run uses a throwaway profile",
                    lasting_root.display()
                );
                fallback_reason = Some(
                    "another browser engine instance still holds engine.lock after waiting 5s"
                        .into(),
                );
                None
            }
        };

        #[cfg(not(target_os = "macos"))]
        if lasting_lock.is_none() {
            eprintln!(
                "engine-profile: lasting profile '{}' is locked by another live engine; this run uses a throwaway profile",
                lasting_root.display()
            );
            fallback_reason = Some(
                "another browser engine instance still holds engine.lock after waiting 5s".into(),
            );
        }

        if let Some(lock) = lasting_lock {
            return Self {
                cache: lasting_root.join("Default"),
                root: lasting_root.clone(),
                lasting_root,
                isolated_downloads_base,
                temporary: false,
                fallback_reason: None,
                _lock: Some(lock),
            };
        }
        let scratch = scratch_dir(&lasting_root);
        remove_dead_scratch(&scratch);
        let root = scratch.join(format!("pid-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        // Held while this engine runs, so another engine's sweep can tell it's alive.
        let lock = acquire_lock(&root);
        Self {
            cache: root.join("Default"),
            root,
            lasting_root,
            isolated_downloads_base,
            temporary: true,
            fallback_reason,
            _lock: lock,
        }
    }
}

/// Resolves the canonical Fabushi browser profile directory:
/// 1. `FABUSHI_BROWSER_PROFILE` (canonical env override),
/// 2. `OPENCODE_BROWSER_PROFILE` (read-only legacy env fallback),
/// 3. Canonical Fabushi state dir (`browser-profile`), falling back read-only for detection to
///    [`legacy_profile_root`] without mutating or deleting legacy directories.
pub(crate) fn resolve_lasting_profile_root() -> PathBuf {
    std::env::var_os("FABUSHI_BROWSER_PROFILE")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("OPENCODE_BROWSER_PROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| state_dir().join("browser-profile"))
}

/// Read-only path to the legacy `co.anomaly.opencode/browser-profile` directory (never deleted).
#[cfg(test)]
pub(crate) fn legacy_profile_root() -> PathBuf {
    legacy_state_dir().join("browser-profile")
}

#[cfg(target_os = "linux")]
pub(crate) fn xdg_dir(variable: &str, fallback: &str) -> PathBuf {
    xdg_dir_for(variable, fallback, "fabushi")
}

#[cfg(target_os = "linux")]
fn xdg_dir_for(variable: &str, fallback: &str, app_dir: &str) -> PathBuf {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").expect("set HOME or XDG directories"))
                .join(fallback)
        })
        .join(app_dir)
}

#[cfg(target_os = "linux")]
fn state_dir() -> PathBuf {
    xdg_dir("XDG_STATE_HOME", ".local/state")
}

#[cfg(all(target_os = "linux", test))]
fn legacy_state_dir() -> PathBuf {
    xdg_dir_for("XDG_STATE_HOME", ".local/state", "co.anomaly.opencode")
}

#[cfg(target_os = "macos")]
fn state_dir() -> PathBuf {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
    home.join("Library/Application Support/Fabushi")
}

#[cfg(all(target_os = "macos", test))]
fn legacy_state_dir() -> PathBuf {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
    home.join("Library/Application Support/co.anomaly.opencode")
}

/// macOS: whether any cookie database exists in the profile: `<context>/Network/Cookies` since
/// Chromium 96, `<context>/Cookies` before it, in `Default` and in every storage partition under
/// it. Caches are skipped; the walk is bounded in depth.
#[cfg(target_os = "macos")]
pub(crate) fn has_cookie_database(root: &Path) -> bool {
    const SKIP: [&str; 6] = ["Cache", "Code Cache", "GPUCache", "Service Worker", "IndexedDB", "Temp"];
    let mut stack = vec![(root.to_path_buf(), 0u8)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_file() && name == "Cookies" {
                return true;
            }
            if kind.is_dir() && depth < 7 && !SKIP.iter().any(|s| name == *s) {
                stack.push((entry.path(), depth + 1));
            }
        }
    }
    false
}

/// Throwaway profiles go beside the lasting one, under the same root.
pub(crate) fn scratch_dir(root: &Path) -> PathBuf {
    let name = root.file_name().map_or_else(|| "browser-profile".into(), |n| n.to_string_lossy().into_owned());
    root.with_file_name(format!("{name}-throwaway"))
}

/// Ephemeral isolated-tab agent downloads go beside the lasting profile, never inside it.
pub(crate) fn isolated_downloads_dir(lasting_root: &Path) -> PathBuf {
    let name = lasting_root
        .file_name()
        .map_or_else(|| "browser-profile".into(), |n| n.to_string_lossy().into_owned());
    lasting_root.with_file_name(format!("{name}-isolated-downloads"))
}

#[cfg(windows)]
fn state_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join("Fabushi")
}

#[cfg(all(windows, test))]
fn legacy_state_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join("co.anomaly.opencode")
}


/// The user's home directory, used to reject overly broad workspace `file_roots`.
pub fn home_dir() -> Option<String> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .and_then(|v| v.into_string().ok())
            .filter(|s| !s.is_empty())
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .and_then(|v| v.into_string().ok())
            .filter(|s| !s.is_empty())
    }
}

/// An exclusive lock on `root`, held until the returned file closes (the process exits).
pub(crate) fn acquire_lock(root: &Path) -> Option<File> {
    acquire_lock_with_retry(root, Duration::ZERO)
}

/// Acquires an exclusive lock on `root/engine.lock`, retrying up to `timeout` in short steps so
/// a restarting engine waits for a gracefully exiting sibling engine's `CefRuntime::drop` cleanup
/// instead of prematurely falling back to a throwaway profile.
pub(crate) fn acquire_lock_with_retry(root: &Path, timeout: Duration) -> Option<File> {
    std::fs::create_dir_all(root).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700));
    }
    // Not truncated: on Windows another engine's lock covers the file.
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("engine.lock"))
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        if file.try_lock().is_ok() {
            return Some(file);
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        std::thread::sleep(std::cmp::min(
            PROFILE_LOCK_RETRY_STEP,
            deadline.saturating_duration_since(now),
        ));
    }
}

/// Throwaway profiles left by engines that crashed before deleting their own.
fn remove_dead_scratch(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.strip_prefix("pid-")).and_then(|p| p.parse::<i32>().ok())
        else {
            continue;
        };
        if is_pid_dead(&e.path(), pid) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

#[cfg(unix)]
pub(crate) fn is_pid_dead(_dir: &Path, pid: i32) -> bool {
    (unsafe { libc::kill(pid, 0) }) != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Each throwaway profile's engine holds its lock while it runs.
#[cfg(windows)]
pub(crate) fn is_pid_dead(dir: &Path, _pid: i32) -> bool {
    acquire_lock(dir).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_profile_root_uses_fabushi_and_preserves_legacy_path_reference() {
        let fabushi = state_dir().join("browser-profile");
        let legacy = legacy_profile_root();
        let fabushi_s = fabushi.to_string_lossy().to_ascii_lowercase();
        let legacy_s = legacy.to_string_lossy().to_ascii_lowercase();
        assert!(
            fabushi_s.contains("fabushi"),
            "expected Fabushi default profile path, got {fabushi_s}"
        );
        assert!(
            legacy_s.contains("co.anomaly.opencode"),
            "expected legacy read-only profile path, got {legacy_s}"
        );
        assert_ne!(fabushi, legacy);
    }

    #[test]
    fn acquire_lock_with_retry_waits_for_releasing_sibling_and_times_out_when_held() {
        let dir = std::env::temp_dir().join(format!(
            "fabushi_profile_lock_retry_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let held = acquire_lock(&dir).expect("initial lock must succeed");

        // Zero-timeout retry fails immediately while held.
        assert!(acquire_lock_with_retry(&dir, Duration::from_millis(40)).is_none());

        // Dropping the lock on a background thread after 80ms allows retry to acquire it cleanly.
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            drop(held);
        });
        let acquired = acquire_lock_with_retry(&dir, Duration::from_millis(600));
        releaser.join().expect("join releaser");
        assert!(
            acquired.is_some(),
            "acquire_lock_with_retry must succeed once exiting sibling drops engine.lock"
        );
        drop(acquired);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
