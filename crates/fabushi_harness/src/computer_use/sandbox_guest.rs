//! Sandbox `fabushi-guestd` bootstrap, per-sandbox secret token management, and bounded
//! loopback-only stream attachment (`attach_sandbox_stream`).
//!
//! Security invariants:
//! - Every host port mapping binds strictly to `127.0.0.1` loopback.
//! - Each sandbox receives a fresh 256-bit OS-CSPRNG Bearer token (`Zeroizing<String>`) held
//!   exclusively inside host memory (`SandboxGuestTokenStore`) and NEVER leaked to LLM tool
//!   arguments, error strings, or `Debug` output.
//! - Every HTTP call to `fabushi-guestd` enforces `validate_local_daemon_url`, disables proxies
//!   and redirects (`no_proxy()`, `RedirectPolicy::none()`), sends constant-time verified
//!   `Authorization: Bearer <token>`, and caps responses via `read_body_bounded`.
//! - Returned [`WindowStreamTicketDto::media_ws_url`] is normalized and verified onto the
//!   sandbox's exact loopback host port `ws://127.0.0.1:<host_port>/...`.

use std::collections::HashMap;
use std::fmt;

use chrono::Utc;
use gpui_telegram_proto::computer_contracts::{HostCapabilitiesDto, SandboxStreamAttachmentDto};
use gpui_telegram_proto::remote_control_contracts::{
    OpenWindowStreamRequest, StreamTargetKind, WindowStreamTicketDto,
};
use parking_lot::RwLock;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use url::Url;
use zeroize::Zeroizing;

use super::vm_sandbox::{
    LocalSandboxInstance, LocalSandboxPhase, LocalSandboxSpec, MAX_READINESS_TIMEOUT_MS,
    SandboxError, SandboxReadinessProbe, SandboxRuntimeKind, validate_local_daemon_url,
    validate_sandbox_name,
};
use super::vm_sandbox_runtime::{
    DEFAULT_GUESTD_HTTP_TIMEOUT, redact_sandbox_secret, run_supervised_cli,
    send_guestd_loopback_request,
};
use crate::engine::p0::bounded_diag_snippet;

/// Default port listened on by `fabushi-guestd` inside local VMs and containers.
pub const DEFAULT_GUESTD_PORT: u16 = 3211;
/// Canonical guest daemon executable name (`fabushi-remote-daemon --guest-mode`).
pub const GUESTD_BINARY_NAME: &str = "fabushi-remote-daemon";
/// Unauthenticated readiness probe path on `fabushi-guestd`.
pub const GUESTD_HEALTH_PATH: &str = "/health";
/// Loopback media ticket mint endpoint on `fabushi-guestd`.
pub const GUESTD_MEDIA_OPEN_PATH: &str = "/api/v1/guest/media/open";
/// Loopback media session close endpoint prefix on `fabushi-guestd`.
pub const GUESTD_MEDIA_CLOSE_PREFIX: &str = "/api/v1/guest/media/";
/// Loopback host capabilities probe endpoint on `fabushi-guestd`.
pub const GUESTD_CAPABILITIES_PATH: &str = "/api/v1/guest/capabilities";
/// Loopback Teleport inspect endpoint on `fabushi-guestd`.
pub const GUESTD_TELEPORT_INSPECT_PATH: &str = "/api/v1/guest/teleport/inspect";
/// Loopback Teleport verified import endpoint on `fabushi-guestd`.
pub const GUESTD_TELEPORT_IMPORT_PATH: &str = "/api/v1/guest/teleport/import";

/// Environment variables understood by `fabushi-remote-daemon --guest-mode`.
pub const GUESTD_MODE_ENV: &str = "FABUSHI_GUEST_MODE";
pub const GUESTD_LISTEN_ENV: &str = "FABUSHI_GUESTD_LISTEN";
pub const GUESTD_TOKEN_ENV: &str = "FABUSHI_GUESTD_TOKEN";
pub const GUESTD_WORKSPACE_ENV: &str = "FABUSHI_GUESTD_WORKSPACE_DIR";

const DEFAULT_GUESTD_READINESS_TIMEOUT_MS: u64 = 30_000;

/// Trusted host-side configuration for bootstrapping `fabushi-guestd` inside a local sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxGuestBootstrapConfig {
    /// Loopback host port bound strictly on `127.0.0.1:<host_port>`.
    pub host_port: u16,
    /// Port listened on by `fabushi-guestd` inside the VM/container (default `3211`).
    #[serde(default = "default_guest_port")]
    pub guest_port: u16,
    /// Guest binary path or executable name (default `fabushi-remote-daemon`).
    #[serde(default = "default_guestd_binary")]
    pub guestd_binary: String,
    /// Optional safe confinement root passed via `--workspace-dir` inside the guest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_dir: Option<String>,
    /// Maximum wait duration for the loopback `GET /health` HTTP 200 readiness probe.
    #[serde(default = "default_readiness_timeout_ms")]
    pub readiness_timeout_ms: u64,
}

fn default_guest_port() -> u16 {
    DEFAULT_GUESTD_PORT
}

fn default_guestd_binary() -> String {
    GUESTD_BINARY_NAME.to_string()
}

fn default_readiness_timeout_ms() -> u64 {
    DEFAULT_GUESTD_READINESS_TIMEOUT_MS
}

impl SandboxGuestBootstrapConfig {
    /// Creates a default loopback guest bootstrap configuration mapped to `127.0.0.1:<host_port>`.
    pub fn new(host_port: u16) -> Self {
        Self {
            host_port,
            guest_port: DEFAULT_GUESTD_PORT,
            guestd_binary: GUESTD_BINARY_NAME.to_string(),
            workspace_dir: None,
            readiness_timeout_ms: DEFAULT_GUESTD_READINESS_TIMEOUT_MS,
        }
    }

    /// Validates all guest bootstrap fields fail-closed before constructing argv.
    pub fn validate(&self) -> Result<(), SandboxError> {
        if self.host_port == 0 || self.guest_port == 0 {
            return Err(SandboxError::InvalidSpec(
                "guestd host_port and guest_port must be non-zero (1..=65535)".to_string(),
            ));
        }
        if self.readiness_timeout_ms == 0 || self.readiness_timeout_ms > MAX_READINESS_TIMEOUT_MS {
            return Err(SandboxError::InvalidProbe(format!(
                "guestd readiness_timeout_ms ({}) must be in 1..={}",
                self.readiness_timeout_ms, MAX_READINESS_TIMEOUT_MS
            )));
        }
        let bin = self.guestd_binary.trim();
        if bin.is_empty()
            || bin.len() > 256
            || bin.starts_with('-')
            || bin.chars().any(|c| c.is_whitespace() || c.is_control())
            || bin.contains(';')
            || bin.contains('|')
            || bin.contains('&')
            || bin.contains('$')
            || bin.contains('`')
        {
            return Err(SandboxError::InvalidSpec(format!(
                "invalid guestd_binary `{}` (must be a clean shell-free binary path)",
                self.guestd_binary
            )));
        }
        if let Some(dir) = &self.workspace_dir {
            let trimmed = dir.trim();
            if trimmed.is_empty()
                || trimmed.len() > 512
                || trimmed.starts_with('-')
                || trimmed.chars().any(|c| c.is_control() || c == '\0')
            {
                return Err(SandboxError::InvalidSpec(
                    "guestd workspace_dir must be a non-empty path without control chars or leading `-`"
                        .to_string(),
                ));
            }
        }
        Ok(())
    }

    /// Builds the mandatory loopback `GET /health` HTTP 200 readiness probe for `fabushi-guestd`.
    pub fn health_probe(&self) -> SandboxReadinessProbe {
        SandboxReadinessProbe::HttpGet {
            port: self.host_port,
            path: GUESTD_HEALTH_PATH.to_string(),
            expected_status: 200,
            timeout_ms: self.readiness_timeout_ms,
        }
    }
}

/// Non-secret metadata describing a registered sandbox's loopback `fabushi-guestd` binding.
///
/// Deliberately omits the Bearer auth token so it is safe to serialize into UI or Agent summaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxGuestInfo {
    pub sandbox_id: String,
    pub runtime: SandboxRuntimeKind,
    pub host_port: u16,
    pub guest_port: u16,
    pub guestd_endpoint_loopback: String,
    pub has_auth_token: bool,
    pub created_at_ms: i64,
}

/// Optional tuning parameters forwarded to `POST /api/v1/guest/media/open`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxStreamOpenOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_codecs: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_dimension: Option<u32>,
    #[serde(default)]
    pub interactive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_chat_id: Option<u64>,
}

/// Prepared shell-free bootstrap plan for launching a sandbox with `fabushi-guestd`.
///
/// The secret `auth_token` is held inside [`Zeroizing<String>`] and redacted from `Debug`.
#[derive(Clone)]
pub struct SandboxGuestBootstrapPlan {
    pub sandbox_name: String,
    pub runtime: SandboxRuntimeKind,
    pub create_program: String,
    pub create_argv: Vec<String>,
    pub lume_guest_argv: Option<Vec<String>>,
    pub host_port: u16,
    pub guest_port: u16,
    pub guestd_endpoint_loopback: String,
    pub readiness_probes: Vec<SandboxReadinessProbe>,
    auth_token: Zeroizing<String>,
}

impl fmt::Debug for SandboxGuestBootstrapPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SandboxGuestBootstrapPlan")
            .field("sandbox_name", &self.sandbox_name)
            .field("runtime", &self.runtime)
            .field("create_program", &self.create_program)
            .field("host_port", &self.host_port)
            .field("guest_port", &self.guest_port)
            .field("guestd_endpoint_loopback", &self.guestd_endpoint_loopback)
            .field("auth_token", &"[REDACTED]")
            .finish()
    }
}

impl SandboxGuestBootstrapPlan {
    /// Returns the byte length of the generated host auth token without revealing its value.
    pub fn auth_token_len(&self) -> usize {
        self.auth_token.len()
    }
}

#[derive(Clone)]
pub(super) struct SandboxGuestBinding {
    sandbox_id: String,
    runtime: SandboxRuntimeKind,
    host_port: u16,
    guest_port: u16,
    auth_token: Zeroizing<String>,
    created_at_ms: i64,
}

impl SandboxGuestBinding {
    fn to_info(&self) -> SandboxGuestInfo {
        SandboxGuestInfo {
            sandbox_id: self.sandbox_id.clone(),
            runtime: self.runtime,
            host_port: self.host_port,
            guest_port: self.guest_port,
            guestd_endpoint_loopback: format!("http://127.0.0.1:{}", self.host_port),
            has_auth_token: !self.auth_token.is_empty(),
            created_at_ms: self.created_at_ms,
        }
    }
}

/// Host-only in-memory store mapping each sandbox ID to its loopback port and zeroizing auth token.
#[derive(Default)]
pub(super) struct SandboxGuestTokenStore {
    bindings: RwLock<HashMap<String, SandboxGuestBinding>>,
}

impl fmt::Debug for SandboxGuestTokenStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.bindings.read().len();
        f.debug_struct("SandboxGuestTokenStore")
            .field("bound_sandboxes", &count)
            .field("tokens", &"[REDACTED]")
            .finish()
    }
}

impl SandboxGuestTokenStore {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn insert(&self, binding: SandboxGuestBinding) -> SandboxGuestInfo {
        let info = binding.to_info();
        self.bindings
            .write()
            .insert(binding.sandbox_id.clone(), binding);
        info
    }

    pub(super) fn remove(&self, sandbox_id: &str) -> bool {
        self.bindings.write().remove(sandbox_id.trim()).is_some()
    }

    pub(super) fn get_info(&self, sandbox_id: &str) -> Option<SandboxGuestInfo> {
        self.bindings
            .read()
            .get(sandbox_id.trim())
            .map(SandboxGuestBinding::to_info)
    }

    pub(super) fn list_info(&self) -> Vec<SandboxGuestInfo> {
        let guard = self.bindings.read();
        let mut out: Vec<SandboxGuestInfo> =
            guard.values().map(SandboxGuestBinding::to_info).collect();
        out.sort_by(|a, b| a.sandbox_id.cmp(&b.sandbox_id));
        out
    }

    pub(super) fn get_endpoint_and_token(
        &self,
        sandbox_id: &str,
    ) -> Option<(SandboxRuntimeKind, u16, Zeroizing<String>)> {
        let guard = self.bindings.read();
        guard
            .get(sandbox_id.trim())
            .map(|b| (b.runtime, b.host_port, b.auth_token.clone()))
    }
}

/// Generates a fresh 256-bit cryptographically random hex Bearer token using the OS CSPRNG.
pub fn generate_sandbox_guest_token() -> Result<Zeroizing<String>, SandboxError> {
    let mut raw = [0u8; 32];
    getrandom::getrandom(&mut raw)
        .map_err(|err| SandboxError::AuthTokenError(format!("OS CSPRNG failure: {err}")))?;
    Ok(Zeroizing::new(hex::encode(raw)))
}

/// Normalizes a `WindowStreamTicketDto.media_ws_url` onto the sandbox's verified loopback
/// `127.0.0.1:<host_port>` authority while preserving its path and query parameters.
pub fn normalize_ticket_ws_url_to_loopback(
    raw_ws_url: &str,
    host_port: u16,
) -> Result<String, SandboxError> {
    let trimmed = raw_ws_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(SandboxError::NonLoopbackEndpoint {
            url: trimmed.to_string(),
        });
    }
    let parsed = Url::parse(trimmed).map_err(|_| SandboxError::NonLoopbackEndpoint {
        url: trimmed.to_string(),
    })?;
    if !matches!(parsed.scheme(), "ws" | "wss")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(SandboxError::NonLoopbackEndpoint {
            url: trimmed.to_string(),
        });
    }
    let scheme = parsed.scheme();
    let path = parsed.path();
    Ok(match parsed.query() {
        Some(q) => format!("{scheme}://127.0.0.1:{host_port}{path}?{q}"),
        None => format!("{scheme}://127.0.0.1:{host_port}{path}"),
    })
}

impl super::vm_sandbox::LocalSandboxManager {
    /// Builds shell-free `fabushi-guestd` guest launch argv for Lume macOS/Linux VMs.
    ///
    /// Auth token is passed via guest environment (`FABUSHI_GUESTD_TOKEN`) rather than CLI flags.
    pub fn build_lume_guest_launch_argv(
        guest: &SandboxGuestBootstrapConfig,
    ) -> Result<Vec<String>, SandboxError> {
        guest.validate()?;
        let mut argv = vec![
            guest.guestd_binary.trim().to_string(),
            "--guest-mode".to_string(),
            "--listen".to_string(),
            format!("127.0.0.1:{}", guest.guest_port),
            "--no-ipc".to_string(),
        ];
        if let Some(dir) = &guest.workspace_dir {
            argv.push("--workspace-dir".to_string());
            argv.push(dir.trim().to_string());
        }
        Ok(argv)
    }

    /// Builds shell-free sandbox creation argv wired to bootstrap `fabushi-guestd` with a
    /// host-generated auth token and strictly loopback `127.0.0.1:<host_port>:<guest_port>` mapping.
    pub fn build_guest_create_argv(
        spec: &LocalSandboxSpec,
        guest: &SandboxGuestBootstrapConfig,
        gvisor_available: bool,
        auth_token: &str,
    ) -> Result<(String, Vec<String>), SandboxError> {
        spec.validate()?;
        guest.validate()?;
        let token_trim = auth_token.trim();
        if token_trim.len() < 32 || token_trim.chars().any(char::is_control) {
            return Err(SandboxError::AuthTokenError(
                "sandbox guest auth token must be >= 32 non-control characters (>= 128-bit entropy)"
                    .to_string(),
            ));
        }

        match spec.runtime {
            SandboxRuntimeKind::LumeMacOs | SandboxRuntimeKind::LumeLinux => {
                Self::build_create_argv(spec, gvisor_available)
            }
            SandboxRuntimeKind::DockerContainer | SandboxRuntimeKind::PodmanContainer => {
                let mut effective_spec = spec.clone();
                if let Some(&(_, mapped_guest)) = effective_spec
                    .ports
                    .iter()
                    .find(|&&(h, _)| h == guest.host_port)
                {
                    if mapped_guest != guest.guest_port {
                        return Err(SandboxError::InvalidSpec(format!(
                            "host port {} is already mapped to guest port {mapped_guest}, conflicting with guestd port {}",
                            guest.host_port, guest.guest_port
                        )));
                    }
                } else {
                    effective_spec
                        .ports
                        .push((guest.host_port, guest.guest_port));
                }
                effective_spec.validate()?;

                let (bin, mut base_args) =
                    Self::build_create_argv(&effective_spec, gvisor_available)?;
                let image = base_args.pop().ok_or_else(|| {
                    SandboxError::InvalidSpec("missing container image argument".to_string())
                })?;

                // Container binds `0.0.0.0:<guest_port>` WITH mandatory Bearer token while host
                // publishes strictly `127.0.0.1:<host_port>:<guest_port>`.
                let container_listen = format!("0.0.0.0:{}", guest.guest_port);
                base_args.push("-e".to_string());
                base_args.push(format!("{GUESTD_MODE_ENV}=1"));
                base_args.push("-e".to_string());
                base_args.push(format!("{GUESTD_LISTEN_ENV}={container_listen}"));
                base_args.push("-e".to_string());
                base_args.push(format!("{GUESTD_TOKEN_ENV}={token_trim}"));
                if let Some(dir) = &guest.workspace_dir {
                    base_args.push("-e".to_string());
                    base_args.push(format!("{GUESTD_WORKSPACE_ENV}={}", dir.trim()));
                }

                base_args.push(image);
                base_args.push(guest.guestd_binary.trim().to_string());
                base_args.push("--guest-mode".to_string());
                base_args.push("--listen".to_string());
                base_args.push(container_listen);
                base_args.push("--no-ipc".to_string());
                if let Some(dir) = &guest.workspace_dir {
                    base_args.push("--workspace-dir".to_string());
                    base_args.push(dir.trim().to_string());
                }
                Ok((bin, base_args))
            }
        }
    }

    /// Generates a fresh 256-bit per-sandbox token and prepares a shell-free bootstrap plan
    /// (argv + loopback `GET /health` HTTP 200 readiness probe) for `spec`.
    pub fn prepare_guest_bootstrap(
        spec: &LocalSandboxSpec,
        guest: &SandboxGuestBootstrapConfig,
        gvisor_available: bool,
    ) -> Result<SandboxGuestBootstrapPlan, SandboxError> {
        spec.validate()?;
        guest.validate()?;
        let token = generate_sandbox_guest_token()?;
        let (create_program, create_argv) =
            Self::build_guest_create_argv(spec, guest, gvisor_available, token.as_str())?;
        let lume_guest_argv = match spec.runtime {
            SandboxRuntimeKind::LumeMacOs | SandboxRuntimeKind::LumeLinux => {
                Some(Self::build_lume_guest_launch_argv(guest)?)
            }
            SandboxRuntimeKind::DockerContainer | SandboxRuntimeKind::PodmanContainer => None,
        };

        let mut probes = spec.readiness_probes.clone();
        let health_probe = guest.health_probe();
        if !probes.contains(&health_probe) {
            probes.push(health_probe);
        }

        let endpoint = format!("http://127.0.0.1:{}", guest.host_port);
        let _ = validate_local_daemon_url(&endpoint)?;

        Ok(SandboxGuestBootstrapPlan {
            sandbox_name: spec.name.clone(),
            runtime: spec.runtime,
            create_program,
            create_argv,
            lume_guest_argv,
            host_port: guest.host_port,
            guest_port: guest.guest_port,
            guestd_endpoint_loopback: endpoint,
            readiness_probes: probes,
            auth_token: token,
        })
    }

    /// Creates, starts, registers a fresh random guestd token, and verifies the loopback
    /// `GET /health` HTTP 200 readiness probe for a local VM or container sandbox.
    pub async fn create_and_start_with_guestd(
        &self,
        spec: &LocalSandboxSpec,
        guest: &SandboxGuestBootstrapConfig,
    ) -> Result<(LocalSandboxInstance, SandboxGuestInfo), SandboxError> {
        spec.validate()?;
        guest.validate()?;
        let binary = self.resolve_runtime_binary(spec.runtime)?;
        let gvisor_available = Self::probe_runtimes().has_gvisor();
        let plan = Self::prepare_guest_bootstrap(spec, guest, gvisor_available)?;

        let create_out = run_supervised_cli(&binary, &plan.create_argv, self.command_timeout)
            .await
            .map_err(|err| redact_sandbox_error(err, plan.auth_token.as_str()))?;

        if matches!(
            spec.runtime,
            SandboxRuntimeKind::LumeMacOs | SandboxRuntimeKind::LumeLinux
        ) {
            let (_, run_args) = Self::build_run_argv(spec.runtime, &spec.name)?;
            let _ = run_supervised_cli(&binary, &run_args, self.command_timeout)
                .await
                .map_err(|err| redact_sandbox_error(err, plan.auth_token.as_str()))?;
        }

        Self::verify_readiness_probes(&plan.readiness_probes).await?;

        let id = create_out
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| {
                bounded_diag_snippet(&redact_sandbox_secret(line, plan.auth_token.as_str()), 96)
            })
            .unwrap_or_else(|| spec.name.clone());
        let ssh_port = spec.ports.iter().find(|(_, g)| *g == 22).map(|(h, _)| *h);
        let vnc_port = spec.ports.iter().find(|(_, g)| *g == 5900).map(|(h, _)| *h);
        let now_ms = Utc::now().timestamp_millis();

        let guest_info = self.guest_bindings.insert(SandboxGuestBinding {
            sandbox_id: spec.name.clone(),
            runtime: spec.runtime,
            host_port: plan.host_port,
            guest_port: plan.guest_port,
            auth_token: plan.auth_token,
            created_at_ms: now_ms,
        });

        let instance = LocalSandboxInstance {
            id,
            name: spec.name.clone(),
            runtime: spec.runtime,
            phase: LocalSandboxPhase::Running,
            ip_address: Some("127.0.0.1".to_string()),
            ssh_port,
            vnc_port,
            created_at_ms: now_ms,
        };
        Ok((instance, guest_info))
    }

    /// Registers a loopback `fabushi-guestd` binding for an already-running sandbox (host-trusted).
    pub fn register_guest_binding(
        &self,
        sandbox_id: impl Into<String>,
        runtime: SandboxRuntimeKind,
        host_port: u16,
        guest_port: u16,
        auth_token: impl Into<String>,
    ) -> Result<SandboxGuestInfo, SandboxError> {
        let id = sandbox_id.into();
        validate_sandbox_name(&id)?;
        if host_port == 0 || guest_port == 0 {
            return Err(SandboxError::InvalidSpec(
                "guest binding ports must be non-zero".to_string(),
            ));
        }
        let token_str = auth_token.into();
        let trimmed = token_str.trim();
        if trimmed.len() < 16 || trimmed.chars().any(char::is_control) {
            return Err(SandboxError::AuthTokenError(
                "guest binding auth token must be >= 16 non-control characters".to_string(),
            ));
        }
        let _ = validate_local_daemon_url(&format!("http://127.0.0.1:{host_port}"))?;

        Ok(self.guest_bindings.insert(SandboxGuestBinding {
            sandbox_id: id,
            runtime,
            host_port,
            guest_port,
            auth_token: Zeroizing::new(trimmed.to_string()),
            created_at_ms: Utc::now().timestamp_millis(),
        }))
    }

    /// Removes and zeroizes the host-stored `fabushi-guestd` token binding for `sandbox_id`.
    pub fn remove_guest_binding(&self, sandbox_id: &str) -> bool {
        self.guest_bindings.remove(sandbox_id)
    }

    /// Returns non-secret guestd endpoint info for `sandbox_id` if registered.
    pub fn guest_binding_info(&self, sandbox_id: &str) -> Option<SandboxGuestInfo> {
        self.guest_bindings.get_info(sandbox_id)
    }

    /// Lists non-secret guestd endpoint info for all registered local sandboxes.
    pub fn list_guest_bindings(&self) -> Vec<SandboxGuestInfo> {
        self.guest_bindings.list_info()
    }

    /// Crate-internal accessor returning `(runtime, host_port, zeroizing_token)` for trusted callers.
    pub(super) fn guest_endpoint_and_token(
        &self,
        sandbox_id: &str,
    ) -> Result<(SandboxRuntimeKind, u16, Zeroizing<String>), SandboxError> {
        let clean = sandbox_id.trim();
        self.guest_bindings
            .get_endpoint_and_token(clean)
            .ok_or_else(|| SandboxError::UnknownSandbox {
                sandbox_id: clean.to_string(),
            })
    }

    /// Queries `GET /api/v1/guest/capabilities` on a registered sandbox's loopback `fabushi-guestd`.
    pub async fn fetch_guest_capabilities(
        &self,
        sandbox_id: &str,
    ) -> Result<HostCapabilitiesDto, SandboxError> {
        let (_, host_port, token) = self.guest_endpoint_and_token(sandbox_id)?;
        let (status, body) = send_guestd_loopback_request(
            sandbox_id,
            Method::GET,
            host_port,
            GUESTD_CAPABILITIES_PATH,
            token.as_str(),
            None,
            DEFAULT_GUESTD_HTTP_TIMEOUT,
        )
        .await?;
        if !status.is_success() {
            let snippet = bounded_diag_snippet(
                &redact_sandbox_secret(&String::from_utf8_lossy(&body), token.as_str()),
                256,
            );
            return Err(SandboxError::GuestStreamError {
                sandbox_id: sandbox_id.to_string(),
                reason: format!("guestd capabilities returned HTTP {}: {snippet}", status.as_u16()),
            });
        }
        serde_json::from_slice::<HostCapabilitiesDto>(&body).map_err(|err| {
            SandboxError::ParseError(format!("invalid guestd HostCapabilitiesDto JSON: {err}"))
        })
    }

    /// Opens a ticketed live media stream on a sandbox's loopback `fabushi-guestd` via
    /// `POST /api/v1/guest/media/open` and returns a validated [`SandboxStreamAttachmentDto`].
    pub async fn attach_sandbox_stream(
        &self,
        sandbox_id: &str,
        target: StreamTargetKind,
        options: Option<SandboxStreamOpenOptions>,
    ) -> Result<SandboxStreamAttachmentDto, SandboxError> {
        let (runtime, host_port, token) = self.guest_endpoint_and_token(sandbox_id)?;
        let opts = options.unwrap_or_default();
        let req_body = serde_json::to_value(OpenWindowStreamRequest {
            target,
            preferred_codecs: opts.preferred_codecs,
            max_fps: opts.max_fps,
            max_dimension: opts.max_dimension,
            interactive: opts.interactive,
            ttl_seconds: opts.ttl_seconds,
            bound_chat_id: opts.bound_chat_id,
        })
        .map_err(|err| SandboxError::InvalidSpec(format!("failed serializing stream request: {err}")))?;

        let (status, body) = send_guestd_loopback_request(
            sandbox_id,
            Method::POST,
            host_port,
            GUESTD_MEDIA_OPEN_PATH,
            token.as_str(),
            Some(&req_body),
            DEFAULT_GUESTD_HTTP_TIMEOUT,
        )
        .await?;
        if !status.is_success() {
            let snippet = bounded_diag_snippet(
                &redact_sandbox_secret(&String::from_utf8_lossy(&body), token.as_str()),
                256,
            );
            return Err(SandboxError::GuestStreamError {
                sandbox_id: sandbox_id.to_string(),
                reason: format!(
                    "guestd /api/v1/guest/media/open returned HTTP {}: {snippet}",
                    status.as_u16()
                ),
            });
        }

        let mut ticket: WindowStreamTicketDto = serde_json::from_slice(&body).map_err(|err| {
            SandboxError::ParseError(format!("invalid guestd WindowStreamTicketDto JSON: {err}"))
        })?;
        ticket.media_ws_url =
            normalize_ticket_ws_url_to_loopback(&ticket.media_ws_url, host_port)?;

        let capabilities = self.fetch_guest_capabilities(sandbox_id).await.ok();
        let endpoint_loopback = format!("http://127.0.0.1:{host_port}");
        let attachment = SandboxStreamAttachmentDto {
            sandbox_id: sandbox_id.trim().to_string(),
            runtime_kind: runtime.as_str().to_string(),
            guestd_endpoint_loopback: endpoint_loopback.clone(),
            media_ticket: Some(ticket),
            capabilities,
        };
        if !attachment.is_loopback_endpoint() {
            return Err(SandboxError::NonLoopbackEndpoint {
                url: endpoint_loopback,
            });
        }
        Ok(attachment)
    }

    /// Closes an active media stream session via `DELETE /api/v1/guest/media/{session_id}`.
    pub async fn close_sandbox_stream(
        &self,
        sandbox_id: &str,
        session_id: &str,
    ) -> Result<(), SandboxError> {
        let clean_session = session_id.trim();
        if clean_session.is_empty()
            || clean_session.len() > 128
            || !clean_session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(SandboxError::InvalidSpec(
                "stream session_id must be 1..=128 characters matching [A-Za-z0-9_-]".to_string(),
            ));
        }
        let (_, host_port, token) = self.guest_endpoint_and_token(sandbox_id)?;
        let path = format!("{GUESTD_MEDIA_CLOSE_PREFIX}{clean_session}");
        let (status, _) = send_guestd_loopback_request(
            sandbox_id,
            Method::DELETE,
            host_port,
            &path,
            token.as_str(),
            None,
            DEFAULT_GUESTD_HTTP_TIMEOUT,
        )
        .await?;
        if !status.is_success() && status.as_u16() != 404 && status.as_u16() != 410 {
            return Err(SandboxError::GuestStreamError {
                sandbox_id: sandbox_id.to_string(),
                reason: format!("guestd close media stream returned HTTP {}", status.as_u16()),
            });
        }
        Ok(())
    }
}

fn redact_sandbox_error(err: SandboxError, secret: &str) -> SandboxError {
    match err {
        SandboxError::CommandFailed {
            program,
            exit_code,
            stderr,
        } => SandboxError::CommandFailed {
            program,
            exit_code,
            stderr: redact_sandbox_secret(&stderr, secret),
        },
        other => other,
    }
}
