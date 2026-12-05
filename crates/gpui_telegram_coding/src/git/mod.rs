//! Git workspace isolation, non-invasive turn checkpoints, and PR helpers.

pub mod checkpoint;
pub mod pr;
pub mod worktree;

use std::io::Read;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Default timeout for synchronous `git` invocations (can be overridden by `run_git_raw_with_timeout`).
pub(crate) const DEFAULT_GIT_CMD_TIMEOUT: Duration = Duration::from_secs(60);

/// Executes `git -C <cwd> <args...>` non-interactively with [`DEFAULT_GIT_CMD_TIMEOUT`].
pub(crate) fn run_git_raw(
    cwd: &Path,
    args: &[&str],
    extra_env: &[(&str, &std::ffi::OsStr)],
) -> Result<Output, String> {
    run_git_raw_with_timeout(cwd, args, extra_env, DEFAULT_GIT_CMD_TIMEOUT)
}

/// Executes `git -C <cwd> <args...>` non-interactively with a bounded wall-clock timeout,
/// terminating the child's Unix process group (`libc::killpg`) on timeout so no orphan or zombie
/// git helpers survive.
pub(crate) fn run_git_raw_with_timeout(
    cwd: &Path,
    args: &[&str],
    extra_env: &[(&str, &std::ffi::OsStr)],
    timeout: Duration,
) -> Result<Output, String> {
    let git_bin = gpui_telegram_core::shell_env::resolve_executable("git")
        .unwrap_or_else(|| std::path::PathBuf::from("git"));
    let mut cmd = Command::new(&git_bin);
    cmd.arg("-C")
        .arg(cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    gpui_telegram_core::shell_env::apply_launch_env_to_std_command(&mut cmd, Some(&git_bin), &[]);
    cmd.env("GIT_TERMINAL_PROMPT", "0").env("LC_ALL", "C");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to execute git {}: {e}", args.join(" ")))?;
    let child_pid = child.id();

    let stdout_handle = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + timeout;
    let mut poll_delay = Duration::from_millis(2);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    kill_git_process_group(child_pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = stdout_handle {
                        let _ = h.join();
                    }
                    if let Some(h) = stderr_handle {
                        let _ = h.join();
                    }
                    return Err(format!(
                        "git {} timed out after {}ms",
                        args.join(" "),
                        timeout.as_millis()
                    ));
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(poll_delay.min(remaining));
                poll_delay = (poll_delay * 2).min(Duration::from_millis(25));
            }
            Err(e) => {
                kill_git_process_group(child_pid);
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed waiting on git {}: {e}", args.join(" ")));
            }
        }
    };

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn kill_git_process_group(pid: u32) {
    #[cfg(unix)]
    if let Ok(pgid) = libc::pid_t::try_from(pid) {
        if pgid > 0 {
            // SAFETY: `run_git_raw_with_timeout` sets `process_group(0)` on the git child,
            // so `pgid == pid` identifies only this git command's process group.
            unsafe {
                let _ = libc::killpg(pgid, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// Executes `git -C <cwd> <args...>` and requires exit code 0, returning UTF-8 stdout.
pub(crate) fn run_git_ok(
    cwd: &Path,
    args: &[&str],
    extra_env: &[(&str, &std::ffi::OsStr)],
) -> Result<String, String> {
    let output = run_git_raw(cwd, args, extra_env)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!(
            "git {} failed (status {}): {}",
            args.join(" "),
            output.status,
            detail
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Formats raw bytes as lowercase hexadecimal.
pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn run_git_raw_with_timeout_kills_hanging_git_command() {
        let dir = tempfile::TempDir::new().unwrap();
        // Use a git config alias `!sleep 10` so `git` spawns a shell child that hangs.
        let err = run_git_raw_with_timeout(
            dir.path(),
            &["-c", "alias.hang=!sleep 10", "hang"],
            &[],
            Duration::from_millis(120),
        )
        .expect_err("hanging git alias must time out");
        assert!(
            err.contains("timed out"),
            "expected git timeout error, got: {err}"
        );
    }
}
