//! Command-line & environment configuration parser for `fabushi-remote-daemon` / `fabushi-guestd`.
//!
//! Preserves 100% of existing local IPC daemon flags (`--socket`, `--daemon`, `--agent`,
//! `--embedded`, `--host-bundle-id`, `--status`, `--version`) while adding guest bootstrap flags
//! (`--guest-mode`, `--listen`, `--token`, `--workspace-dir`, `--no-ipc`) for local Lume VMs,
//! Docker/Podman(gVisor) containers, and Tailnet remote hosts.

use crate::auth::{
    DEFAULT_GUEST_LISTEN_ADDR, GUESTD_LISTEN_ENV, GUESTD_MODE_ENV, GUESTD_TOKEN_ENV,
    GUESTD_WORKSPACE_ENV, validate_guest_listen_config,
};
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonRunMode {
    Daemon,
    Agent,
    Foreground,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonCliConfig {
    pub socket_override: Option<PathBuf>,
    pub mode: DaemonRunMode,
    pub status_only: bool,
    pub embedded: bool,
    pub host_bundle_id: Option<String>,
    /// Enables the `fabushi-guestd` HTTP + ticketed WebSocket `/media` server.
    pub guest_mode: bool,
    /// Listen address for the guest HTTP + WS server (defaults to `127.0.0.1:3211` in guest mode).
    pub listen_addr: Option<SocketAddr>,
    /// Optional Bearer authentication token (mandatory when `listen_addr` is non-loopback).
    pub guest_token: Option<String>,
    /// Canonical safe root for bounded file upload/download and Consented Session Teleport.
    pub workspace_dir: Option<PathBuf>,
    /// Disables local Unix Domain Socket / Named Pipe IPC server when running standalone guestd.
    pub disable_local_ipc: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DaemonEnvInputs {
    pub embedded: Option<String>,
    pub host_bundle_id: Option<String>,
    pub guest_mode: Option<String>,
    pub guest_listen: Option<String>,
    pub guest_token: Option<String>,
    pub guest_workspace: Option<String>,
}

impl DaemonEnvInputs {
    pub fn from_process_env() -> Self {
        Self {
            embedded: std::env::var("FABUSHI_REMOTE_DAEMON_EMBEDDED").ok(),
            host_bundle_id: std::env::var("FABUSHI_REMOTE_DAEMON_HOST_BUNDLE_ID").ok(),
            guest_mode: std::env::var(GUESTD_MODE_ENV).ok(),
            guest_listen: std::env::var(GUESTD_LISTEN_ENV).ok(),
            guest_token: std::env::var(GUESTD_TOKEN_ENV).ok(),
            guest_workspace: std::env::var(GUESTD_WORKSPACE_ENV).ok(),
        }
    }
}

pub fn env_flag_truthy(raw: Option<&str>) -> bool {
    raw.map(str::trim)
        .map(|s| {
            s.eq_ignore_ascii_case("1")
                || s.eq_ignore_ascii_case("true")
                || s.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false)
}

fn parse_socket_addr_flag(raw: &str, flag: &str) -> Result<SocketAddr, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{flag} address must not be empty"));
    }
    trimmed.parse::<SocketAddr>().map_err(|err| {
        format!(
            "invalid {flag} socket address '{trimmed}': {err} (expected IP:PORT such as {DEFAULT_GUEST_LISTEN_ADDR})"
        )
    })
}

/// Parses CLI arguments and environment inputs with fail-closed validation.
pub fn parse_daemon_cli_args_with_env(
    args: &[String],
    env: &DaemonEnvInputs,
) -> Result<DaemonCliConfig, String> {
    let mut socket_override: Option<PathBuf> = None;
    let mut mode = DaemonRunMode::Foreground;
    let mut status_only = false;
    let mut embedded = env_flag_truthy(env.embedded.as_deref());
    let mut host_bundle_id = env
        .host_bundle_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let mut guest_mode = env_flag_truthy(env.guest_mode.as_deref());
    let mut listen_raw: Option<String> = env
        .guest_listen
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let mut guest_token: Option<String> = env
        .guest_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let mut workspace_dir: Option<PathBuf> = env
        .guest_workspace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let mut explicit_no_ipc = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--socket" => {
                let Some(path) = args.get(i + 1) else {
                    return Err("--socket requires a path argument".to_string());
                };
                if path.trim().is_empty() {
                    return Err("--socket path must not be empty".to_string());
                }
                socket_override = Some(PathBuf::from(path));
                i += 2;
            }
            "--daemon" => {
                mode = DaemonRunMode::Daemon;
                i += 1;
            }
            "--agent" => {
                mode = DaemonRunMode::Agent;
                i += 1;
            }
            "--status" => {
                status_only = true;
                i += 1;
            }
            "--embedded" => {
                embedded = true;
                i += 1;
            }
            "--host-bundle-id" => {
                let Some(bundle) = args.get(i + 1) else {
                    return Err(
                        "--host-bundle-id requires a bundle identifier argument".to_string()
                    );
                };
                let trimmed = bundle.trim();
                if trimmed.is_empty() {
                    return Err("--host-bundle-id must not be empty".to_string());
                }
                host_bundle_id = Some(trimmed.to_string());
                i += 2;
            }
            "--guest-mode" => {
                guest_mode = true;
                i += 1;
            }
            "--listen" => {
                let Some(addr) = args.get(i + 1) else {
                    return Err("--listen requires an IP:PORT argument".to_string());
                };
                listen_raw = Some(addr.clone());
                guest_mode = true;
                i += 2;
            }
            "--token" => {
                let Some(tok) = args.get(i + 1) else {
                    return Err("--token requires a non-empty secret argument".to_string());
                };
                let trimmed = tok.trim();
                if trimmed.is_empty() {
                    return Err("--token must not be empty".to_string());
                }
                guest_token = Some(trimmed.to_string());
                i += 2;
            }
            "--workspace-dir" => {
                let Some(dir) = args.get(i + 1) else {
                    return Err("--workspace-dir requires a directory path argument".to_string());
                };
                if dir.trim().is_empty() {
                    return Err("--workspace-dir must not be empty".to_string());
                }
                workspace_dir = Some(PathBuf::from(dir));
                i += 2;
            }
            "--no-ipc" => {
                explicit_no_ipc = true;
                i += 1;
            }
            other => {
                return Err(format!(
                    "unrecognized flag '{other}'; supported flags: --socket <path>, --daemon, --agent, --embedded, --host-bundle-id <id>, --guest-mode, --listen <ip:port>, --token <secret>, --workspace-dir <path>, --no-ipc, --status, --version"
                ));
            }
        }
    }

    let listen_addr = if guest_mode {
        let raw = listen_raw
            .as_deref()
            .unwrap_or(DEFAULT_GUEST_LISTEN_ADDR);
        let addr = parse_socket_addr_flag(raw, "--listen")?;
        // Fail closed immediately on non-loopback listen without a Bearer token.
        guest_token = validate_guest_listen_config(addr, guest_token.as_deref())?;
        Some(addr)
    } else if let Some(ref raw) = listen_raw {
        let addr = parse_socket_addr_flag(raw, "--listen")?;
        guest_token = validate_guest_listen_config(addr, guest_token.as_deref())?;
        guest_mode = true;
        Some(addr)
    } else {
        None
    };

    // In standalone `--guest-mode` (e.g. inside Docker/Podman/Lume VM containers), skip local UDS
    // IPC binding unless `--socket` was explicitly provided.
    let disable_local_ipc = explicit_no_ipc || (guest_mode && socket_override.is_none());

    Ok(DaemonCliConfig {
        socket_override,
        mode,
        status_only,
        embedded,
        host_bundle_id,
        guest_mode,
        listen_addr,
        guest_token,
        workspace_dir,
        disable_local_ipc,
    })
}

/// Backwards-compatible wrapper preserving the existing CLI parser signature.
pub fn parse_daemon_cli_args(
    args: &[String],
    env_embedded: Option<&str>,
    env_host_bundle_id: Option<&str>,
) -> Result<DaemonCliConfig, String> {
    parse_daemon_cli_args_with_env(
        args,
        &DaemonEnvInputs {
            embedded: env_embedded.map(ToString::to_string),
            host_bundle_id: env_host_bundle_id.map(ToString::to_string),
            ..Default::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_mode_defaults_to_loopback_3211_and_disables_uds_unless_socket_set() {
        let args = vec![
            "fabushi-remote-daemon".into(),
            "--guest-mode".into(),
        ];
        let cfg = parse_daemon_cli_args_with_env(&args, &DaemonEnvInputs::default())
            .expect("guest mode parses");
        assert!(cfg.guest_mode);
        assert_eq!(
            cfg.listen_addr,
            Some("127.0.0.1:3211".parse().unwrap())
        );
        assert!(cfg.disable_local_ipc);
        assert!(cfg.guest_token.is_none());
    }

    #[test]
    fn guest_mode_picks_up_env_token_and_custom_listen() {
        let args = vec![
            "fabushi-remote-daemon".into(),
            "--guest-mode".into(),
            "--listen".into(),
            "0.0.0.0:3999".into(),
        ];
        let env = DaemonEnvInputs {
            guest_token: Some("tailnet-token-secret-999".into()),
            ..Default::default()
        };
        let cfg = parse_daemon_cli_args_with_env(&args, &env).expect("non-loopback with token");
        assert!(cfg.guest_mode);
        assert_eq!(cfg.listen_addr, Some("0.0.0.0:3999".parse().unwrap()));
        assert_eq!(cfg.guest_token.as_deref(), Some("tailnet-token-secret-999"));
    }

    #[test]
    fn non_loopback_listen_without_token_fails_closed() {
        let args = vec![
            "fabushi-remote-daemon".into(),
            "--guest-mode".into(),
            "--listen".into(),
            "0.0.0.0:3211".into(),
        ];
        let err = parse_daemon_cli_args_with_env(&args, &DaemonEnvInputs::default())
            .expect_err("non-loopback without token must fail closed");
        assert!(err.contains("non-loopback"));
    }
}
