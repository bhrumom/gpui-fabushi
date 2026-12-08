//! Cross-platform accessibility and window discovery adapters with bounded subprocess hygiene.

pub mod linux;
pub mod macos;
pub mod windows;

use crate::error::{EngineResult, RemoteEngineError};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Safe allowlisted environment variables forwarded to read-only desktop discovery tools.
const PROBE_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE",
    "DBUS_SESSION_BUS_ADDRESS",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "SWAYSOCK",
    "XAUTHORITY",
    "HOME",
    "USER",
    "LANG",
    "LC_ALL",
];

/// Detected host display server / windowing subsystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayServerKind {
    Quartz,
    X11,
    Wayland,
    Win32,
    Headless,
    Unknown,
}

impl DisplayServerKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Quartz => "quartz",
            Self::X11 => "x11",
            Self::Wayland => "wayland",
            Self::Win32 => "win32",
            Self::Headless => "headless",
            Self::Unknown => "unknown",
        }
    }
}

/// Platform-neutral discovered GUI application record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformAppRecord {
    pub pid: u32,
    pub name: String,
    pub bundle_id: Option<String>,
    pub executable_path: Option<String>,
    pub is_frontmost: bool,
    pub window_count: u32,
}

impl PlatformAppRecord {
    pub fn to_dto(&self) -> gpui_telegram_proto::AppInfoDto {
        gpui_telegram_proto::AppInfoDto {
            pid: self.pid,
            name: self.name.clone(),
            bundle_id: self.bundle_id.clone(),
            focused: self.is_frontmost,
            window_count: self.window_count,
        }
    }
}

/// Platform-neutral discovered GUI window record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformWindowRecord {
    pub window_id: u64,
    pub pid: u32,
    pub app_name: String,
    pub title: String,
    pub bounds: [i32; 4],
    pub display_id: Option<u32>,
    pub scale_factor_x100: u32,
    pub is_focused: bool,
    pub is_minimized: bool,
    pub is_visible: bool,
}

impl PlatformWindowRecord {
    pub fn to_dto(&self) -> gpui_telegram_proto::WindowInfoDto {
        gpui_telegram_proto::WindowInfoDto {
            pid: self.pid,
            window_id: self.window_id,
            title: self.title.clone(),
            app_name: self.app_name.clone(),
            bounds: self.bounds,
            focused: self.is_focused,
            minimized: self.is_minimized,
            display_id: self.display_id,
        }
    }
}

/// Platform-neutral accessibility tree node collected before token minting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformAxNode {
    pub element_id: String,
    pub ax_path: String,
    pub role: String,
    pub name: Option<String>,
    pub value: Option<String>,
    pub enabled: Option<bool>,
    pub selected: Option<bool>,
    pub focused: Option<bool>,
    pub bounds: Option<[i32; 4]>,
    pub actions: Vec<String>,
    pub custom_actions: Vec<String>,
    pub children: Vec<PlatformAxNode>,
}

/// Output captured from a bounded host probe command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedCommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Searches `PATH` for an executable matching `binary_name` without invoking a shell.
pub fn find_binary_on_path(binary_name: &str) -> Option<PathBuf> {
    let trimmed = binary_name.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('\\') {
        return None;
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(trimmed);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(target_os = "windows")]
        {
            if !trimmed.to_ascii_lowercase().ends_with(".exe") {
                let exe_candidate = dir.join(format!("{trimmed}.exe"));
                if is_executable_file(&exe_candidate) {
                    return Some(exe_candidate);
                }
            }
        }
    }
    None
}

/// Searches `PATH` for any executable matching a filename prefix (e.g. `qemu-system-`).
pub fn find_binary_with_prefix_on_path(prefix: &str) -> Option<PathBuf> {
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if name_str.starts_with(trimmed) {
                let candidate = entry.path();
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    None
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

/// Executes a read-only probe binary with minimal allowlisted environment, process-group
/// isolation on Unix, hard timeout + `killpg` cleanup, and capped stdout/stderr buffers.
pub fn run_bounded_probe_command(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    max_output_bytes: usize,
) -> EngineResult<BoundedCommandOutput> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();

    for key in PROBE_ENV_ALLOWLIST {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().map_err(|err| {
        RemoteEngineError::Unavailable(format!(
            "failed to spawn probe '{}': {err}",
            program.display()
        ))
    })?;

    let cap = max_output_bytes.max(1024) as u64;
    let stdout_handle = child.stdout.take().map(|reader| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = reader.take(cap).read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|reader| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = reader.take(cap).read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let exit_status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    kill_child_process_group(&mut child);
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                kill_child_process_group(&mut child);
                let _ = child.wait();
                return Err(RemoteEngineError::Io(err));
            }
        }
    };

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    Ok(BoundedCommandOutput {
        exit_code: exit_status.and_then(|s| s.code()),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
    })
}

fn kill_child_process_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id() as libc::pid_t;
        if pid > 0 {
            // Negative PID targets the entire isolated process group created by process_group(0).
            unsafe {
                let _ = libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}
