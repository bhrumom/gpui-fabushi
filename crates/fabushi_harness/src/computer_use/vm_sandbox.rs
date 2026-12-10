//! Daemon-agnostic Local VM & Container Sandbox provider (`LocalSandboxManager`).
//!
//! Supports Apple Silicon `lume` VMs (macOS & Linux guests) and Docker / Podman containers
//! (with optional gVisor `runsc` runtime) without depending on `cua-spacesd` or any FSL/AGPL
//! software.
//!
//! Security & reliability invariants:
//! - Strict sandbox name validation (`^[a-z0-9][a-z0-9_-]{0,62}$`) and env-key validation
//!   against `FORBIDDEN_SANDBOX_ENV_KEYS` and internal Fabushi secret prefixes.
//! - 100% shell-free argv construction (never routes user inputs through `sh -c`).
//! - Port mappings bind strictly to `127.0.0.1` loopback.
//! - Readiness probes (`TcpPort` / `HttpGet`) and local daemon HTTP URLs enforce loopback-only
//!   targets, no redirects, and bounded streaming body reads.
//! - Supervised child execution uses Unix `process_group(0)` + `kill_on_drop(true)` + `killpg`
//!   on timeout + bounded stdout/stderr collection + minimal whitelisted environment.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use super::sandbox_guest::SandboxGuestTokenStore;
use super::vm_sandbox_runtime::{
    parse_container_list_json_impl, parse_lume_list_json_impl, run_supervised_cli,
    verify_loopback_http_probe, verify_loopback_tcp_probe,
};
use crate::engine::p0::bounded_diag_snippet;
use crate::mcp::resolve_cli_binary;
use crate::security::policy::SafeHttpPolicy;

/// Default per-CLI command timeout for sandbox lifecycle operations (60 seconds).
pub const DEFAULT_SANDBOX_CMD_TIMEOUT_MS: u64 = 60_000;
/// Maximum allowed timeout for a single readiness probe (120 seconds).
pub const MAX_READINESS_TIMEOUT_MS: u64 = 120_000;

/// Environment variable names forbidden inside [`LocalSandboxSpec::env`] (matching
/// `crate::security::sandbox::FORBIDDEN_EXTRA_ENV_KEYS`).
pub const FORBIDDEN_SANDBOX_ENV_KEYS: &[&str] = &[
    "HOME", "USERPROFILE", "TMPDIR", "TEMP", "TMP", "LD_PRELOAD", "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES", "DYLD_LIBRARY_PATH",
];

const BLOCKED_SANDBOX_ENV_PREFIXES: &[&str] = &[
    "FABUSHI_", "ORCA_", "GPUI_TELEGRAM_", "GPUI_TG_",
];

/// Supported local VM or container isolation runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxRuntimeKind {
    LumeMacOs,
    LumeLinux,
    DockerContainer,
    PodmanContainer,
}

impl SandboxRuntimeKind {
    pub fn binary_name(self) -> &'static str {
        match self {
            Self::LumeMacOs | Self::LumeLinux => "lume",
            Self::DockerContainer => "docker",
            Self::PodmanContainer => "podman",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::LumeMacOs => "lume_macos",
            Self::LumeLinux => "lume_linux",
            Self::DockerContainer => "docker_container",
            Self::PodmanContainer => "podman_container",
        }
    }
}

impl fmt::Display for SandboxRuntimeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Loopback-only readiness probe verifying that a newly started local sandbox is responsive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SandboxReadinessProbe {
    TcpPort {
        port: u16,
        timeout_ms: u64,
    },
    HttpGet {
        port: u16,
        path: String,
        expected_status: u16,
        timeout_ms: u64,
    },
}

impl SandboxReadinessProbe {
    /// Validates probe parameters and guarantees strictly loopback `127.0.0.1` targeting.
    pub fn validate(&self) -> Result<(), SandboxError> {
        match self {
            Self::TcpPort { port, timeout_ms } => {
                if *port == 0 {
                    return Err(SandboxError::InvalidProbe(
                        "TCP readiness probe port must be non-zero (1..=65535)".to_string(),
                    ));
                }
                if *timeout_ms == 0 || *timeout_ms > MAX_READINESS_TIMEOUT_MS {
                    return Err(SandboxError::InvalidProbe(format!(
                        "TCP readiness probe timeout_ms ({timeout_ms}) must be in 1..={}",
                        MAX_READINESS_TIMEOUT_MS
                    )));
                }
                Ok(())
            }
            Self::HttpGet {
                port,
                path,
                expected_status,
                timeout_ms,
            } => {
                if *port == 0 {
                    return Err(SandboxError::InvalidProbe(
                        "HTTP readiness probe port must be non-zero (1..=65535)".to_string(),
                    ));
                }
                if *timeout_ms == 0 || *timeout_ms > MAX_READINESS_TIMEOUT_MS {
                    return Err(SandboxError::InvalidProbe(format!(
                        "HTTP readiness probe timeout_ms ({timeout_ms}) must be in 1..={}",
                        MAX_READINESS_TIMEOUT_MS
                    )));
                }
                if !(100..=599).contains(expected_status) {
                    return Err(SandboxError::InvalidProbe(format!(
                        "HTTP readiness probe expected_status ({expected_status}) must be 100..=599"
                    )));
                }
                let _ = Self::build_loopback_http_url(*port, path)?;
                Ok(())
            }
        }
    }

    /// Constructs and validates a strict `http://127.0.0.1:<port><path>` URL.
    pub fn build_loopback_http_url(port: u16, path: &str) -> Result<Url, SandboxError> {
        if port == 0 {
            return Err(SandboxError::InvalidProbe(
                "HTTP probe port must be non-zero".to_string(),
            ));
        }
        if !path.starts_with('/') || path.starts_with("//") {
            return Err(SandboxError::InvalidProbe(format!(
                "HTTP readiness probe path `{path}` must start with a single `/`"
            )));
        }
        if path.contains("://")
            || path.contains('@')
            || path.contains('\\')
            || path.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(SandboxError::InvalidProbe(format!(
                "HTTP readiness probe path `{path}` contains forbidden authority/control characters"
            )));
        }
        let raw = format!("http://127.0.0.1:{port}{path}");
        let url = validate_local_daemon_url(&raw)?;
        if url.host_str() != Some("127.0.0.1") || url.port() != Some(port) {
            return Err(SandboxError::NonLoopbackEndpoint { url: raw });
        }
        Ok(url)
    }
}

/// Validates an HTTP URL directed to a local sandbox daemon (such as `lume serve` or a local
/// readiness endpoint), strictly requiring loopback (`127.0.0.1`, `[::1]`, or `localhost`),
/// no embedded credentials, and rejecting RFC1918 LAN, IMDS, alternate IPv4 encodings, and
/// public internet hosts.
pub fn validate_local_daemon_url(raw_url: &str) -> Result<Url, SandboxError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || SafeHttpPolicy::validate_url_syntax(trimmed).is_ok()
    {
        return Err(SandboxError::NonLoopbackEndpoint {
            url: trimmed.to_string(),
        });
    }

    let url = Url::parse(trimmed).map_err(|_| SandboxError::NonLoopbackEndpoint {
        url: trimmed.to_string(),
    })?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(SandboxError::NonLoopbackEndpoint {
            url: trimmed.to_string(),
        });
    }

    // Inspect raw authority BEFORE `url` IPv4 normalization so obfuscated forms like
    // `0x7f000001`, `2130706433`, or `127.1` are explicitly rejected.
    let after_scheme = trimmed.split_once("://").map(|(_, r)| r).unwrap_or("");
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let raw_host = if authority.starts_with('[') {
        authority
            .split_once(']')
            .map(|(inside, _)| format!("{inside}]"))
            .unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or("").to_string()
    };

    let raw_lower = raw_host.to_ascii_lowercase();
    let parsed_host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if !matches!(raw_lower.as_str(), "127.0.0.1" | "[::1]" | "localhost")
        || !matches!(parsed_host.as_str(), "127.0.0.1" | "[::1]" | "localhost")
    {
        return Err(SandboxError::NonLoopbackEndpoint {
            url: trimmed.to_string(),
        });
    }

    let bare = parsed_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&parsed_host);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        if !ip.is_loopback() || browser_policy::is_public_ip(ip) {
            return Err(SandboxError::NonLoopbackEndpoint {
                url: trimmed.to_string(),
            });
        }
    }
    Ok(url)
}

/// Validates a sandbox name strictly against `^[a-z0-9][a-z0-9_-]{0,62}$`.
pub fn validate_sandbox_name(name: &str) -> Result<(), SandboxError> {
    if name.is_empty() || name.len() > 63 {
        return Err(SandboxError::InvalidSpec(format!(
            "sandbox name `{name}` must be 1..=63 characters matching `^[a-z0-9][a-z0-9_-]{{0,62}}$`"
        )));
    }
    let bytes = name.as_bytes();
    let first_ok = bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit();
    let rest_ok = bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-');
    if !first_ok || !rest_ok {
        return Err(SandboxError::InvalidSpec(format!(
            "sandbox name `{name}` must match `^[a-z0-9][a-z0-9_-]{{0,62}}$`"
        )));
    }
    Ok(())
}

/// Validates sandbox environment variable keys and values against forbidden overrides and POSIX rules.
pub fn validate_sandbox_env(env: &BTreeMap<String, String>) -> Result<(), SandboxError> {
    for (key, val) in env {
        let valid_posix = !key.is_empty()
            && !key.starts_with(|c: char| c.is_ascii_digit())
            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !valid_posix {
            return Err(SandboxError::InvalidSpec(format!(
                "invalid sandbox env key `{key}` (expected POSIX `^[A-Za-z_][A-Za-z0-9_]*$`)"
            )));
        }
        if FORBIDDEN_SANDBOX_ENV_KEYS
            .iter()
            .any(|blocked| key.eq_ignore_ascii_case(blocked))
            || BLOCKED_SANDBOX_ENV_PREFIXES
                .iter()
                .any(|prefix| key.to_ascii_uppercase().starts_with(prefix))
        {
            return Err(SandboxError::ForbiddenEnvKey { key: key.clone() });
        }
        if val.contains('\0') {
            return Err(SandboxError::InvalidSpec(format!(
                "sandbox env value for `{key}` contains embedded NUL byte"
            )));
        }
    }
    Ok(())
}

/// Declarative specification for creating and launching a local VM or container sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSandboxSpec {
    pub name: String,
    pub runtime: SandboxRuntimeKind,
    pub image: String,
    pub cpu_cores: u8,
    pub memory_mb: u32,
    pub disk_gb: u32,
    #[serde(default)]
    pub ports: Vec<(u16, u16)>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub use_gvisor_if_available: bool,
    #[serde(default)]
    pub readiness_probes: Vec<SandboxReadinessProbe>,
}

impl LocalSandboxSpec {
    /// Validates every field of the sandbox spec fail-closed before constructing argv.
    pub fn validate(&self) -> Result<(), SandboxError> {
        validate_sandbox_name(&self.name)?;
        let image_trim = self.image.trim();
        if image_trim.is_empty()
            || image_trim.len() > 256
            || image_trim.starts_with('-')
            || image_trim.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(SandboxError::InvalidSpec(format!(
                "invalid sandbox image `{}` (must be non-empty, <=256 chars, no whitespace/control chars or leading `-`)",
                self.image
            )));
        }
        if self.cpu_cores == 0 || self.cpu_cores > 64 {
            return Err(SandboxError::InvalidSpec(format!(
                "cpu_cores ({}) must be in 1..=64",
                self.cpu_cores
            )));
        }
        if self.memory_mb < 256 || self.memory_mb > 262_144 {
            return Err(SandboxError::InvalidSpec(format!(
                "memory_mb ({}) must be in 256..=262144",
                self.memory_mb
            )));
        }
        if self.disk_gb == 0 || self.disk_gb > 4096 {
            return Err(SandboxError::InvalidSpec(format!(
                "disk_gb ({}) must be in 1..=4096",
                self.disk_gb
            )));
        }
        let mut seen_host_ports = HashSet::new();
        for &(host_port, guest_port) in &self.ports {
            if host_port == 0 || guest_port == 0 {
                return Err(SandboxError::InvalidSpec(
                    "port mappings must use non-zero host and guest ports".to_string(),
                ));
            }
            if !seen_host_ports.insert(host_port) {
                return Err(SandboxError::InvalidSpec(format!(
                    "duplicate host port mapping `{host_port}`"
                )));
            }
        }
        validate_sandbox_env(&self.env)?;
        for probe in &self.readiness_probes {
            probe.validate()?;
        }
        Ok(())
    }
}

/// Lifecycle phase of a local VM or container sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalSandboxPhase {
    Created,
    Running,
    Stopped,
    Failed,
}

/// Runtime metadata for a managed local VM or container sandbox instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSandboxInstance {
    pub id: String,
    pub name: String,
    pub runtime: SandboxRuntimeKind,
    pub phase: LocalSandboxPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vnc_port: Option<u16>,
    pub created_at_ms: i64,
}

/// Honest probe snapshot of local VM/container binaries available on this host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSandboxRuntimes {
    pub lume: Option<PathBuf>,
    pub docker: Option<PathBuf>,
    pub podman: Option<PathBuf>,
    pub runsc: Option<PathBuf>,
}

impl HostSandboxRuntimes {
    pub fn has_binary_for(&self, runtime: SandboxRuntimeKind) -> bool {
        self.binary_for(runtime).is_some()
    }

    pub fn binary_for(&self, runtime: SandboxRuntimeKind) -> Option<&Path> {
        match runtime {
            SandboxRuntimeKind::LumeMacOs | SandboxRuntimeKind::LumeLinux => self.lume.as_deref(),
            SandboxRuntimeKind::DockerContainer => self.docker.as_deref(),
            SandboxRuntimeKind::PodmanContainer => self.podman.as_deref(),
        }
    }

    pub fn has_gvisor(&self) -> bool {
        self.runsc.is_some()
    }
}

/// Structured errors returned by [`LocalSandboxManager`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SandboxError {
    #[error("invalid sandbox specification: {0}")]
    InvalidSpec(String),
    #[error("sandbox environment variable `{key}` is forbidden by sandbox isolation policy")]
    ForbiddenEnvKey { key: String },
    #[error("invalid sandbox readiness probe: {0}")]
    InvalidProbe(String),
    #[error(
        "local daemon/probe endpoint `{url}` rejected: strictly loopback 127.0.0.1/[::1]/localhost allowed"
    )]
    NonLoopbackEndpoint { url: String },
    #[error("sandbox runtime `{runtime}` unavailable: {reason}")]
    RuntimeUnavailable {
        runtime: SandboxRuntimeKind,
        reason: String,
    },
    #[error("sandbox command `{program}` failed (exit_code={exit_code:?}): {stderr}")]
    CommandFailed {
        program: String,
        exit_code: Option<i32>,
        stderr: String,
    },
    #[error("sandbox command `{program}` timed out after {timeout_ms}ms")]
    CommandTimedOut { program: String, timeout_ms: u64 },
    #[error("sandbox readiness probe `{probe}` failed: {reason}")]
    ReadinessFailed { probe: String, reason: String },
    #[error("failed parsing sandbox runtime output: {0}")]
    ParseError(String),
    #[error("sandbox `{sandbox_id}` has no registered loopback fabushi-guestd binding")]
    UnknownSandbox { sandbox_id: String },
    #[error("sandbox `{sandbox_id}` guestd stream error: {reason}")]
    GuestStreamError { sandbox_id: String, reason: String },
    #[error("sandbox guest auth token error: {0}")]
    AuthTokenError(String),
}

/// Daemon-agnostic local VM (`lume`) and container (`docker`/`podman`) lifecycle manager.
#[derive(Debug, Clone)]
pub struct LocalSandboxManager {
    pub(super) command_timeout: Duration,
    pub(super) guest_bindings: Arc<SandboxGuestTokenStore>,
}

impl Default for LocalSandboxManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalSandboxManager {
    pub fn new() -> Self {
        Self {
            command_timeout: Duration::from_millis(DEFAULT_SANDBOX_CMD_TIMEOUT_MS),
            guest_bindings: Arc::new(SandboxGuestTokenStore::new()),
        }
    }

    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout.max(Duration::from_millis(500));
        self
    }

    /// Honestly probes host PATH for `lume`, `docker`, `podman`, and gVisor `runsc`.
    pub fn probe_runtimes() -> HostSandboxRuntimes {
        HostSandboxRuntimes {
            lume: resolve_cli_binary("lume"),
            docker: resolve_cli_binary("docker"),
            podman: resolve_cli_binary("podman"),
            runsc: resolve_cli_binary("runsc"),
        }
    }

    /// Builds shell-free argv for creating (and for Docker/Podman, launching detached) a sandbox.
    pub fn build_create_argv(
        spec: &LocalSandboxSpec,
        gvisor_available: bool,
    ) -> Result<(String, Vec<String>), SandboxError> {
        spec.validate()?;
        match spec.runtime {
            SandboxRuntimeKind::LumeMacOs | SandboxRuntimeKind::LumeLinux => {
                let (os_flag, img_flag) = if spec.runtime == SandboxRuntimeKind::LumeMacOs {
                    ("macos", "--ipsw")
                } else {
                    ("linux", "--image")
                };
                Ok((
                    "lume".to_string(),
                    vec![
                        "create".to_string(),
                        spec.name.clone(),
                        "--os".to_string(),
                        os_flag.to_string(),
                        "--cpu".to_string(),
                        spec.cpu_cores.to_string(),
                        "--memory".to_string(),
                        format!("{}MB", spec.memory_mb),
                        "--disk-size".to_string(),
                        format!("{}GB", spec.disk_gb),
                        img_flag.to_string(),
                        spec.image.clone(),
                    ],
                ))
            }
            SandboxRuntimeKind::DockerContainer | SandboxRuntimeKind::PodmanContainer => {
                let mut args = vec![
                    "run".to_string(),
                    "-d".to_string(),
                    "--name".to_string(),
                    spec.name.clone(),
                    "--cpus".to_string(),
                    spec.cpu_cores.to_string(),
                    "--memory".to_string(),
                    format!("{}m", spec.memory_mb),
                    "--cap-drop=ALL".to_string(),
                    "--security-opt=no-new-privileges:true".to_string(),
                ];
                if spec.use_gvisor_if_available && gvisor_available {
                    args.push("--runtime=runsc".to_string());
                }
                for &(host_port, guest_port) in &spec.ports {
                    args.push("-p".to_string());
                    args.push(format!("127.0.0.1:{host_port}:{guest_port}"));
                }
                for (key, val) in &spec.env {
                    args.push("-e".to_string());
                    args.push(format!("{key}={val}"));
                }
                args.push(spec.image.clone());
                Ok((spec.runtime.binary_name().to_string(), args))
            }
        }
    }

    pub fn build_run_argv(
        runtime: SandboxRuntimeKind,
        name: &str,
    ) -> Result<(String, Vec<String>), SandboxError> {
        validate_sandbox_name(name)?;
        match runtime {
            SandboxRuntimeKind::LumeMacOs | SandboxRuntimeKind::LumeLinux => Ok((
                "lume".to_string(),
                vec!["run".into(), name.into(), "--no-display".into()],
            )),
            SandboxRuntimeKind::DockerContainer | SandboxRuntimeKind::PodmanContainer => {
                Ok((runtime.binary_name().into(), vec!["start".into(), name.into()]))
            }
        }
    }

    pub fn build_stop_argv(
        runtime: SandboxRuntimeKind,
        name: &str,
    ) -> Result<(String, Vec<String>), SandboxError> {
        validate_sandbox_name(name)?;
        Ok((runtime.binary_name().into(), vec!["stop".into(), name.into()]))
    }

    pub fn build_delete_argv(
        runtime: SandboxRuntimeKind,
        name: &str,
    ) -> Result<(String, Vec<String>), SandboxError> {
        validate_sandbox_name(name)?;
        match runtime {
            SandboxRuntimeKind::LumeMacOs | SandboxRuntimeKind::LumeLinux => {
                Ok(("lume".into(), vec!["delete".into(), name.into()]))
            }
            SandboxRuntimeKind::DockerContainer | SandboxRuntimeKind::PodmanContainer => Ok((
                runtime.binary_name().into(),
                vec!["rm".into(), "-f".into(), name.into()],
            )),
        }
    }

    pub fn build_list_argv(runtime: SandboxRuntimeKind) -> (String, Vec<String>) {
        match runtime {
            SandboxRuntimeKind::LumeMacOs | SandboxRuntimeKind::LumeLinux => {
                ("lume".into(), vec!["ls".into(), "--format".into(), "json".into()])
            }
            SandboxRuntimeKind::DockerContainer | SandboxRuntimeKind::PodmanContainer => (
                runtime.binary_name().into(),
                vec!["ps".into(), "-a".into(), "--format".into(), "json".into()],
            ),
        }
    }

    pub(super) fn resolve_runtime_binary(
        &self,
        runtime: SandboxRuntimeKind,
    ) -> Result<PathBuf, SandboxError> {
        if runtime == SandboxRuntimeKind::LumeMacOs && !cfg!(target_os = "macos") {
            return Err(SandboxError::RuntimeUnavailable {
                runtime,
                reason: format!(
                    "Lume macOS VMs require macOS Apple Virtualization.framework (current OS: `{}`)",
                    std::env::consts::OS
                ),
            });
        }
        Self::probe_runtimes()
            .binary_for(runtime)
            .map(Path::to_path_buf)
            .ok_or_else(|| SandboxError::RuntimeUnavailable {
                runtime,
                reason: format!(
                    "`{}` binary not found on PATH; install `{}` or choose an available runtime",
                    runtime.binary_name(),
                    runtime.binary_name()
                ),
            })
    }

    /// Creates, starts, and verifies readiness probes for a local VM or container sandbox.
    pub async fn create_and_start(
        &self,
        spec: &LocalSandboxSpec,
    ) -> Result<LocalSandboxInstance, SandboxError> {
        spec.validate()?;
        let binary = self.resolve_runtime_binary(spec.runtime)?;
        let gvisor_available = Self::probe_runtimes().has_gvisor();
        let (_, create_args) = Self::build_create_argv(spec, gvisor_available)?;
        let create_out = run_supervised_cli(&binary, &create_args, self.command_timeout).await?;

        if matches!(
            spec.runtime,
            SandboxRuntimeKind::LumeMacOs | SandboxRuntimeKind::LumeLinux
        ) {
            let (_, run_args) = Self::build_run_argv(spec.runtime, &spec.name)?;
            let _ = run_supervised_cli(&binary, &run_args, self.command_timeout).await?;
        }

        Self::verify_readiness_probes(&spec.readiness_probes).await?;
        let id = create_out
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| bounded_diag_snippet(line, 96))
            .unwrap_or_else(|| spec.name.clone());
        let ssh_port = spec.ports.iter().find(|(_, g)| *g == 22).map(|(h, _)| *h);
        let vnc_port = spec.ports.iter().find(|(_, g)| *g == 5900).map(|(h, _)| *h);

        Ok(LocalSandboxInstance {
            id,
            name: spec.name.clone(),
            runtime: spec.runtime,
            phase: LocalSandboxPhase::Running,
            ip_address: Some("127.0.0.1".to_string()),
            ssh_port,
            vnc_port,
            created_at_ms: Utc::now().timestamp_millis(),
        })
    }

    /// Stops a running sandbox instance cleanly.
    pub async fn stop(
        &self,
        runtime: SandboxRuntimeKind,
        name: &str,
    ) -> Result<(), SandboxError> {
        let binary = self.resolve_runtime_binary(runtime)?;
        let (_, args) = Self::build_stop_argv(runtime, name)?;
        let _ = run_supervised_cli(&binary, &args, self.command_timeout).await?;
        let _ = self.guest_bindings.remove(name);
        Ok(())
    }

    /// Deletes a sandbox instance (stopping/forcing removal as needed).
    pub async fn delete(
        &self,
        runtime: SandboxRuntimeKind,
        name: &str,
    ) -> Result<(), SandboxError> {
        let binary = self.resolve_runtime_binary(runtime)?;
        let (_, args) = Self::build_delete_argv(runtime, name)?;
        let _ = run_supervised_cli(&binary, &args, self.command_timeout).await?;
        let _ = self.guest_bindings.remove(name);
        Ok(())
    }

    /// Lists known sandbox instances managed by `runtime`.
    pub async fn list(
        &self,
        runtime: SandboxRuntimeKind,
    ) -> Result<Vec<LocalSandboxInstance>, SandboxError> {
        let binary = self.resolve_runtime_binary(runtime)?;
        let (_, args) = Self::build_list_argv(runtime);
        let stdout = run_supervised_cli(&binary, &args, self.command_timeout).await?;
        match runtime {
            SandboxRuntimeKind::LumeMacOs | SandboxRuntimeKind::LumeLinux => {
                Self::parse_lume_list_json(&stdout, runtime)
            }
            SandboxRuntimeKind::DockerContainer | SandboxRuntimeKind::PodmanContainer => {
                Self::parse_container_list_json(&stdout, runtime)
            }
        }
    }

    /// Verifies all configured loopback readiness probes in order.
    pub async fn verify_readiness_probes(
        probes: &[SandboxReadinessProbe],
    ) -> Result<(), SandboxError> {
        for probe in probes {
            probe.validate()?;
            match probe {
                SandboxReadinessProbe::TcpPort { port, timeout_ms } => {
                    verify_loopback_tcp_probe(*port, Duration::from_millis(*timeout_ms)).await?;
                }
                SandboxReadinessProbe::HttpGet {
                    port,
                    path,
                    expected_status,
                    timeout_ms,
                } => {
                    verify_loopback_http_probe(
                        *port,
                        path,
                        *expected_status,
                        Duration::from_millis(*timeout_ms),
                    )
                    .await?;
                }
            }
        }
        Ok(())
    }

    /// Parses `lume ls --format json` output into [`LocalSandboxInstance`] records.
    pub fn parse_lume_list_json(
        raw: &str,
        runtime: SandboxRuntimeKind,
    ) -> Result<Vec<LocalSandboxInstance>, SandboxError> {
        parse_lume_list_json_impl(raw, runtime)
    }

    /// Parses `docker ps --format json` / `podman ps --format json` (JSON array or NDJSON).
    pub fn parse_container_list_json(
        raw: &str,
        runtime: SandboxRuntimeKind,
    ) -> Result<Vec<LocalSandboxInstance>, SandboxError> {
        parse_container_list_json_impl(raw, runtime)
    }
}
