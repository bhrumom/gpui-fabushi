//! Bounded diagnostic logs and exit-status classification for the standalone CEF 156 browser
//! engine sidecar, modeled directly on OpenCode (`engine_log.rs` & `ended.rs`):
//! - `<profile>/engine-host.log` (rotated to `engine-host.prev.log` at 256 KiB): host-side
//!   lifecycle, socket path, startup timing, timeouts, exit codes/signals, and fault transitions.
//! - `<profile>/engine-stderr.log` (rotated to `engine-stderr.prev.log` on each spawn, capped at
//!   256 KiB per run): drained by a host thread from a pipe so sandboxed CEF subprocesses never
//!   inherit a writable file handle and cannot exhaust disk space; also keeps a 1 KiB in-memory
//!   tail ring (`StderrTail`) for immediate fault diagnostics without disk reads.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

pub const HOST_LOG: &str = "engine-host.log";
pub const HOST_LOG_PREV: &str = "engine-host.prev.log";
pub const STDERR_LOG: &str = "engine-stderr.log";
pub const STDERR_LOG_PREV: &str = "engine-stderr.prev.log";
const MAX_LOG_BYTES: u64 = 256 * 1024;
const STDERR_TAIL_BYTES: usize = 1024;
const BRIEF_LINES: usize = 4;
const BRIEF_CHARS: usize = 500;

static LOG_LOCK: Mutex<()> = Mutex::new(());

/// How an engine process ended: exit code or Unix signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Code(u32),
    Signal(i32),
}

impl Ended {
    pub fn from_status(status: std::process::ExitStatus) -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(sig) = status.signal() {
                return Some(Self::Signal(sig));
            }
        }
        status.code().map(|c| Self::Code(c as u32))
    }

    pub fn describe(self, is_zh: bool) -> String {
        match self {
            Self::Code(code) if cfg!(windows) => {
                if is_zh {
                    format!("退出码 {code:#010x}")
                } else {
                    format!("exit code {code:#010x}")
                }
            }
            Self::Code(code) => {
                if is_zh {
                    format!("退出码 {code}")
                } else {
                    format!("exit code {code}")
                }
            }
            Self::Signal(sig) => {
                let name = unix_signal_name(sig);
                match (is_zh, name) {
                    (true, Some(n)) => format!("信号 {sig} ({n})"),
                    (true, None) => format!("信号 {sig}"),
                    (false, Some(n)) => format!("signal {sig} ({n})"),
                    (false, None) => format!("signal {sig}"),
                }
            }
        }
    }
}

impl std::fmt::Display for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.describe(false))
    }
}

fn unix_signal_name(sig: i32) -> Option<&'static str> {
    match sig {
        4 => Some("SIGILL"),
        5 => Some("SIGTRAP"),
        6 => Some("SIGABRT"),
        7 => Some("SIGBUS"),
        9 => Some("SIGKILL"),
        10 => Some("SIGBUS/SIGUSR1"),
        11 => Some("SIGSEGV"),
        15 => Some("SIGTERM"),
        _ => None,
    }
}

/// Bounded in-memory ring holding the last `STDERR_TAIL_BYTES` bytes of one spawned engine's stderr.
#[derive(Clone, Default)]
pub struct StderrTail(Arc<Mutex<VecDeque<u8>>>);

impl std::fmt::Debug for StderrTail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StderrTail")
            .field("brief", &self.brief())
            .finish()
    }
}

impl StderrTail {
    pub fn push(&self, chunk: &[u8]) {
        let mut ring = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let tail = if chunk.len() >= STDERR_TAIL_BYTES {
            ring.clear();
            &chunk[chunk.len() - STDERR_TAIL_BYTES..]
        } else {
            let overflow = (ring.len() + chunk.len()).saturating_sub(STDERR_TAIL_BYTES);
            ring.drain(..overflow);
            chunk
        };
        ring.extend(tail);
    }

    /// Returns the buffered stderr tail as a compact single line (no disk I/O).
    pub fn snapshot(&self) -> Option<String> {
        let bytes: Vec<u8> = {
            let ring = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if ring.is_empty() {
                return None;
            }
            ring.iter().copied().collect()
        };
        let text = String::from_utf8_lossy(&bytes);
        let compact = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" | ");
        (!compact.is_empty()).then_some(compact)
    }

    /// The last `BRIEF_LINES` lines of the tail, at most `BRIEF_CHARS` characters, for fault display.
    pub fn brief(&self) -> Option<String> {
        let text = self.snapshot()?;
        let mut lines: Vec<&str> = text.rsplit(" | ").take(BRIEF_LINES).collect();
        lines.reverse();
        let text = lines.join(" | ");
        match text.char_indices().rev().nth(BRIEF_CHARS - 1) {
            Some((start, _)) if start > 0 => Some(format!("…{}", &text[start..])),
            _ => Some(text),
        }
    }
}

/// True when `path` itself is a symlink or (on Windows) any reparse point such as a junction.
pub fn is_reparse_or_symlink(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn host_log_path(profile: &Path) -> PathBuf {
    profile.join(HOST_LOG)
}

pub fn stderr_log_path(profile: &Path) -> PathBuf {
    profile.join(STDERR_LOG)
}

fn ensure_private_dir(dir: &Path) -> bool {
    if is_reparse_or_symlink(dir) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .is_ok()
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir).is_ok()
    }
}

fn open_safe_log(path: &Path, append: bool) -> Option<File> {
    if is_reparse_or_symlink(path) {
        return None;
    }
    let mut opts = OpenOptions::new();
    opts.create(true).write(true);
    if append {
        opts.append(true);
    } else {
        opts.truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

fn rotate_if_plain(src: &Path, dst: &Path) {
    if !is_reparse_or_symlink(src) && !is_reparse_or_symlink(dst) && src.is_file() {
        let _ = std::fs::rename(src, dst);
    }
}

/// Appends one timestamped line to `<profile>/engine-host.log`, rotating at `MAX_LOG_BYTES`.
/// Never panics and ignores I/O failures so logging can never disrupt engine startup.
pub fn log(profile: Option<&Path>, message: &str) {
    let Some(dir) = profile else {
        return;
    };
    let _guard = LOG_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    if !ensure_private_dir(dir) {
        return;
    }
    let path = dir.join(HOST_LOG);
    if !is_reparse_or_symlink(&path)
        && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() >= MAX_LOG_BYTES)
    {
        rotate_if_plain(&path, &dir.join(HOST_LOG_PREV));
    }
    let Some(mut file) = open_safe_log(&path, true) else {
        return;
    };
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let _ = writeln!(
        file,
        "{}.{:03} [host_pid={}] {message}",
        since.as_secs(),
        since.subsec_millis(),
        std::process::id(),
    );
}

/// Returns `Stdio::inherit()` when `FABUSHI_BROWSER_ENGINE_TRACE` or `OPENCODE_BROWSER_ENGINE_TRACE`
/// is set, else `Stdio::piped()` so the host drains stderr into a bounded file + in-memory ring.
pub fn stderr_stdio() -> Stdio {
    if std::env::var_os("FABUSHI_BROWSER_ENGINE_TRACE").is_some()
        || std::env::var_os("OPENCODE_BROWSER_ENGINE_TRACE").is_some()
    {
        Stdio::inherit()
    } else {
        Stdio::piped()
    }
}

/// Spawns a host thread to drain `stderr` to EOF, keeping a 1 KiB in-memory tail and writing up
/// to `MAX_LOG_BYTES` to `<profile>/engine-stderr.log` (rotating any prior log first).
pub fn capture_stderr(mut stderr: ChildStderr, profile: PathBuf) -> StderrTail {
    let tail = StderrTail::default();
    let writer_tail = tail.clone();
    let _ = std::thread::Builder::new()
        .name("fabushi-browser-stderr".into())
        .spawn(move || {
            let mut file = {
                let _guard = LOG_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
                if ensure_private_dir(&profile) {
                    let current = profile.join(STDERR_LOG);
                    rotate_if_plain(&current, &profile.join(STDERR_LOG_PREV));
                    open_safe_log(&current, false)
                } else {
                    None
                }
            };
            let mut written: u64 = 0;
            let mut buf = [0u8; 4096];
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        writer_tail.push(chunk);
                        if let Some(f) = file.as_mut() {
                            let left = MAX_LOG_BYTES.saturating_sub(written) as usize;
                            if left > 0 {
                                let take = left.min(chunk.len());
                                if f.write_all(&chunk[..take]).is_ok() {
                                    written += take as u64;
                                } else {
                                    file = None;
                                }
                            } else {
                                file = None;
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });
    tail
}
