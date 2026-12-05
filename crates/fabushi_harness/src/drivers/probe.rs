//! Non-invasive local CLI driver probing with strict 1500ms timeout and process-group cleanup.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::types::{CodingDriverKind, DetectedDriver};

/// Hard timeout enforced per `<binary> --version` probe.
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

/// Candidate executable names searched for each driver kind.
pub fn candidate_binaries(kind: CodingDriverKind) -> &'static [&'static str] {
    match kind {
        CodingDriverKind::ClaudeCode => &["claude"],
        CodingDriverKind::Codex => &["codex"],
        CodingDriverKind::OpenCode => &["opencode"],
        CodingDriverKind::CursorCli => &["cursor-agent", "agent"],
        CodingDriverKind::Antigravity => &["agy"],
        CodingDriverKind::AcpCustom => &[],
    }
}

/// Human-oriented login/configuration hint for each driver kind.
pub fn login_hint_for(kind: CodingDriverKind) -> &'static str {
    match kind {
        CodingDriverKind::ClaudeCode => {
            "Run `claude auth login` (or start `claude` once) to authenticate."
        }
        CodingDriverKind::Codex => {
            "Run `codex login` or configure `OPENAI_API_KEY` in your shell environment."
        }
        CodingDriverKind::OpenCode => {
            "Run `opencode auth login` or configure your provider API key."
        }
        CodingDriverKind::CursorCli => "Run `cursor-agent login` or set `CURSOR_API_KEY`.",
        CodingDriverKind::Antigravity => "Sign in with the Antigravity desktop app or `agy` CLI.",
        CodingDriverKind::AcpCustom => {
            "Configure `executable_override` (and optional `extra_args`) pointing to an ACP-compatible CLI."
        }
    }
}

/// Collects deduplicated directories searched for coding CLI executables.
pub fn default_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let mut push_dir = |p: PathBuf| {
        if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
            dirs.push(p);
        }
    };

    if let Ok(path_env) = std::env::var("PATH") {
        for p in std::env::split_paths(&path_env) {
            push_dir(p);
        }
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let h = PathBuf::from(home);
        for rel in [
            ".local/bin",
            ".cargo/bin",
            ".npm-global/bin",
            ".bun/bin",
            ".volta/bin",
            ".asdf/shims",
            ".opencode/bin",
            ".claude/local",
        ] {
            push_dir(h.join(rel));
        }
    }
    #[cfg(unix)]
    for sys in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        push_dir(PathBuf::from(sys));
    }
    dirs
}

/// Resolves an executable path if `bin` is an explicit path or a name in `dirs`.
pub fn resolve_binary_in_dirs(bin: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let trimmed = bin.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = Path::new(trimmed);
    if candidate.is_absolute() || trimmed.contains('/') || trimmed.contains('\\') {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }
    for dir in dirs {
        for name in platform_candidate_names(trimmed) {
            let p = dir.join(&name);
            if is_executable_file(&p) {
                return Some(p);
            }
        }
    }
    None
}

pub fn find_driver_binary_in_dirs(kind: CodingDriverKind, dirs: &[PathBuf]) -> Option<PathBuf> {
    candidate_binaries(kind)
        .iter()
        .find_map(|name| resolve_binary_in_dirs(name, dirs))
}

pub fn find_driver_binary(kind: CodingDriverKind) -> Option<PathBuf> {
    find_driver_binary_in_dirs(kind, &default_search_dirs())
}

fn platform_candidate_names(name: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".exe") || lower.ends_with(".cmd") || lower.ends_with(".bat") {
            vec![name.to_string()]
        } else {
            vec![
                format!("{name}.exe"),
                format!("{name}.cmd"),
                format!("{name}.bat"),
                name.to_string(),
            ]
        }
    }
    #[cfg(not(windows))]
    {
        vec![name.to_string()]
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

const MAX_PROBE_PIPE_BYTES: u64 = 8 * 1024;

fn spawn_bounded_pipe_reader<R: std::io::Read + Send + 'static>(
    pipe: Option<R>,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        use std::io::Read;
        let Some(mut r) = pipe else {
            return Vec::new();
        };
        let mut buf = Vec::with_capacity(512);
        let _ = (&mut r).take(MAX_PROBE_PIPE_BYTES).read_to_end(&mut buf);
        // Drain any remaining bytes into a tiny stack sink so the child never blocks on a full pipe.
        let mut sink = [0u8; 1024];
        while let Ok(n) = r.read(&mut sink) {
            if n == 0 {
                break;
            }
        }
        buf
    })
}

fn probe_binary_version(binary: &Path, timeout: Duration) -> Option<String> {
    let mut cmd = Command::new(binary);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().ok()?;
    #[cfg(unix)]
    let pid = child.id();
    let stdout_handle = spawn_bounded_pipe_reader(child.stdout.take());
    let stderr_handle = spawn_bounded_pipe_reader(child.stderr.take());
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let stdout = stdout_handle.join().unwrap_or_default();
                let stderr = stderr_handle.join().unwrap_or_default();
                let raw = if !stdout.is_empty() {
                    String::from_utf8_lossy(&stdout).into_owned()
                } else {
                    String::from_utf8_lossy(&stderr).into_owned()
                };
                let first = raw.lines().find(|l| !l.trim().is_empty())?.trim();
                return Some(crate::atomic_io::truncate_utf8_bytes(first, 120).to_string());
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    tracing::warn!(
                        binary = %binary.display(),
                        timeout_ms = timeout.as_millis() as u64,
                        phase = "driver_version_probe",
                        error_code = "driver_probe_timeout",
                        "Timed out probing local CLI driver version; killing process group"
                    );
                    #[cfg(unix)]
                    if let Ok(pgid) = libc::pid_t::try_from(pid) {
                        if pgid > 0 {
                            unsafe {
                                let _ = libc::killpg(pgid, libc::SIGKILL);
                            }
                        }
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(err) => {
                tracing::warn!(
                    binary = %binary.display(),
                    phase = "driver_version_probe",
                    error_code = "driver_probe_wait_error",
                    error = %err,
                    "Error polling driver version probe child"
                );
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Probes all known local coding CLI drivers across `dirs`.
pub fn probe_drivers_in_dirs(dirs: &[PathBuf]) -> Vec<DetectedDriver> {
    CodingDriverKind::ALL
        .into_iter()
        .map(|kind| {
            let binary = find_driver_binary_in_dirs(kind, dirs);
            let installed = binary.is_some();
            let version = binary
                .as_deref()
                .and_then(|p| probe_binary_version(p, PROBE_TIMEOUT));
            DetectedDriver {
                kind,
                display_name: kind.display_name().to_string(),
                binary_path: binary.map(|p| p.display().to_string()),
                version,
                installed,
                supports_acp: kind.supports_acp(),
                login_hint: login_hint_for(kind).to_string(),
            }
        })
        .collect()
}

/// Synchronous wrapper probing [`default_search_dirs`].
pub fn probe_local_drivers_sync() -> Vec<DetectedDriver> {
    probe_drivers_in_dirs(&default_search_dirs())
}

/// Async wrapper executing CLI probing off the Tokio worker pool via `spawn_blocking`.
pub async fn probe_local_drivers() -> Vec<DetectedDriver> {
    match tokio::task::spawn_blocking(probe_local_drivers_sync).await {
        Ok(list) => list,
        Err(err) => {
            tracing::error!(
                phase = "driver_probe",
                error_code = "driver_probe_join_failed",
                error = %err,
                "Blocking local coding CLI driver probe task failed"
            );
            Vec::new()
        }
    }
}

/// Returns a human-readable login/installation status check for `kind`.
pub fn check_driver_login_status(kind: CodingDriverKind, override_bin: Option<&str>) -> String {
    let dirs = default_search_dirs();
    let binary = override_bin
        .and_then(|b| resolve_binary_in_dirs(b, &dirs))
        .or_else(|| find_driver_binary_in_dirs(kind, &dirs));
    match binary {
        Some(path) => {
            let ver = probe_binary_version(&path, PROBE_TIMEOUT)
                .unwrap_or_else(|| "version unknown".to_string());
            format!(
                "{} installed at `{}` ({ver}). {}",
                kind.display_name(),
                path.display(),
                login_hint_for(kind)
            )
        }
        None => format!(
            "{} CLI not found on PATH. {}",
            kind.display_name(),
            login_hint_for(kind)
        ),
    }
}
