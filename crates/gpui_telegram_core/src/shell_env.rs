//! Unified cross-platform user shell environment & executable `PATH` resolution.
//!
//! Desktop GUI applications on macOS (LaunchServices / Finder / Dock / Spotlight), Linux desktop
//! launchers, and Windows inherit a minimal `PATH` (for example `/usr/bin:/bin:/usr/sbin:/sbin` on
//! macOS) that omits user shell profiles (`~/.zshrc`, `~/.zprofile`, `~/.bashrc`), `/etc/paths.d/*`,
//! Homebrew, Google Cloud SDK (`gcloud`), language version managers (`nvm`, `mise`, `asdf`, `pyenv`,
//! `volta`, `bun`, `cargo`, `go`), and user-installed CLIs.
//!
//! Modeled after OpenBot's `loginSearchPath` / `agentLaunchPath` / `cliLaunchPath` /
//! `windowsRegistryPathFolders` architecture and extended with sentinel-delimited environment
//! capture, macOS `/etc/paths(.d)` ingestion, and well-known SDK fallbacks (including all standard
//! Google Cloud SDK locations), this module serves as the single source of truth for:
//! - Hermes local terminal & code-execution tools (`gpui_telegram_agent`)
//! - Coding CLI drivers & probes (`gpui_telegram_coding`: Codex, Claude, ACP, `gh`, `git`)
//! - OpenBot provider runtimes, stdio MCP servers, and CLI connectors (`openbot_runtime`)
//! - Desktop startup warm-up and CLI re-authentication flows (`gpui_telegram_desktop`)

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const LOGIN_SHELL_CACHE_TTL: Duration = Duration::from_secs(60);
const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(4);
const LOGIN_SHELL_MAX_OUTPUT_BYTES: usize = 256 * 1024;

const PATH_SENTINEL_START: &str = "__FABUSHI_PATH_START__";
const PATH_SENTINEL_END: &str = "__FABUSHI_PATH_END__";
const ENV_SENTINEL_START: &str = "__FABUSHI_ENV_START__";
const ENV_SENTINEL_END: &str = "__FABUSHI_ENV_END__";

/// Cached snapshot captured from the user's login+interactive shell (Unix) or Windows Registry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoginShellSnapshot {
    pub path_dirs: Vec<PathBuf>,
    pub env_vars: HashMap<String, String>,
}

/// Shell command specification (`program` + leading `args`, e.g. `["-c"]` or `["/d", "/s", "/c"]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalShellSpec {
    pub program: String,
    pub args_prefix: Vec<String>,
}

impl LocalShellSpec {
    pub fn args_for_command(&self, cmd: &str) -> Vec<String> {
        let mut args = self.args_prefix.clone();
        args.push(cmd.to_string());
        args
    }
}

fn login_shell_cache() -> &'static Mutex<Option<(Instant, LoginShellSnapshot)>> {
    static CACHE: OnceLock<Mutex<Option<(Instant, LoginShellSnapshot)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Clears the 60-second login shell snapshot cache so the next lookup re-probes immediately.
pub fn invalidate_login_shell_cache() {
    if let Ok(mut guard) = login_shell_cache().lock() {
        *guard = None;
    }
}

/// Returns the user's home directory (`HOME` on Unix, `USERPROFILE` / `HOME` on Windows).
pub fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()))
        .map(PathBuf::from)
}

/// Expands a leading `~`, `~/...`, or `~\...` against `home` (or [`user_home_dir`]).
pub fn expand_leading_tilde_with_home(raw: &str, home: Option<&Path>) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(h) = home {
        if trimmed == "~" {
            return h.to_path_buf();
        }
        if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
            return h.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

/// Expands a leading `~`, `~/...`, or `~\...` against the current user's home directory.
pub fn expand_leading_tilde(raw: &str) -> PathBuf {
    expand_leading_tilde_with_home(raw, user_home_dir().as_deref())
}

/// Triggers a one-time non-blocking background warm-up of the login shell environment cache.
///
/// Designed to be called right at desktop GUI startup so the user's full `PATH` and CLI
/// environment variables are already cached before the first agent turn, without adding any
/// startup latency to window creation.
pub fn warm_login_shell_env_background() {
    if should_skip_shell_probe() {
        return;
    }
    static WARMED: OnceLock<()> = OnceLock::new();
    WARMED.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("fabushi-shell-env-warmup".to_string())
            .spawn(|| {
                let _ = cached_login_shell_snapshot();
            });
    });
}

fn should_skip_shell_probe() -> bool {
    cfg!(test)
        || std::env::var_os("GPUI_OFFLINE_TEST").is_some()
        || std::env::var("FABUSHI_SKIP_LOGIN_SHELL_PROBE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
}

/// Returns the cached (60s TTL) login shell snapshot containing `PATH` directories and safe CLI
/// environment variables.
pub fn cached_login_shell_snapshot() -> LoginShellSnapshot {
    if should_skip_shell_probe() {
        return LoginShellSnapshot::default();
    }
    let cache = login_shell_cache();
    if let Ok(guard) = cache.lock() {
        if let Some((fetched_at, ref snap)) = *guard {
            if fetched_at.elapsed() < LOGIN_SHELL_CACHE_TTL {
                return snap.clone();
            }
        }
    }

    let fresh = probe_login_shell_snapshot();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), fresh.clone()));
    }
    fresh
}

/// Returns the preferred local shell for executing user/agent shell commands (`Local` terminal).
///
/// - On macOS: prefers `$SHELL` if it is a supported standard shell (`zsh`, `bash`, `sh`, `ksh`),
///   otherwise `/bin/zsh`, `/bin/bash`, `/bin/sh`.
/// - On Linux/other Unix: prefers `$SHELL` if executable and POSIX-compatible (`zsh`, `bash`,
///   `dash`, `ksh`, `sh`), otherwise `/bin/bash` (if present) or `/bin/sh`.
/// - On Windows: prefers `ComSpec` / `cmd.exe` with `/d /s /c`.
pub fn resolve_local_exec_shell() -> LocalShellSpec {
    #[cfg(windows)]
    {
        let comspec = std::env::var("ComSpec")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "cmd.exe".to_string());
        LocalShellSpec {
            program: comspec,
            args_prefix: vec!["/d".into(), "/s".into(), "/c".into()],
        }
    }
    #[cfg(not(windows))]
    {
        let preferred = std::env::var("SHELL").ok().unwrap_or_default();
        resolve_unix_exec_shell_for(&preferred, cfg!(target_os = "macos"))
    }
}

#[cfg(any(unix, test))]
fn resolve_unix_exec_shell_for(preferred_env: &str, is_macos: bool) -> LocalShellSpec {
    let trimmed = preferred_env.trim();
    let posix_compatible = |p: &str| -> bool {
        let base = Path::new(p)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        matches!(base, "zsh" | "bash" | "sh" | "dash" | "ksh")
    };

    if trimmed.starts_with('/') && posix_compatible(trimmed) && is_executable_file(Path::new(trimmed)) {
        return LocalShellSpec {
            program: trimmed.to_string(),
            args_prefix: vec!["-c".into()],
        };
    }

    let candidates: &[&str] = if is_macos {
        &["/bin/zsh", "/bin/bash", "/bin/sh"]
    } else {
        &["/bin/bash", "/bin/zsh", "/bin/sh"]
    };
    for &cand in candidates {
        if is_executable_file(Path::new(cand)) {
            return LocalShellSpec {
                program: cand.to_string(),
                args_prefix: vec!["-c".into()],
            };
        }
    }

    LocalShellSpec {
        program: "/bin/sh".to_string(),
        args_prefix: vec!["-c".into()],
    }
}

/// Returns candidate `(shell, args)` invocations for probing the user's login shell environment on
/// Unix (trying interactive login `-lic` first so `~/.zshrc` / `~/.bashrc` are sourced, with
/// non-interactive login `-lc` as a resilient fallback).
#[cfg(any(unix, test))]
fn login_shell_probe_candidates(preferred_env: &str, is_macos: bool) -> Vec<(String, Vec<String>)> {
    let trimmed = preferred_env.trim();
    let base = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");

    let script_posix = format!(
        "printf '{PATH_SENTINEL_START}%s{PATH_SENTINEL_END}\\n{ENV_SENTINEL_START}\\n' \"$PATH\"; env; printf '\\n{ENV_SENTINEL_END}\\n'"
    );
    let script_fish = format!(
        "printf '{PATH_SENTINEL_START}%s{PATH_SENTINEL_END}\\n{ENV_SENTINEL_START}\\n' (string join ':' $PATH); env; printf '\\n{ENV_SENTINEL_END}\\n'"
    );

    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    let mut push_shell = |shell_path: &str, interactive_first: bool| {
        let sbase = Path::new(shell_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let script = if sbase == "fish" {
            script_fish.clone()
        } else {
            script_posix.clone()
        };
        if interactive_first && !matches!(sbase, "sh" | "dash") {
            out.push((shell_path.to_string(), vec!["-lic".into(), script.clone()]));
        }
        out.push((shell_path.to_string(), vec!["-lc".into(), script]));
    };

    if is_macos {
        if trimmed.starts_with('/')
            && matches!(base, "zsh" | "bash" | "fish" | "ksh" | "sh")
        {
            push_shell(trimmed, true);
        } else {
            push_shell("/bin/zsh", true);
        }
        if trimmed != "/bin/zsh" {
            push_shell("/bin/zsh", false);
        }
    } else {
        if trimmed.starts_with('/') && !trimmed.is_empty() {
            push_shell(trimmed, true);
        }
        if trimmed != "/bin/bash" {
            push_shell("/bin/bash", false);
        }
        push_shell("/bin/sh", false);
    }

    out
}

/// Parses sentinel-delimited `PATH` and `KEY=VALUE` environment output captured from a login shell,
/// safely ignoring any MOTD, powerlevel10k warnings, or startup noise printed before/after.
pub fn parse_sentinel_shell_capture(stdout: &str) -> LoginShellSnapshot {
    let mut snap = LoginShellSnapshot::default();

    // Use `rfind` for start/end in case a noisy rc file echoed commands or previous output.
    if let Some(start_idx) = stdout.rfind(PATH_SENTINEL_START) {
        let after_start = &stdout[start_idx + PATH_SENTINEL_START.len()..];
        if let Some(end_idx) = after_start.find(PATH_SENTINEL_END) {
            let raw_path = after_start[..end_idx].trim();
            for dir in std::env::split_paths(raw_path) {
                if dir.is_absolute() && !snap.path_dirs.contains(&dir) {
                    snap.path_dirs.push(dir);
                }
            }
        }
    } else if let Some(last_line) = stdout.lines().rev().find(|l| !l.trim().is_empty()) {
        // Fallback if only plain PATH output was provided
        for dir in std::env::split_paths(last_line.trim()) {
            if dir.is_absolute() && !snap.path_dirs.contains(&dir) {
                snap.path_dirs.push(dir);
            }
        }
    }

    if let Some(env_start) = stdout.rfind(ENV_SENTINEL_START) {
        let after_start = &stdout[env_start + ENV_SENTINEL_START.len()..];
        let env_body = match after_start.find(ENV_SENTINEL_END) {
            Some(end_idx) => &after_start[..end_idx],
            None => after_start,
        };
        for line in env_body.lines() {
            let clean_line = line.trim_end_matches('\r');
            let Some((raw_k, raw_v)) = clean_line.split_once('=') else {
                continue;
            };
            let key = raw_k.trim();
            if !is_valid_env_identifier(key) {
                continue;
            }
            if is_cli_runtime_env_var(key) {
                snap.env_vars.insert(key.to_string(), raw_v.to_string());
            }
        }
        // If PATH sentinel wasn't present but PATH appeared in `env`, recover it.
        if snap.path_dirs.is_empty() {
            if let Some(p) = snap.env_vars.get("PATH") {
                for dir in std::env::split_paths(p) {
                    if dir.is_absolute() && !snap.path_dirs.contains(&dir) {
                        snap.path_dirs.push(dir);
                    }
                }
            }
        }
    }

    snap
}

fn is_valid_env_identifier(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Returns `true` for user CLI / cloud SDK / toolchain / proxy / locale environment variables
/// that should be propagated from the user's login shell into spawned local agent/CLI processes.
///
/// Deliberately excludes ephemeral terminal session variables (`TMUX*`, `TERM_SESSION_ID`, `SHLVL`,
/// `PWD`, `OLDPWD`, `COLUMNS`, `LINES`, `ELECTRON_*`, `OPENBOT_DEV_*`, etc.).
pub fn is_cli_runtime_env_var(name: &str) -> bool {
    if matches!(
        name,
        "SHLVL"
            | "PWD"
            | "OLDPWD"
            | "_"
            | "PORT"
            | "TMUX"
            | "TMUX_PANE"
            | "STY"
            | "WINDOW"
            | "ZELLIJ"
            | "ZELLIJ_SESSION_NAME"
            | "ZELLIJ_PANE_ID"
            | "TERM_PROGRAM"
            | "TERM_PROGRAM_VERSION"
            | "TERM_SESSION_ID"
            | "COLUMNS"
            | "LINES"
    ) {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    if upper.starts_with("ELECTRON_") || upper.starts_with("OPENBOT_DEV_") {
        return false;
    }

    matches!(
        upper.as_str(),
        "HOME"
            | "USER"
            | "LOGNAME"
            | "SHELL"
            | "LANG"
            | "TZ"
            | "TMPDIR"
            | "XDG_CONFIG_HOME"
            | "XDG_DATA_HOME"
            | "XDG_CACHE_HOME"
            | "XDG_STATE_HOME"
            | "GOOGLE_APPLICATION_CREDENTIALS"
            | "KUBECONFIG"
            | "GOPATH"
            | "GOROOT"
            | "GOBIN"
            | "CARGO_HOME"
            | "RUSTUP_HOME"
            | "NVM_DIR"
            | "PYENV_ROOT"
            | "VIRTUAL_ENV"
            | "JAVA_HOME"
            | "SSH_AUTH_SOCK"
            | "GPG_TTY"
            | "SSL_CERT_FILE"
            | "SSL_CERT_DIR"
            | "REQUESTS_CA_BUNDLE"
            | "NODE_EXTRA_CA_CERTS"
            | "HTTP_PROXY"
            | "HTTPS_PROXY"
            | "ALL_PROXY"
            | "NO_PROXY"
            | "PNPM_HOME"
            | "VOLTA_HOME"
            | "BUN_INSTALL"
            | "DENO_INSTALL"
            | "CODEX_HOME"
            | "CLAUDE_CONFIG_DIR"
            | "GEMINI_HOME"
    ) || upper.starts_with("LC_")
        || upper.starts_with("CLOUDSDK_")
        || upper.starts_with("GOOGLE_CLOUD_")
        || upper.starts_with("GCLOUD_")
        || upper.starts_with("AWS_")
        || upper.starts_with("AZURE_")
        || upper.starts_with("DOCKER_")
        || upper.starts_with("COLIMA_")
        || upper.starts_with("HOMEBREW_")
        || upper.starts_with("GH_")
        || upper.starts_with("GITHUB_")
        || upper.starts_with("FNM_")
        || upper.starts_with("MISE_")
        || upper.starts_with("ASDF_")
        || upper.starts_with("CONDA_")
}

#[cfg(unix)]
fn probe_login_shell_snapshot() -> LoginShellSnapshot {
    let preferred = std::env::var("SHELL").ok().unwrap_or_default();
    let candidates = login_shell_probe_candidates(&preferred, cfg!(target_os = "macos"));

    for (shell_bin, args) in candidates {
        if !is_executable_file(Path::new(&shell_bin)) {
            continue;
        }
        if let Some(stdout) =
            run_probe_command_with_timeout(Path::new(&shell_bin), &args, LOGIN_SHELL_TIMEOUT)
        {
            let snap = parse_sentinel_shell_capture(&stdout);
            if !snap.path_dirs.is_empty() {
                return snap;
            }
        }
    }
    LoginShellSnapshot::default()
}

#[cfg(windows)]
fn probe_login_shell_snapshot() -> LoginShellSnapshot {
    let mut snap = LoginShellSnapshot::default();
    snap.path_dirs = query_windows_registry_path_dirs();
    snap
}

#[cfg(not(any(unix, windows)))]
fn probe_login_shell_snapshot() -> LoginShellSnapshot {
    LoginShellSnapshot::default()
}

#[cfg(unix)]
fn run_probe_command_with_timeout(
    program: &Path,
    args: &[String],
    timeout: Duration,
) -> Option<String> {
    use std::os::unix::process::CommandExt;

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Spawn in a detached process group so a hanging `.zshrc` plugin can be terminated
        // cleanly with `-pid` without leaving orphaned grandchildren behind.
        .process_group(0);

    let mut child = cmd.spawn().ok()?;
    let pid = child.id();
    let stdout_pipe = child.stdout.take();
    let reader_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = r.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let rem = LOGIN_SHELL_MAX_OUTPUT_BYTES.saturating_sub(buf.len());
                if rem == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n.min(rem)]);
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + timeout;
    let exited_ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_unix_process_group(&mut child, pid);
                    let _ = child.wait();
                    break false;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                kill_unix_process_group(&mut child, pid);
                let _ = child.wait();
                break false;
            }
        }
    };

    let stdout = reader_handle.join().unwrap_or_default();
    if exited_ok || stdout.contains(PATH_SENTINEL_END) {
        Some(stdout)
    } else {
        None
    }
}

#[cfg(unix)]
fn kill_unix_process_group(child: &mut std::process::Child, pid: u32) {
    let kill_bin = if Path::new("/bin/kill").is_file() {
        "/bin/kill"
    } else {
        "kill"
    };
    let _ = Command::new(kill_bin)
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
}

/// Parses Windows `reg.exe query <KEY> /v Path` output and expands `%VAR%` references.
pub fn parse_windows_reg_path_output(
    stdout: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !lower.starts_with("path") {
            continue;
        }
        let rest = &trimmed[4..].trim_start();
        let value = if let Some(after_type) = rest
            .strip_prefix("REG_EXPAND_SZ")
            .or_else(|| rest.strip_prefix("REG_SZ"))
            .or_else(|| rest.strip_prefix("reg_expand_sz"))
            .or_else(|| rest.strip_prefix("reg_sz"))
        {
            after_type.trim()
        } else {
            continue;
        };
        for seg in value.split(';') {
            let expanded = expand_windows_percent_vars(seg.trim().trim_matches('"'), env_lookup);
            let cleaned = expanded.trim();
            if !cleaned.is_empty() {
                out.push(PathBuf::from(cleaned));
            }
        }
    }
    out
}

/// Expands `%VAR%` placeholders using `env_lookup` (case-insensitive on Windows-style names).
pub fn expand_windows_percent_vars(
    input: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var_name = &after[..end];
            if !var_name.is_empty() {
                if let Some(val) = env_lookup(var_name) {
                    out.push_str(&val);
                } else {
                    out.push('%');
                    out.push_str(var_name);
                    out.push('%');
                }
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('%');
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(windows)]
fn query_windows_registry_path_dirs() -> Vec<PathBuf> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let reg_exe = PathBuf::from(&sys_root).join("System32").join("reg.exe");
    let keys = [
        r"HKCU\Environment",
        r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
    ];
    let env_map: HashMap<String, String> = std::env::vars()
        .map(|(k, v)| (k.to_ascii_uppercase(), v))
        .collect();
    let lookup = |name: &str| env_map.get(&name.to_ascii_uppercase()).cloned();

    let mut dirs = Vec::new();
    for key in keys {
        if let Ok(out) = Command::new(&reg_exe)
            .args(["query", key, "/v", "Path"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if out.status.success() {
                let stdout = String::from_utf8_lossy(&out.stdout);
                dirs.extend(parse_windows_reg_path_output(&stdout, &lookup));
            }
        }
    }
    dirs
}

/// Parses `/etc/paths` and `/etc/paths.d/*` (macOS `path_helper` directories).
pub fn read_etc_paths_dirs_from(etc_paths: &Path, etc_paths_d: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_file = |file: &Path| {
        if let Ok(text) = std::fs::read_to_string(file) {
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                let p = PathBuf::from(trimmed);
                if p.is_absolute() && !dirs.contains(&p) {
                    dirs.push(p);
                }
            }
        }
    };

    push_file(etc_paths);
    if let Ok(entries) = std::fs::read_dir(etc_paths_d) {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        for file in files {
            push_file(&file);
        }
    }
    dirs
}

/// Returns candidate well-known CLI & SDK binary directories for the given home directory.
///
/// Includes Homebrew, Google Cloud SDK (`gcloud` across Homebrew/Caskroom/tarball/Linux/Windows),
/// `~/.local/bin`, `~/.cargo/bin`, `~/go/bin`, Node/Bun/Volta/pnpm/nvm/fnm, mise/asdf/pyenv/rbenv,
/// Nix, MacPorts, and AI agent CLI directories.
pub fn well_known_tool_bin_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    #[cfg(not(windows))]
    {
        if let Some(h) = home {
            // User local & common CLI bins
            dirs.push(h.join(".local").join("bin"));
            dirs.push(h.join("bin"));

            // Google Cloud SDK user-space installs (tarball installer & macOS Application Support)
            dirs.push(h.join("google-cloud-sdk").join("bin"));
            dirs.push(
                h.join("Library")
                    .join("Application Support")
                    .join("google-cloud-sdk")
                    .join("bin"),
            );
            dirs.push(h.join("opt").join("google-cloud-sdk").join("bin"));

            // Language / version manager shims & package bins
            dirs.push(h.join(".cargo").join("bin"));
            dirs.push(h.join("go").join("bin"));
            dirs.push(h.join(".bun").join("bin"));
            dirs.push(h.join(".volta").join("bin"));
            dirs.push(h.join(".npm-global").join("bin"));
            if cfg!(target_os = "macos") {
                dirs.push(h.join("Library").join("pnpm"));
            } else {
                dirs.push(h.join(".local").join("share").join("pnpm"));
            }
            dirs.push(h.join(".fnm").join("aliases").join("default").join("bin"));
            dirs.push(h.join(".local").join("share").join("mise").join("shims"));
            dirs.push(h.join(".asdf").join("shims"));
            dirs.push(h.join(".pyenv").join("shims"));
            dirs.push(h.join(".rbenv").join("shims"));
            dirs.push(h.join(".jenv").join("shims"));
            dirs.push(h.join(".deno").join("bin"));
            dirs.push(h.join(".nix-profile").join("bin"));

            // AI coding agent CLIs
            dirs.push(h.join(".claude").join("local"));
            dirs.push(h.join(".opencode").join("bin"));
            dirs.push(h.join(".grok").join("bin"));
            dirs.push(h.join(".kimi-code").join("bin"));

            // Newest nvm node bin directories (up to 4)
            let nvm_versions = h.join(".nvm").join("versions").join("node");
            if let Ok(entries) = std::fs::read_dir(&nvm_versions) {
                let mut node_dirs: Vec<(String, PathBuf)> = entries
                    .flatten()
                    .filter_map(|e| {
                        let p = e.path().join("bin");
                        p.is_dir()
                            .then(|| (e.file_name().to_string_lossy().to_string(), p))
                    })
                    .collect();
                node_dirs.sort_by(|a, b| b.0.cmp(&a.0));
                for (_, bin_dir) in node_dirs.into_iter().take(4) {
                    dirs.push(bin_dir);
                }
            }
        }

        if cfg!(target_os = "macos") {
            // Homebrew (Apple Silicon + Intel)
            dirs.push(PathBuf::from("/opt/homebrew/bin"));
            dirs.push(PathBuf::from("/opt/homebrew/sbin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/usr/local/sbin"));
            // Google Cloud SDK Homebrew & Caskroom locations
            dirs.push(PathBuf::from("/opt/homebrew/share/google-cloud-sdk/bin"));
            dirs.push(PathBuf::from(
                "/opt/homebrew/Caskroom/google-cloud-sdk/latest/google-cloud-sdk/bin",
            ));
            dirs.push(PathBuf::from("/usr/local/share/google-cloud-sdk/bin"));
            dirs.push(PathBuf::from(
                "/usr/local/Caskroom/google-cloud-sdk/latest/google-cloud-sdk/bin",
            ));
            dirs.push(PathBuf::from("/usr/local/google-cloud-sdk/bin"));
            dirs.push(PathBuf::from("/Applications/google-cloud-sdk/bin"));
            // MacPorts & Nix
            dirs.push(PathBuf::from("/opt/local/bin"));
            dirs.push(PathBuf::from("/nix/var/nix/profiles/default/bin"));
            dirs.push(PathBuf::from("/run/current-system/sw/bin"));
        } else {
            // Linux standard & SDK locations
            dirs.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/usr/local/sbin"));
            dirs.push(PathBuf::from("/usr/lib/google-cloud-sdk/bin"));
            dirs.push(PathBuf::from("/usr/local/google-cloud-sdk/bin"));
            dirs.push(PathBuf::from("/opt/google-cloud-sdk/bin"));
            dirs.push(PathBuf::from("/snap/bin"));
            dirs.push(PathBuf::from("/nix/var/nix/profiles/default/bin"));
        }

        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/bin"));
        dirs.push(PathBuf::from("/usr/sbin"));
        dirs.push(PathBuf::from("/sbin"));
    }

    #[cfg(windows)]
    {
        if let Some(h) = home {
            dirs.push(h.join(".local").join("bin"));
            dirs.push(h.join(".cargo").join("bin"));
            dirs.push(h.join("go").join("bin"));
            dirs.push(h.join(".bun").join("bin"));
            dirs.push(h.join(".grok").join("bin"));
            dirs.push(h.join(".opencode").join("bin"));
            dirs.push(h.join(".kimi-code").join("bin"));
            dirs.push(h.join("google-cloud-sdk").join("bin"));
        }
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|s| !s.is_empty()) {
            dirs.push(PathBuf::from(appdata).join("npm"));
        }
        if let Some(la) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
            let la = PathBuf::from(la);
            dirs.push(la.join("Google").join("Cloud SDK").join("google-cloud-sdk").join("bin"));
            dirs.push(la.join("Programs").join("OpenAI").join("Codex").join("bin"));
            dirs.push(la.join("Microsoft").join("WinGet").join("Links"));
            dirs.push(la.join("pnpm"));
            dirs.push(la.join("cursor-agent"));
        }
        for pf_key in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(pf) = std::env::var_os(pf_key).filter(|s| !s.is_empty()) {
                dirs.push(
                    PathBuf::from(pf)
                        .join("Google")
                        .join("Cloud SDK")
                        .join("google-cloud-sdk")
                        .join("bin"),
                );
            }
        }
    }

    dirs
}

/// Deduplicates and merges `PATH` directory layers in strict priority order:
/// 1. Login shell `PATH` (user's exact profile precedence)
/// 2. Current process `PATH`
/// 3. OS system path tables (`/etc/paths(.d)` on macOS, Registry on Windows)
/// 4. Existing well-known CLI/SDK directories (only included when `is_dir()` on disk)
/// 5. Extra caller-supplied directories (e.g., `dirname(executable)` or managed runtime bin dirs)
pub fn merge_search_dirs(
    login_dirs: &[PathBuf],
    process_dirs: &[PathBuf],
    os_table_dirs: &[PathBuf],
    fallback_dirs: &[PathBuf],
    extra_dirs: &[PathBuf],
    only_existing_fallbacks: bool,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push = |dir: &Path| {
        if dir.as_os_str().is_empty() {
            return;
        }
        let key = normalize_dir_dedup_key(dir);
        if !key.is_empty() && seen.insert(key) {
            out.push(dir.to_path_buf());
        }
    };

    for dir in login_dirs {
        if dir.is_absolute() {
            push(dir);
        }
    }
    for dir in process_dirs {
        push(dir);
    }
    for dir in os_table_dirs {
        if !only_existing_fallbacks || dir.is_dir() {
            push(dir);
        }
    }
    for dir in fallback_dirs {
        if !only_existing_fallbacks || dir.is_dir() {
            push(dir);
        }
    }
    for dir in extra_dirs {
        push(dir);
    }

    out
}

fn normalize_dir_dedup_key(dir: &Path) -> String {
    let raw = dir.to_string_lossy();
    let trimmed = raw.trim();
    if cfg!(windows) {
        trimmed.trim_end_matches(['\\', '/']).to_ascii_lowercase()
    } else if trimmed == "/" {
        "/".to_string()
    } else {
        trimmed.trim_end_matches('/').to_string()
    }
}

/// Returns the fully hydrated, deduplicated executable search directory list for this machine.
pub fn resolved_search_dirs() -> Vec<PathBuf> {
    resolved_search_dirs_with_extra(&[])
}

/// Returns the fully hydrated search directory list plus optional `extra_dirs`.
pub fn resolved_search_dirs_with_extra(extra_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let snapshot = cached_login_shell_snapshot();
    let process_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();

    #[cfg(target_os = "macos")]
    let os_table_dirs = read_etc_paths_dirs_from(Path::new("/etc/paths"), Path::new("/etc/paths.d"));
    #[cfg(not(target_os = "macos"))]
    let os_table_dirs: Vec<PathBuf> = Vec::new();

    let home = user_home_dir();
    let fallback_dirs = well_known_tool_bin_dirs(home.as_deref());

    merge_search_dirs(
        &snapshot.path_dirs,
        &process_dirs,
        &os_table_dirs,
        &fallback_dirs,
        extra_dirs,
        true,
    )
}

/// Builds the merged `PATH` value as an `OsString`, optionally ensuring `executable_hint`'s parent
/// directory and any `extra_dirs` are included.
pub fn resolved_launch_path_os(
    executable_hint: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> Option<OsString> {
    let mut extras = extra_dirs.to_vec();
    if let Some(parent) = executable_hint.and_then(|p| p.parent()) {
        if parent.is_absolute() && !extras.iter().any(|d| d == parent) {
            extras.push(parent.to_path_buf());
        }
    }
    let dirs = resolved_search_dirs_with_extra(&extras);
    if dirs.is_empty() {
        return None;
    }
    std::env::join_paths(&dirs).ok()
}

/// Builds the merged `PATH` value as a UTF-8 `String` (suitable for env maps and Codex config).
pub fn resolved_launch_path_string(
    executable_hint: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> String {
    resolved_launch_path_os(executable_hint, extra_dirs)
        .map(|s| s.to_string_lossy().into_owned())
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default()
}

/// Returns `(key, value)` environment overrides to apply to spawned local processes:
/// - Always sets `PATH` to the fully hydrated launch path.
/// - Fills in any missing CLI/cloud/toolchain/proxy environment variables captured from the user's
///   login shell (without overwriting variables already explicitly present in the current process).
pub fn launch_env_pairs(
    executable_hint: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> Vec<(String, OsString)> {
    let mut pairs = Vec::new();
    let snapshot = cached_login_shell_snapshot();
    for (k, v) in snapshot.env_vars {
        if k.eq_ignore_ascii_case("PATH") {
            continue;
        }
        if std::env::var_os(&k).is_none() {
            pairs.push((k, OsString::from(v)));
        }
    }
    if let Some(path_os) = resolved_launch_path_os(executable_hint, extra_dirs) {
        pairs.push(("PATH".to_string(), path_os));
    }
    pairs
}

/// Looks up an environment variable first in the current process environment, then in the cached
/// login shell snapshot (useful for MCP `env_passthrough` on GUI-launched macOS apps).
pub fn resolve_env_var(key: &str) -> Option<String> {
    if let Ok(val) = std::env::var(key) {
        return Some(val);
    }
    if key.eq_ignore_ascii_case("PATH") {
        let p = resolved_launch_path_string(None, &[]);
        return (!p.is_empty()).then_some(p);
    }
    cached_login_shell_snapshot().env_vars.get(key).cloned()
}

/// Applies the hydrated launch `PATH` and login-shell CLI environment variables onto a
/// `std::process::Command`.
pub fn apply_launch_env_to_std_command(
    cmd: &mut Command,
    executable_hint: Option<&Path>,
    extra_dirs: &[PathBuf],
) {
    for (k, v) in launch_env_pairs(executable_hint, extra_dirs) {
        cmd.env(k, v);
    }
}

/// Returns `true` if `path` exists, is a file, and is executable (on Unix checks mode bits).
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolves an executable name or path (`gcloud`, `gh`, `op`, `codex`, `~/bin/foo`, etc.)
/// against the fully hydrated search directories.
pub fn resolve_executable(program: &str) -> Option<PathBuf> {
    resolve_executable_in_dirs(program, &resolved_search_dirs())
}

/// Resolves an executable name or path against an explicit directory list.
pub fn resolve_executable_in_dirs(program: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let trimmed = program.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }

    let expanded = expand_leading_tilde(trimmed);
    if expanded.is_absolute() || trimmed.contains('/') || trimmed.contains('\\') {
        return is_executable_file(&expanded).then_some(expanded);
    }

    let candidates = platform_executable_names(trimmed);
    for dir in dirs {
        for cand in &candidates {
            let full = dir.join(cand);
            if is_executable_file(&full) {
                return Some(full);
            }
        }
    }
    None
}

fn platform_executable_names(name: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".exe")
            || lower.ends_with(".cmd")
            || lower.ends_with(".bat")
            || lower.ends_with(".com")
        {
            vec![name.to_string()]
        } else {
            vec![
                format!("{name}.exe"),
                format!("{name}.cmd"),
                format!("{name}.bat"),
                format!("{name}.com"),
                name.to_string(),
            ]
        }
    }
    #[cfg(not(windows))]
    {
        vec![name.to_string()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_sentinel_capture_ignores_zshrc_banners_and_extracts_path_and_cli_env() {
        let noisy_stdout = "\
Welcome to zsh / Powerlevel10k warning\n\
Last login: Mon Nov 30 23:28:00 on ttys001\n\
__FABUSHI_PATH_START__/Users/alice/google-cloud-sdk/bin:/opt/homebrew/bin:/usr/bin:/bin__FABUSHI_PATH_END__\n\
__FABUSHI_ENV_START__\n\
CLOUDSDK_PYTHON=/opt/homebrew/bin/python3\n\
CLOUDSDK_CORE_PROJECT=project-07a836a9-9c7f-46b5-82b\n\
GOOGLE_APPLICATION_CREDENTIALS=/Users/alice/.config/gcloud/adc.json\n\
HOMEBREW_PREFIX=/opt/homebrew\n\
HTTPS_PROXY=http://127.0.0.1:7890\n\
SHLVL=2\n\
TMUX_PANE=%1\n\
ELECTRON_RUN_AS_NODE=1\n\
OPENBOT_DEV_PROFILE=dev\n\
BASH_FUNC_foo%%=() { echo hi; }\n\
__FABUSHI_ENV_END__\n\
trailing banner line\n";

        let snap = parse_sentinel_shell_capture(noisy_stdout);
        assert_eq!(
            snap.path_dirs,
            vec![
                PathBuf::from("/Users/alice/google-cloud-sdk/bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin"),
            ]
        );
        assert_eq!(
            snap.env_vars.get("CLOUDSDK_PYTHON").map(String::as_str),
            Some("/opt/homebrew/bin/python3")
        );
        assert_eq!(
            snap.env_vars.get("CLOUDSDK_CORE_PROJECT").map(String::as_str),
            Some("project-07a836a9-9c7f-46b5-82b")
        );
        assert_eq!(
            snap.env_vars
                .get("GOOGLE_APPLICATION_CREDENTIALS")
                .map(String::as_str),
            Some("/Users/alice/.config/gcloud/adc.json")
        );
        assert_eq!(
            snap.env_vars.get("HOMEBREW_PREFIX").map(String::as_str),
            Some("/opt/homebrew")
        );
        assert_eq!(
            snap.env_vars.get("HTTPS_PROXY").map(String::as_str),
            Some("http://127.0.0.1:7890")
        );
        // Ephemeral session and internal Electron/dev vars must never leak through
        assert!(!snap.env_vars.contains_key("SHLVL"));
        assert!(!snap.env_vars.contains_key("TMUX_PANE"));
        assert!(!snap.env_vars.contains_key("ELECTRON_RUN_AS_NODE"));
        assert!(!snap.env_vars.contains_key("OPENBOT_DEV_PROFILE"));
    }

    #[test]
    fn merge_search_dirs_preserves_login_priority_and_deduplicates() {
        let login = vec![
            PathBuf::from("/Users/alice/google-cloud-sdk/bin"),
            PathBuf::from("/opt/homebrew/bin"),
        ];
        let process = vec![PathBuf::from("/usr/bin"), PathBuf::from("/opt/homebrew/bin/")];
        let os_table = vec![PathBuf::from("/usr/local/bin"), PathBuf::from("/usr/bin")];
        let fallback = vec![
            PathBuf::from("/opt/homebrew/share/google-cloud-sdk/bin"),
            PathBuf::from("/bin"),
        ];
        let extra = vec![PathBuf::from("/custom/cli/bin")];

        let merged = merge_search_dirs(&login, &process, &os_table, &fallback, &extra, false);
        assert_eq!(
            merged,
            vec![
                PathBuf::from("/Users/alice/google-cloud-sdk/bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/usr/local/bin"),
                PathBuf::from("/opt/homebrew/share/google-cloud-sdk/bin"),
                PathBuf::from("/bin"),
                PathBuf::from("/custom/cli/bin"),
            ]
        );
    }

    #[test]
    fn expand_leading_tilde_handles_home_and_subpaths() {
        let home = Path::new("/Users/alice");
        assert_eq!(
            expand_leading_tilde_with_home("~", Some(home)),
            PathBuf::from("/Users/alice")
        );
        assert_eq!(
            expand_leading_tilde_with_home("~/.config/gcloud", Some(home)),
            PathBuf::from("/Users/alice/.config/gcloud")
        );
        assert_eq!(
            expand_leading_tilde_with_home("/opt/homebrew/bin/gcloud", Some(home)),
            PathBuf::from("/opt/homebrew/bin/gcloud")
        );
    }

    #[test]
    fn read_etc_paths_and_paths_d_merges_in_order() {
        let tmp = std::env::temp_dir().join(format!(
            "fabushi_etc_paths_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let etc_paths = tmp.join("paths");
        let etc_paths_d = tmp.join("paths.d");
        std::fs::create_dir_all(&etc_paths_d).unwrap();
        std::fs::write(&etc_paths, "/usr/local/bin\n# comment\n/usr/bin\n").unwrap();
        std::fs::write(
            etc_paths_d.join("10-gcloud"),
            "/opt/homebrew/share/google-cloud-sdk/bin\n/usr/local/bin\n",
        )
        .unwrap();

        let dirs = read_etc_paths_dirs_from(&etc_paths, &etc_paths_d);
        assert_eq!(
            dirs,
            vec![
                PathBuf::from("/usr/local/bin"),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/opt/homebrew/share/google-cloud-sdk/bin"),
            ]
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_windows_registry_path_expands_percent_variables() {
        let output = "\n\
HKEY_CURRENT_USER\\Environment\n\
    Path    REG_EXPAND_SZ    %LOCALAPPDATA%\\Google\\Cloud SDK\\google-cloud-sdk\\bin;%USERPROFILE%\\.local\\bin\n";
        let dirs = parse_windows_reg_path_output(output, &|name| match name {
            "LOCALAPPDATA" => Some(r"C:\Users\Alice\AppData\Local".into()),
            "USERPROFILE" => Some(r"C:\Users\Alice".into()),
            _ => None,
        });
        assert_eq!(
            dirs,
            vec![
                PathBuf::from(r"C:\Users\Alice\AppData\Local\Google\Cloud SDK\google-cloud-sdk\bin"),
                PathBuf::from(r"C:\Users\Alice\.local\bin"),
            ]
        );
    }

    #[test]
    fn well_known_tool_dirs_include_google_cloud_sdk_locations() {
        let home = Path::new("/Users/alice");
        let dirs = well_known_tool_bin_dirs(Some(home));
        assert!(dirs.contains(&home.join("google-cloud-sdk").join("bin")));
    }

    #[test]
    fn resolve_executable_in_dirs_finds_mock_gcloud() {
        let tmp = std::env::temp_dir().join(format!(
            "fabushi_gcloud_probe_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let gcloud_bin = tmp.join("google-cloud-sdk").join("bin");
        std::fs::create_dir_all(&gcloud_bin).unwrap();
        let gcloud_file = gcloud_bin.join(if cfg!(windows) { "gcloud.cmd" } else { "gcloud" });
        std::fs::write(&gcloud_file, "#!/bin/sh\necho gcloud-ok\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&gcloud_file).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&gcloud_file, perms).unwrap();
        }

        let found = resolve_executable_in_dirs("gcloud", &[gcloud_bin.clone()]);
        assert_eq!(found, Some(gcloud_file));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn login_shell_probe_candidates_prefers_interactive_login_then_non_interactive_fallback() {
        let mac_cands = login_shell_probe_candidates("/bin/zsh", true);
        assert!(mac_cands.len() >= 2);
        assert_eq!(mac_cands[0].0, "/bin/zsh");
        assert_eq!(mac_cands[0].1[0], "-lic");
        assert_eq!(mac_cands[1].0, "/bin/zsh");
        assert_eq!(mac_cands[1].1[0], "-lc");

        let sh_cands = login_shell_probe_candidates("/bin/sh", false);
        assert_eq!(sh_cands[0].0, "/bin/sh");
        assert_eq!(sh_cands[0].1[0], "-lc");
    }
}
