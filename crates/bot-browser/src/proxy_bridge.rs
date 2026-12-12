//! Per-profile authenticated loopback proxy bridge (`LocalProxyBridge` + `ProxyBridgeManager`)
//! and bounded exit-IP geolocation probe (`probe_exit_geo`) for Fabushi Bot-First Fingerprint Browser.
//!
//! Architecture & security invariants:
//! - Listens exclusively on `127.0.0.1:0` with freshly generated 128-bit ephemeral Basic auth
//!   credentials and realm `"Fabushi Browser Proxy"`, producing a [`RemoteProxyConfig`] that
//!   passes `browser_policy::validate_proxy_endpoint` and CEF's `TabRequestHandler::auth_credentials`.
//! - Upstream SOCKS5 uses RFC 1928 `ATYP = 0x03` (domain name) so DNS resolution happens strictly
//!   on the remote proxy (zero local DNS leaks).
//! - Validates upstream [`ProxyProfileSpec`] via `browser_policy::validate_account_proxy_spec`
//!   and verifies every DNS-resolved upstream IP against `is_public_ipv4` / `is_public_ipv6` to
//!   block DNS-rebinding SSRF into loopback/RFC1918/IMDS targets.
//! - Strictly fail-closed: unauthenticated local clients receive `407 Proxy Authentication Required`,
//!   header reads are bounded (`<= 64 KiB`), and `shutdown()` immediately stops accepting and
//!   terminates active tunnels without ever falling back to direct connections.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use browser_policy::{
    ExitGeoHint, ProxyProfileSpec, ProxyProtocol, is_public_ipv4, is_public_ipv6,
    is_strict_loopback_ip, validate_account_proxy_spec, validate_proxy_endpoint,
};
use futures::StreamExt;
use parking_lot::Mutex;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::ServerName;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;
use zeroize::Zeroizing;

use crate::engine::protocol::RemoteProxyConfig;
use crate::fingerprint_profiles::{ProxyCredentials, default_locale_for_country};
use crate::types::BotBrowserError;

/// HTTP Proxy-Authenticate realm matching CEF's `TabRequestHandler::auth_credentials`.
pub const PROXY_BRIDGE_REALM: &str = "Fabushi Browser Proxy";
const MAX_LOCAL_HEADER_BYTES: usize = 64 * 1024;
const MAX_UPSTREAM_HEADER_BYTES: usize = 32 * 1024;
const MAX_GEO_PROBE_BODY_BYTES: usize = 64 * 1024;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MIN_GEO_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_GEO_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// Result of a bounded live exit-IP geolocation probe through a profile's proxy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExitGeoProbeResult {
    pub exit_geo: ExitGeoHint,
    pub latency_ms: u64,
    pub provider: String,
}

#[derive(Clone, Copy)]
enum UpstreamTargetPolicy {
    EnforcePublicIp,
    #[cfg(test)]
    AllowLoopbackForTest,
}

/// Active loopback authenticated proxy bridge bound to one fingerprint profile.
pub struct LocalProxyBridge {
    profile_id: String,
    upstream_spec: ProxyProfileSpec,
    local_addr: SocketAddr,
    local_username: Zeroizing<String>,
    local_password: Zeroizing<String>,
    shutdown_tx: watch::Sender<bool>,
    accept_task: Mutex<Option<JoinHandle<()>>>,
    active_connections: Arc<AtomicUsize>,
    stopped: Arc<AtomicBool>,
}

impl fmt::Debug for LocalProxyBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalProxyBridge")
            .field("profile_id", &self.profile_id)
            .field("upstream", &self.upstream_spec.display_redacted())
            .field("local_addr", &self.local_addr)
            .field("stopped", &self.is_stopped())
            .field(
                "active_connections",
                &self.active_connections.load(Ordering::Relaxed),
            )
            .finish()
    }
}

impl Drop for LocalProxyBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl LocalProxyBridge {
    /// Starts a new authenticated `127.0.0.1:0` proxy bridge forwarding to `upstream_spec`.
    pub async fn start(
        profile_id: impl Into<String>,
        upstream_spec: ProxyProfileSpec,
        upstream_creds: Option<ProxyCredentials>,
    ) -> Result<Self, BotBrowserError> {
        validate_account_proxy_spec(&upstream_spec).map_err(|e| {
            BotBrowserError::PermissionDenied(format!(
                "proxy bridge refused invalid upstream spec ({}): {e}",
                e.code()
            ))
        })?;
        if !upstream_spec.is_proxied() {
            return Err(BotBrowserError::PermissionDenied(
                "cannot start LocalProxyBridge for a direct (non-proxied) profile".to_owned(),
            ));
        }
        Self::start_inner(
            profile_id.into(),
            upstream_spec,
            upstream_creds,
            UpstreamTargetPolicy::EnforcePublicIp,
        )
        .await
    }

    #[cfg(test)]
    async fn start_for_loopback_test(
        profile_id: impl Into<String>,
        upstream_spec: ProxyProfileSpec,
        upstream_creds: Option<ProxyCredentials>,
    ) -> Result<Self, BotBrowserError> {
        Self::start_inner(
            profile_id.into(),
            upstream_spec,
            upstream_creds,
            UpstreamTargetPolicy::AllowLoopbackForTest,
        )
        .await
    }

    async fn start_inner(
        profile_id: String,
        upstream_spec: ProxyProfileSpec,
        upstream_creds: Option<ProxyCredentials>,
        target_policy: UpstreamTargetPolicy,
    ) -> Result<Self, BotBrowserError> {
        if upstream_spec.has_credentials && upstream_creds.is_none() {
            return Err(BotBrowserError::CredentialNotFound(format!(
                "proxied profile `{profile_id}` requires vaulted credentials but none were provided"
            )));
        }

        let local_username = generate_random_token_128()?;
        let local_password = generate_random_token_128()?;
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
            BotBrowserError::Io(format!("failed to bind loopback proxy bridge: {e}"))
        })?;
        let local_addr = listener.local_addr().map_err(|e| {
            BotBrowserError::Io(format!("failed to read loopback proxy bridge addr: {e}"))
        })?;

        validate_proxy_endpoint(
            "127.0.0.1",
            local_addr.port(),
            Some(local_username.as_str()),
            Some(local_password.as_str()),
        )
        .map_err(|code| {
            BotBrowserError::PermissionDenied(format!(
                "generated loopback bridge endpoint failed policy validation: {code}"
            ))
        })?;

        let expected_auth = Arc::new(Zeroizing::new(format!(
            "{}:{}",
            local_username.as_str(),
            local_password.as_str()
        )));
        let upstream_spec_shared = Arc::new(upstream_spec.clone());
        let upstream_creds_shared = upstream_creds.map(Arc::new);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let active_connections = Arc::new(AtomicUsize::new(0));
        let active_for_loop = Arc::clone(&active_connections);
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_for_loop = Arc::clone(&stopped);
        let pid_for_log = profile_id.clone();

        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accept_res = listener.accept() => {
                        match accept_res {
                            Ok((stream, _peer)) => {
                                if stopped_for_loop.load(Ordering::Acquire) {
                                    drop(stream);
                                    break;
                                }
                                let _ = stream.set_nodelay(true);
                                let expected = Arc::clone(&expected_auth);
                                let spec = Arc::clone(&upstream_spec_shared);
                                let creds = upstream_creds_shared.clone();
                                let conn_shutdown = shutdown_rx.clone();
                                let counter = Arc::clone(&active_for_loop);
                                let pid = pid_for_log.clone();
                                tokio::spawn(async move {
                                    counter.fetch_add(1, Ordering::Relaxed);
                                    if let Err(err) = handle_client_connection(
                                        stream,
                                        &expected,
                                        &spec,
                                        creds.as_deref(),
                                        target_policy,
                                        conn_shutdown,
                                    ).await {
                                        tracing::debug!(
                                            profile_id = %pid,
                                            error = %err,
                                            "local proxy bridge connection closed"
                                        );
                                    }
                                    counter.fetch_sub(1, Ordering::Relaxed);
                                });
                            }
                            Err(err) => {
                                tracing::warn!(
                                    profile_id = %pid_for_log,
                                    error = %err,
                                    "local proxy bridge accept error"
                                );
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                        }
                    }
                }
            }
            stopped_for_loop.store(true, Ordering::Release);
        });

        Ok(Self {
            profile_id,
            upstream_spec,
            local_addr,
            local_username,
            local_password,
            shutdown_tx,
            accept_task: Mutex::new(Some(accept_task)),
            active_connections,
            stopped,
        })
    }

    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn upstream_spec(&self) -> &ProxyProfileSpec {
        &self.upstream_spec
    }

    pub fn active_connections(&self) -> usize {
        self.active_connections.load(Ordering::Relaxed)
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Returns the wire-ready loopback [`RemoteProxyConfig`] for CEF (`127.0.0.1:<port>` +
    /// ephemeral 128-bit Basic credentials + realm `"Fabushi Browser Proxy"`).
    pub fn remote_proxy_config(&self) -> RemoteProxyConfig {
        RemoteProxyConfig {
            host: "127.0.0.1".to_owned(),
            port: self.local_addr.port(),
            username: Some((*self.local_username).clone()),
            password: Some((*self.local_password).clone()),
            realm: Some(PROXY_BRIDGE_REALM.to_owned()),
        }
    }

    /// Immediately stops accepting new connections and tears down all active tunnels (fail-closed).
    pub fn shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.accept_task.lock().take() {
            handle.abort();
        }
    }
}

struct ManagedBridgeEntry {
    bridge: Arc<LocalProxyBridge>,
    fingerprint: [u8; 32],
}

/// Manages active per-profile [`LocalProxyBridge`] instances keyed by `profile_id`.
#[derive(Default)]
pub struct ProxyBridgeManager {
    bridges: Mutex<HashMap<String, ManagedBridgeEntry>>,
}

impl fmt::Debug for ProxyBridgeManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyBridgeManager")
            .field("active_count", &self.active_count())
            .finish()
    }
}

impl Drop for ProxyBridgeManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

impl ProxyBridgeManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ensures a live [`LocalProxyBridge`] matches `(spec, creds)` for `profile_id`, reusing an
    /// identical healthy bridge, rotating when config/credentials changed, or stopping on `Direct`.
    pub async fn ensure_bridge(
        &self,
        profile_id: &str,
        spec: &ProxyProfileSpec,
        creds: Option<&ProxyCredentials>,
    ) -> Result<Option<RemoteProxyConfig>, BotBrowserError> {
        let pid = profile_id.trim();
        if pid.is_empty() {
            return Err(BotBrowserError::Storage(
                "profile_id cannot be empty for proxy bridge".to_owned(),
            ));
        }

        if !spec.is_proxied() {
            self.stop_bridge(pid);
            return Ok(None);
        }

        let desired_fp = compute_bridge_fingerprint(spec, creds);
        if let Some(existing) = self.bridges.lock().get(pid) {
            if existing.fingerprint == desired_fp && !existing.bridge.is_stopped() {
                return Ok(Some(existing.bridge.remote_proxy_config()));
            }
        }

        let new_bridge = Arc::new(
            LocalProxyBridge::start(pid.to_owned(), spec.clone(), creds.cloned()).await?,
        );
        let remote_cfg = new_bridge.remote_proxy_config();
        let old = self.bridges.lock().insert(
            pid.to_owned(),
            ManagedBridgeEntry {
                bridge: new_bridge,
                fingerprint: desired_fp,
            },
        );
        if let Some(prev) = old {
            prev.bridge.shutdown();
        }
        Ok(Some(remote_cfg))
    }

    pub fn get_remote_proxy_config(&self, profile_id: &str) -> Option<RemoteProxyConfig> {
        let guard = self.bridges.lock();
        guard
            .get(profile_id.trim())
            .filter(|e| !e.bridge.is_stopped())
            .map(|e| e.bridge.remote_proxy_config())
    }

    pub fn stop_bridge(&self, profile_id: &str) -> bool {
        let removed = self.bridges.lock().remove(profile_id.trim());
        if let Some(entry) = removed {
            entry.bridge.shutdown();
            true
        } else {
            false
        }
    }

    pub fn stop_all(&self) {
        let drained: Vec<ManagedBridgeEntry> = {
            let mut guard = self.bridges.lock();
            guard.drain().map(|(_, v)| v).collect()
        };
        for entry in drained {
            entry.bridge.shutdown();
        }
    }

    pub fn active_profile_ids(&self) -> Vec<String> {
        self.bridges
            .lock()
            .iter()
            .filter(|(_, e)| !e.bridge.is_stopped())
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub fn active_count(&self) -> usize {
        self.bridges
            .lock()
            .values()
            .filter(|e| !e.bridge.is_stopped())
            .count()
    }
}

/// Performs a full RFC 1928 + RFC 1929 SOCKS5 `CONNECT` handshake over `stream`.
///
/// Always uses `ATYP = 0x03` (Domain Name) for hostname targets so DNS resolves strictly on the
/// remote SOCKS5 server (zero local DNS leak).
pub async fn socks5_handshake_connect<S>(
    stream: &mut S,
    target_host: &str,
    target_port: u16,
    creds: Option<&ProxyCredentials>,
) -> Result<(), BotBrowserError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if target_port == 0 {
        return Err(BotBrowserError::PermissionDenied(
            "SOCKS5 target port cannot be 0".to_owned(),
        ));
    }
    let clean_host = target_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if clean_host.is_empty()
        || clean_host.len() > 255
        || clean_host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(BotBrowserError::PermissionDenied(format!(
            "invalid SOCKS5 target host `{target_host}`"
        )));
    }

    // 1. Greeting: advertise No-Auth (0x00) and optionally RFC 1929 Username/Password (0x02).
    if creds.is_some() {
        stream
            .write_all(&[0x05, 0x02, 0x00, 0x02])
            .await
            .map_err(|e| BotBrowserError::Io(format!("socks5 greeting write: {e}")))?;
    } else {
        stream
            .write_all(&[0x05, 0x01, 0x00])
            .await
            .map_err(|e| BotBrowserError::Io(format!("socks5 greeting write: {e}")))?;
    }
    stream
        .flush()
        .await
        .map_err(|e| BotBrowserError::Io(format!("socks5 greeting flush: {e}")))?;

    let mut method_resp = [0u8; 2];
    tokio::time::timeout(HEADER_READ_TIMEOUT, stream.read_exact(&mut method_resp))
        .await
        .map_err(|_| BotBrowserError::Unavailable("socks5 method negotiation timed out".to_owned()))?
        .map_err(|e| BotBrowserError::Io(format!("socks5 method read: {e}")))?;

    if method_resp[0] != 0x05 {
        return Err(BotBrowserError::Unavailable(format!(
            "unexpected socks5 version 0x{:02x}",
            method_resp[0]
        )));
    }

    match method_resp[1] {
        0x00 => {}
        0x02 => {
            let Some(c) = creds else {
                return Err(BotBrowserError::PermissionDenied(
                    "socks5 server required username/password auth but none configured".to_owned(),
                ));
            };
            let u_bytes = c.username.as_bytes();
            let p_bytes = c.password.as_bytes();
            if u_bytes.len() > 255 || p_bytes.len() > 255 {
                return Err(BotBrowserError::PermissionDenied(
                    "socks5 username/password exceeds RFC 1929 255-byte limit".to_owned(),
                ));
            }
            let mut auth_buf = Zeroizing::new(Vec::with_capacity(3 + u_bytes.len() + p_bytes.len()));
            auth_buf.push(0x01); // RFC 1929 subnegotiation version
            auth_buf.push(u_bytes.len() as u8);
            auth_buf.extend_from_slice(u_bytes);
            auth_buf.push(p_bytes.len() as u8);
            auth_buf.extend_from_slice(p_bytes);
            stream
                .write_all(&auth_buf)
                .await
                .map_err(|e| BotBrowserError::Io(format!("socks5 auth write: {e}")))?;
            stream
                .flush()
                .await
                .map_err(|e| BotBrowserError::Io(format!("socks5 auth flush: {e}")))?;

            let mut auth_resp = [0u8; 2];
            tokio::time::timeout(HEADER_READ_TIMEOUT, stream.read_exact(&mut auth_resp))
                .await
                .map_err(|_| BotBrowserError::Unavailable("socks5 auth reply timed out".to_owned()))?
                .map_err(|e| BotBrowserError::Io(format!("socks5 auth read: {e}")))?;
            if auth_resp[0] != 0x01 || auth_resp[1] != 0x00 {
                return Err(BotBrowserError::PermissionDenied(format!(
                    "socks5 upstream authentication rejected (status=0x{:02x})",
                    auth_resp[1]
                )));
            }
        }
        0xFF => {
            return Err(BotBrowserError::PermissionDenied(
                "socks5 server rejected all offered authentication methods".to_owned(),
            ));
        }
        other => {
            return Err(BotBrowserError::Unavailable(format!(
                "unsupported socks5 authentication method 0x{other:02x}"
            )));
        }
    }

    // 2. CONNECT request (`CMD = 0x01`). Never resolve hostnames locally -> strict ATYP = 0x03!
    let mut req = Vec::with_capacity(7 + clean_host.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    if let Ok(ip) = clean_host.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                req.push(0x01);
                req.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                req.push(0x04);
                req.extend_from_slice(&v6.octets());
            }
        }
    } else {
        req.push(0x03); // Domain name (remote DNS resolution on SOCKS5 server)
        req.push(clean_host.len() as u8);
        req.extend_from_slice(clean_host.as_bytes());
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    stream
        .write_all(&req)
        .await
        .map_err(|e| BotBrowserError::Io(format!("socks5 connect write: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| BotBrowserError::Io(format!("socks5 connect flush: {e}")))?;

    // 3. Parse reply header + variable-length bound address.
    let mut rep_hdr = [0u8; 4];
    tokio::time::timeout(HEADER_READ_TIMEOUT, stream.read_exact(&mut rep_hdr))
        .await
        .map_err(|_| BotBrowserError::Unavailable("socks5 connect reply timed out".to_owned()))?
        .map_err(|e| BotBrowserError::Io(format!("socks5 connect reply read: {e}")))?;
    if rep_hdr[0] != 0x05 {
        return Err(BotBrowserError::Unavailable(format!(
            "unexpected socks5 reply version 0x{:02x}",
            rep_hdr[0]
        )));
    }
    if rep_hdr[1] != 0x00 {
        return Err(BotBrowserError::Unavailable(format!(
            "socks5 connect failed with reply code 0x{:02x}",
            rep_hdr[1]
        )));
    }
    let drain_len: usize = match rep_hdr[3] {
        0x01 => 4 + 2,
        0x04 => 16 + 2,
        0x03 => {
            let mut len_byte = [0u8; 1];
            tokio::time::timeout(HEADER_READ_TIMEOUT, stream.read_exact(&mut len_byte))
                .await
                .map_err(|_| {
                    BotBrowserError::Unavailable("socks5 domain bound-addr timed out".to_owned())
                })?
                .map_err(|e| BotBrowserError::Io(format!("socks5 bound-addr len read: {e}")))?;
            usize::from(len_byte[0]) + 2
        }
        other => {
            return Err(BotBrowserError::Unavailable(format!(
                "invalid socks5 reply ATYP 0x{other:02x}"
            )));
        }
    };
    let mut discard = vec![0u8; drain_len];
    tokio::time::timeout(HEADER_READ_TIMEOUT, stream.read_exact(&mut discard))
        .await
        .map_err(|_| BotBrowserError::Unavailable("socks5 bound-addr timed out".to_owned()))?
        .map_err(|e| BotBrowserError::Io(format!("socks5 bound-addr read: {e}")))?;

    Ok(())
}

/// Performs an upstream HTTP `CONNECT` handshake over `stream` with optional Basic auth.
pub async fn http_proxy_connect_handshake<S>(
    stream: &mut S,
    target_host: &str,
    target_port: u16,
    creds: Option<&ProxyCredentials>,
) -> Result<(), BotBrowserError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let authority = format_authority(target_host, target_port);
    let mut req = Zeroizing::new(format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: Keep-Alive\r\n"
    ));
    if let Some(c) = creds {
        let token = encode_basic_auth(&c.username, &c.password);
        req.push_str("Proxy-Authorization: Basic ");
        req.push_str(&token);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| BotBrowserError::Io(format!("upstream CONNECT write: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| BotBrowserError::Io(format!("upstream CONNECT flush: {e}")))?;

    let (hdr_bytes, _extra) =
        read_bounded_http_headers(stream, MAX_UPSTREAM_HEADER_BYTES).await?;
    let status_line = std::str::from_utf8(&hdr_bytes)
        .ok()
        .and_then(|s| s.lines().next())
        .unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status_code) {
        return Err(BotBrowserError::Unavailable(format!(
            "upstream HTTP CONNECT rejected with status {status_code} ({status_line})"
        )));
    }
    Ok(())
}

/// Validates that a DNS resolution set for a public proxy host is non-empty and contains ONLY
/// globally routable public IPs (blocking DNS rebinding to loopback, RFC1918, CGNAT, IMDS, ULA).
pub fn validate_resolved_proxy_addrs(
    host: &str,
    addrs: &[SocketAddr],
) -> Result<(), BotBrowserError> {
    if addrs.is_empty() {
        return Err(BotBrowserError::Unavailable(format!(
            "upstream proxy host `{host}` DNS resolved to zero addresses"
        )));
    }
    for addr in addrs {
        if !is_globally_routable_ip(addr.ip()) {
            return Err(BotBrowserError::PermissionDenied(format!(
                "upstream proxy host `{host}` resolved to blocked non-public IP {}",
                addr.ip()
            )));
        }
    }
    Ok(())
}

/// Executes a bounded HTTPS geolocation probe through `proxy_spec` (or direct when `Direct`)
/// returning exit IP, country, timezone, inferred locale, coordinates, and measured latency.
/// Never fabricates results on offline/unreachable networks.
pub async fn probe_exit_geo(
    proxy_spec: &ProxyProfileSpec,
    creds: Option<&ProxyCredentials>,
    timeout: Duration,
) -> Result<ExitGeoProbeResult, BotBrowserError> {
    validate_account_proxy_spec(proxy_spec).map_err(|e| {
        BotBrowserError::PermissionDenied(format!("proxy validation failed ({}): {e}", e.code()))
    })?;
    if proxy_spec.has_credentials && creds.is_none() {
        return Err(BotBrowserError::CredentialNotFound(
            "proxy requires credentials for exit geo probe".to_owned(),
        ));
    }

    let clamped_timeout = timeout.clamp(MIN_GEO_PROBE_TIMEOUT, MAX_GEO_PROBE_TIMEOUT);
    let resolved_addrs = if proxy_spec.is_proxied() {
        resolve_and_validate_proxy_addrs(
            proxy_spec,
            UpstreamTargetPolicy::EnforcePublicIp,
            clamped_timeout.min(UPSTREAM_CONNECT_TIMEOUT),
        )
        .await?
    } else {
        Vec::new()
    };
    let client = build_probe_http_client(proxy_spec, creds, &resolved_addrs, clamped_timeout)?;
    let endpoints: &[(&str, &str)] = &[
        ("ipwho.is", "https://ipwho.is/"),
        ("ipapi.co", "https://ipapi.co/json/"),
    ];

    let mut last_err = String::new();
    for (provider, url) in endpoints {
        match fetch_and_parse_geo(&client, provider, url).await {
            Ok(result) => return Ok(result),
            Err(err) => {
                last_err = format!("{provider}: {err}");
            }
        }
    }

    Err(BotBrowserError::Unavailable(format!(
        "exit geo probe failed across all providers ({last_err})"
    )))
}

/// Parses JSON from supported IP geolocation providers (`ipwho.is`, `ipapi.co`, or generic JSON)
/// into a canonical [`ExitGeoHint`].
pub fn parse_exit_geo_json(value: &Value) -> Option<ExitGeoHint> {
    if value.get("success").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    if value.get("error").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let exit_ip = value
        .get("ip")
        .or_else(|| value.get("query"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let country_code = value
        .get("country_code")
        .or_else(|| value.get("countryCode"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| s.len() == 2);
    let timezone = value
        .get("timezone")
        .and_then(|tz| {
            tz.as_str()
                .or_else(|| tz.get("id").and_then(Value::as_str))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let latitude = value
        .get("latitude")
        .or_else(|| value.get("lat"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && (-90.0..=90.0).contains(v));
    let longitude = value
        .get("longitude")
        .or_else(|| value.get("lon"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && (-180.0..=180.0).contains(v));

    if exit_ip.is_none() && country_code.is_none() && timezone.is_none() {
        return None;
    }

    let locale = value
        .get("locale")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            country_code
                .as_deref()
                .and_then(default_locale_for_country)
                .map(ToOwned::to_owned)
        });

    Some(ExitGeoHint {
        exit_ip,
        country_code,
        timezone,
        locale,
        latitude,
        longitude,
    })
}

async fn fetch_and_parse_geo(
    client: &reqwest::Client,
    provider: &str,
    url: &str,
) -> Result<ExitGeoProbeResult, BotBrowserError> {
    let started = Instant::now();
    let resp = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| BotBrowserError::Unavailable(format!("request failed: {e}")))?;
    let latency_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    if !resp.status().is_success() {
        return Err(BotBrowserError::Unavailable(format!(
            "HTTP {}",
            resp.status().as_u16()
        )));
    }
    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk
            .map_err(|e| BotBrowserError::Unavailable(format!("response stream error: {e}")))?;
        if body.len().saturating_add(bytes.len()) > MAX_GEO_PROBE_BODY_BYTES {
            return Err(BotBrowserError::Unavailable(
                "geo probe response exceeded 64 KiB bound".to_owned(),
            ));
        }
        body.extend_from_slice(&bytes);
    }
    let json: Value = serde_json::from_slice(&body)
        .map_err(|e| BotBrowserError::Unavailable(format!("invalid JSON: {e}")))?;
    let exit_geo = parse_exit_geo_json(&json).ok_or_else(|| {
        BotBrowserError::Unavailable("provider returned empty or error geolocation payload".to_owned())
    })?;
    Ok(ExitGeoProbeResult {
        exit_geo,
        latency_ms,
        provider: provider.to_owned(),
    })
}

fn build_probe_http_client(
    proxy_spec: &ProxyProfileSpec,
    creds: Option<&ProxyCredentials>,
    resolved_proxy_addrs: &[SocketAddr],
    timeout: Duration,
) -> Result<reqwest::Client, BotBrowserError> {
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout.min(UPSTREAM_CONNECT_TIMEOUT))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Mozilla/5.0");

    if !proxy_spec.is_proxied() {
        builder = builder.no_proxy();
    } else {
        let scheme = match proxy_spec.protocol {
            ProxyProtocol::Http | ProxyProtocol::LoopbackTunnel => "http",
            ProxyProtocol::Https => "https",
            ProxyProtocol::Socks5 => "socks5h",
            ProxyProtocol::Direct => unreachable!(),
        };
        let clean_host = proxy_spec
            .host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']');
        if !resolved_proxy_addrs.is_empty() && clean_host.parse::<IpAddr>().is_err() {
            // Pin the pre-validated public IP(s) so reqwest preserves HTTPS SNI while blocking
            // TOCTOU DNS rebinding between our public-IP check and socket connect.
            builder = builder.resolve_to_addrs(clean_host, resolved_proxy_addrs);
        }
        let authority = format_authority(&proxy_spec.host, proxy_spec.port);
        let proxy_url = format!("{scheme}://{authority}");
        let mut req_proxy = reqwest::Proxy::all(&proxy_url).map_err(|e| {
            BotBrowserError::PermissionDenied(format!("invalid proxy url `{proxy_url}`: {e}"))
        })?;
        if let Some(c) = creds {
            req_proxy = req_proxy.basic_auth(&c.username, &c.password);
        }
        builder = builder.proxy(req_proxy);
    }

    builder.build().map_err(|e| {
        BotBrowserError::Unavailable(format!("failed to build exit geo probe HTTP client: {e}"))
    })
}

enum UpstreamStream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for UpstreamStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for UpstreamStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

fn upstream_tls_connector() -> Result<TlsConnector, BotBrowserError> {
    static TLS_CFG: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();
    let cfg_res = TLS_CFG.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let native = rustls_native_certs::load_native_certs();
        for cert in native.certs {
            let _ = roots.add(cert);
        }
        let mut cfg = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("init rustls protocol versions: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(cfg))
    });
    match cfg_res {
        Ok(cfg) => Ok(TlsConnector::from(Arc::clone(cfg))),
        Err(msg) => Err(BotBrowserError::Unavailable(format!(
            "failed to initialize HTTPS upstream proxy TLS config: {msg}"
        ))),
    }
}

async fn handle_client_connection(
    mut client: TcpStream,
    expected_basic_creds: &str,
    upstream_spec: &ProxyProfileSpec,
    upstream_creds: Option<&ProxyCredentials>,
    target_policy: UpstreamTargetPolicy,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), BotBrowserError> {
    let (header_bytes, leftover) =
        match read_bounded_http_headers(&mut client, MAX_LOCAL_HEADER_BYTES).await {
            Ok(v) => v,
            Err(err) => {
                let _ = write_http_error(&mut client, 400, "Bad Request").await;
                return Err(err);
            }
        };

    let parsed = match parse_http_request_head(&header_bytes) {
        Ok(req) => req,
        Err(err) => {
            let _ = write_http_error(&mut client, 400, "Bad Request").await;
            return Err(err);
        }
    };

    if !verify_proxy_basic_auth(&parsed.headers, expected_basic_creds) {
        let resp = format!(
            "HTTP/1.1 407 Proxy Authentication Required\r\n\
             Proxy-Authenticate: Basic realm=\"{PROXY_BRIDGE_REALM}\"\r\n\
             Content-Length: 0\r\n\
             Connection: close\r\n\r\n"
        );
        let _ = client.write_all(resp.as_bytes()).await;
        let _ = client.flush().await;
        return Err(BotBrowserError::PermissionDenied(
            "local proxy bridge rejected unauthenticated client (407)".to_owned(),
        ));
    }

    if *shutdown_rx.borrow() {
        let _ = write_http_error(&mut client, 503, "Service Unavailable").await;
        return Ok(());
    }

    if parsed.method.eq_ignore_ascii_case("CONNECT") {
        let (target_host, target_port) = match parse_connect_authority(&parsed.target) {
            Ok(v) => v,
            Err(err) => {
                let _ = write_http_error(&mut client, 400, "Bad Request").await;
                return Err(err);
            }
        };
        let mut upstream = match connect_upstream_stream(upstream_spec, target_policy).await {
            Ok(s) => s,
            Err(err) => {
                let _ = write_http_error(&mut client, 502, "Bad Gateway").await;
                return Err(err);
            }
        };
        let handshake_res = match upstream_spec.protocol {
            ProxyProtocol::Http | ProxyProtocol::Https | ProxyProtocol::LoopbackTunnel => {
                http_proxy_connect_handshake(&mut upstream, &target_host, target_port, upstream_creds)
                    .await
            }
            ProxyProtocol::Socks5 => {
                socks5_handshake_connect(&mut upstream, &target_host, target_port, upstream_creds)
                    .await
            }
            ProxyProtocol::Direct => Err(BotBrowserError::PermissionDenied(
                "direct protocol unsupported in bridge".to_owned(),
            )),
        };
        if let Err(err) = handshake_res {
            let _ = write_http_error(&mut client, 502, "Bad Gateway").await;
            return Err(err);
        }

        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .map_err(|e| BotBrowserError::Io(format!("write 200 to local client: {e}")))?;
        if !leftover.is_empty() {
            upstream
                .write_all(&leftover)
                .await
                .map_err(|e| BotBrowserError::Io(format!("write leftover tunnel bytes: {e}")))?;
        }
        relay_until_shutdown(client, upstream, &mut shutdown_rx).await
    } else {
        let (target_host, target_port, origin_path, absolute_uri) =
            match parse_plain_http_target(&parsed.target, &parsed.headers) {
                Ok(v) => v,
                Err(err) => {
                    let _ = write_http_error(&mut client, 400, "Bad Request").await;
                    return Err(err);
                }
            };
        let mut upstream = match connect_upstream_stream(upstream_spec, target_policy).await {
            Ok(s) => s,
            Err(err) => {
                let _ = write_http_error(&mut client, 502, "Bad Gateway").await;
                return Err(err);
            }
        };

        let outbound_head = match upstream_spec.protocol {
            ProxyProtocol::Socks5 => {
                if let Err(err) = socks5_handshake_connect(
                    &mut upstream,
                    &target_host,
                    target_port,
                    upstream_creds,
                )
                .await
                {
                    let _ = write_http_error(&mut client, 502, "Bad Gateway").await;
                    return Err(err);
                }
                rebuild_http_request_head(
                    &parsed.method,
                    &origin_path,
                    &parsed.version,
                    &parsed.headers,
                    &target_host,
                    target_port,
                    None,
                )
            }
            ProxyProtocol::Http | ProxyProtocol::Https | ProxyProtocol::LoopbackTunnel => {
                rebuild_http_request_head(
                    &parsed.method,
                    &absolute_uri,
                    &parsed.version,
                    &parsed.headers,
                    &target_host,
                    target_port,
                    upstream_creds,
                )
            }
            ProxyProtocol::Direct => {
                let _ = write_http_error(&mut client, 502, "Bad Gateway").await;
                return Err(BotBrowserError::PermissionDenied(
                    "direct protocol unsupported in bridge".to_owned(),
                ));
            }
        };

        upstream
            .write_all(outbound_head.as_bytes())
            .await
            .map_err(|e| BotBrowserError::Io(format!("upstream HTTP head write: {e}")))?;
        if !leftover.is_empty() {
            upstream
                .write_all(&leftover)
                .await
                .map_err(|e| BotBrowserError::Io(format!("upstream HTTP body write: {e}")))?;
        }
        upstream
            .flush()
            .await
            .map_err(|e| BotBrowserError::Io(format!("upstream HTTP flush: {e}")))?;

        relay_until_shutdown(client, upstream, &mut shutdown_rx).await
    }
}

async fn relay_until_shutdown<U>(
    mut client: TcpStream,
    mut upstream: U,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<(), BotBrowserError>
where
    U: AsyncRead + AsyncWrite + Unpin,
{
    tokio::select! {
        biased;
        _ = wait_for_shutdown(shutdown_rx) => {
            let _ = client.shutdown().await;
            let _ = upstream.shutdown().await;
            Ok(())
        }
        res = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {
            res.map(|_| ()).map_err(|e| BotBrowserError::Io(format!("proxy relay error: {e}")))
        }
    }
}

async fn wait_for_shutdown(shutdown_rx: &mut watch::Receiver<bool>) {
    if *shutdown_rx.borrow() {
        return;
    }
    while shutdown_rx.changed().await.is_ok() {
        if *shutdown_rx.borrow() {
            return;
        }
    }
}

async fn resolve_and_validate_proxy_addrs(
    spec: &ProxyProfileSpec,
    policy: UpstreamTargetPolicy,
    lookup_timeout: Duration,
) -> Result<Vec<SocketAddr>, BotBrowserError> {
    match spec.protocol {
        ProxyProtocol::LoopbackTunnel => {
            if !is_strict_loopback_ip(&spec.host) {
                return Err(BotBrowserError::PermissionDenied(
                    "loopback_tunnel upstream must be a strict loopback IP literal".to_owned(),
                ));
            }
            let unbracketed = spec
                .host
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']');
            let ip: IpAddr = unbracketed.parse().map_err(|_| {
                BotBrowserError::PermissionDenied("invalid loopback IP literal".to_owned())
            })?;
            Ok(vec![SocketAddr::new(ip, spec.port)])
        }
        ProxyProtocol::Http | ProxyProtocol::Https | ProxyProtocol::Socks5 => {
            let addrs: Vec<SocketAddr> = tokio::time::timeout(
                lookup_timeout,
                tokio::net::lookup_host((spec.host.as_str(), spec.port)),
            )
            .await
            .map_err(|_| {
                BotBrowserError::Unavailable("upstream proxy DNS lookup timed out".to_owned())
            })?
            .map_err(|e| {
                BotBrowserError::Unavailable(format!("upstream proxy DNS lookup failed: {e}"))
            })?
            .collect();

            if matches!(policy, UpstreamTargetPolicy::EnforcePublicIp) {
                validate_resolved_proxy_addrs(&spec.host, &addrs)?;
            } else if addrs.is_empty() {
                return Err(BotBrowserError::Unavailable(
                    "upstream proxy DNS resolved to zero addresses".to_owned(),
                ));
            }
            Ok(addrs)
        }
        ProxyProtocol::Direct => Err(BotBrowserError::PermissionDenied(
            "direct proxy protocol cannot connect upstream".to_owned(),
        )),
    }
}

async fn connect_upstream_stream(
    spec: &ProxyProfileSpec,
    policy: UpstreamTargetPolicy,
) -> Result<UpstreamStream, BotBrowserError> {
    let tcp = connect_upstream(spec, policy).await?;
    if spec.protocol == ProxyProtocol::Https {
        let clean_host = spec
            .host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']');
        let server_name = ServerName::try_from(clean_host.to_owned()).map_err(|_| {
            BotBrowserError::PermissionDenied(format!(
                "invalid TLS SNI server name for HTTPS upstream proxy `{}`",
                spec.host
            ))
        })?;
        let connector = upstream_tls_connector()?;
        let tls_stream =
            tokio::time::timeout(UPSTREAM_CONNECT_TIMEOUT, connector.connect(server_name, tcp))
                .await
                .map_err(|_| {
                    BotBrowserError::Unavailable(format!(
                        "HTTPS upstream proxy TLS handshake timed out for {}:{}",
                        spec.host, spec.port
                    ))
                })?
                .map_err(|e| {
                    BotBrowserError::Unavailable(format!(
                        "HTTPS upstream proxy TLS handshake failed for {}:{} ({e})",
                        spec.host, spec.port
                    ))
                })?;
        Ok(UpstreamStream::Tls(Box::new(tls_stream)))
    } else {
        Ok(UpstreamStream::Plain(tcp))
    }
}

async fn connect_upstream(
    spec: &ProxyProfileSpec,
    policy: UpstreamTargetPolicy,
) -> Result<TcpStream, BotBrowserError> {
    let resolved_addrs =
        resolve_and_validate_proxy_addrs(spec, policy, UPSTREAM_CONNECT_TIMEOUT).await?;

    let mut last_err = None;
    for addr in resolved_addrs {
        match tokio::time::timeout(UPSTREAM_CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Ok(Err(e)) => last_err = Some(e.to_string()),
            Err(_) => last_err = Some("connection timed out".to_owned()),
        }
    }
    Err(BotBrowserError::Unavailable(format!(
        "failed to connect to upstream proxy {}:{} ({})",
        spec.host,
        spec.port,
        last_err.unwrap_or_else(|| "unknown error".to_owned())
    )))
}

fn is_globally_routable_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

async fn read_bounded_http_headers<S: AsyncRead + Unpin>(
    stream: &mut S,
    max_bytes: usize,
) -> Result<(Vec<u8>, Vec<u8>), BotBrowserError> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let deadline = Instant::now() + HEADER_READ_TIMEOUT;
    loop {
        if let Some(pos) = find_header_end(&buf) {
            let split_at = pos + 4;
            let leftover = buf.split_off(split_at);
            return Ok((buf, leftover));
        }
        if buf.len() >= max_bytes {
            return Err(BotBrowserError::PermissionDenied(format!(
                "HTTP proxy header exceeded {max_bytes}-byte limit"
            )));
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(BotBrowserError::Unavailable(
                "HTTP proxy header read timed out".to_owned(),
            ));
        }
        let to_read = chunk.len().min(max_bytes - buf.len());
        let n = tokio::time::timeout(rem, stream.read(&mut chunk[..to_read]))
            .await
            .map_err(|_| BotBrowserError::Unavailable("HTTP proxy header read timed out".to_owned()))?
            .map_err(|e| BotBrowserError::Io(format!("HTTP proxy header read: {e}")))?;
        if n == 0 {
            return Err(BotBrowserError::Io(
                "connection closed before HTTP headers completed".to_owned(),
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

struct ParsedHttpHead {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
}

fn parse_http_request_head(bytes: &[u8]) -> Result<ParsedHttpHead, BotBrowserError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| BotBrowserError::PermissionDenied("non-UTF8 HTTP proxy header".to_owned()))?;
    let mut lines = text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| BotBrowserError::PermissionDenied("empty HTTP request line".to_owned()))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BotBrowserError::PermissionDenied("missing HTTP method".to_owned()))?
        .to_owned();
    let target = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BotBrowserError::PermissionDenied("missing HTTP target".to_owned()))?
        .to_owned();
    let version = parts
        .next()
        .filter(|s| s.starts_with("HTTP/1."))
        .ok_or_else(|| BotBrowserError::PermissionDenied("unsupported HTTP version".to_owned()))?
        .to_owned();

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(BotBrowserError::PermissionDenied(
                "malformed HTTP header line".to_owned(),
            ));
        };
        headers.push((name.trim().to_owned(), value.trim().to_owned()));
    }

    Ok(ParsedHttpHead {
        method,
        target,
        version,
        headers,
    })
}

fn verify_proxy_basic_auth(headers: &[(String, String)], expected_user_pass: &str) -> bool {
    let Some((_, val)) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("proxy-authorization"))
    else {
        return false;
    };
    let mut parts = val.split_whitespace();
    let Some(scheme) = parts.next() else {
        return false;
    };
    let Some(encoded) = parts.next() else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("basic") || parts.next().is_some() {
        return false;
    }
    let Ok(decoded) = BASE64_STANDARD.decode(encoded).map(Zeroizing::new) else {
        return false;
    };
    constant_time_eq(&decoded, expected_user_pass.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn parse_connect_authority(target: &str) -> Result<(String, u16), BotBrowserError> {
    let trimmed = target.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(BotBrowserError::PermissionDenied(
            "invalid CONNECT authority".to_owned(),
        ));
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((host, port_str)) = rest.split_once("]:") else {
            return Err(BotBrowserError::PermissionDenied(
                "invalid IPv6 CONNECT authority".to_owned(),
            ));
        };
        let port: u16 = port_str.parse().map_err(|_| {
            BotBrowserError::PermissionDenied("invalid IPv6 CONNECT port".to_owned())
        })?;
        if host.is_empty() || port == 0 {
            return Err(BotBrowserError::PermissionDenied(
                "empty IPv6 host or zero port".to_owned(),
            ));
        }
        return Ok((host.to_owned(), port));
    }
    let Some((host, port_str)) = trimmed.rsplit_once(':') else {
        return Err(BotBrowserError::PermissionDenied(
            "CONNECT authority missing port".to_owned(),
        ));
    };
    let port: u16 = port_str
        .parse()
        .map_err(|_| BotBrowserError::PermissionDenied("invalid CONNECT port".to_owned()))?;
    if host.is_empty() || port == 0 {
        return Err(BotBrowserError::PermissionDenied(
            "empty CONNECT host or zero port".to_owned(),
        ));
    }
    Ok((host.to_owned(), port))
}

fn parse_plain_http_target(
    target: &str,
    headers: &[(String, String)],
) -> Result<(String, u16, String, String), BotBrowserError> {
    if target.starts_with("http://") || target.starts_with("HTTP://") {
        let parsed = url::Url::parse(target).map_err(|e| {
            BotBrowserError::PermissionDenied(format!("invalid HTTP proxy URL: {e}"))
        })?;
        let host = parsed
            .host_str()
            .ok_or_else(|| BotBrowserError::PermissionDenied("missing HTTP URL host".to_owned()))?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let port = parsed.port_or_known_default().unwrap_or(80);
        let mut origin_path = parsed.path().to_owned();
        if origin_path.is_empty() {
            origin_path.push('/');
        }
        if let Some(q) = parsed.query() {
            origin_path.push('?');
            origin_path.push_str(q);
        }
        return Ok((host, port, origin_path, target.to_owned()));
    }

    // Origin-form fallback using Host header.
    let host_hdr = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("host"))
        .map(|(_, v)| v.as_str())
        .ok_or_else(|| {
            BotBrowserError::PermissionDenied("HTTP request missing Host header".to_owned())
        })?;
    let (host, port) = if let Ok(v) = parse_connect_authority(host_hdr) {
        v
    } else {
        (host_hdr.trim().to_owned(), 80u16)
    };
    let origin_path = if target.starts_with('/') {
        target.to_owned()
    } else {
        format!("/{target}")
    };
    let abs_uri = if port == 80 {
        format!("http://{}{}", format_host_for_url(&host), origin_path)
    } else {
        format!("http://{}:{}{}", format_host_for_url(&host), port, origin_path)
    };
    Ok((host, port, origin_path, abs_uri))
}

fn rebuild_http_request_head(
    method: &str,
    target: &str,
    version: &str,
    headers: &[(String, String)],
    target_host: &str,
    target_port: u16,
    upstream_creds: Option<&ProxyCredentials>,
) -> Zeroizing<String> {
    let mut out = Zeroizing::new(format!("{method} {target} {version}\r\n"));
    let mut has_host = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("proxy-authorization")
            || k.eq_ignore_ascii_case("proxy-connection")
            || k.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        if k.eq_ignore_ascii_case("host") {
            has_host = true;
        }
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
        out.push_str("\r\n");
    }
    if !has_host {
        let host_val = if target_port == 80 {
            format_host_for_url(target_host)
        } else {
            format_authority(target_host, target_port)
        };
        out.push_str("Host: ");
        out.push_str(&host_val);
        out.push_str("\r\n");
    }
    if let Some(c) = upstream_creds {
        let token = encode_basic_auth(&c.username, &c.password);
        out.push_str("Proxy-Authorization: Basic ");
        out.push_str(&token);
        out.push_str("\r\n");
    }
    out.push_str("Connection: close\r\n\r\n");
    out
}

fn format_host_for_url(host: &str) -> String {
    let clean = host.trim().trim_start_matches('[').trim_end_matches(']');
    if clean.contains(':') {
        format!("[{clean}]")
    } else {
        clean.to_owned()
    }
}

fn format_authority(host: &str, port: u16) -> String {
    format!("{}:{port}", format_host_for_url(host))
}

fn encode_basic_auth(username: &str, password: &str) -> Zeroizing<String> {
    let combined = Zeroizing::new(format!("{username}:{password}"));
    Zeroizing::new(BASE64_STANDARD.encode(combined.as_bytes()))
}

fn generate_random_token_128() -> Result<Zeroizing<String>, BotBrowserError> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|e| {
        BotBrowserError::Crypto(format!("failed to generate proxy bridge token: {e}"))
    })?;
    Ok(Zeroizing::new(hex::encode(bytes)))
}

fn compute_bridge_fingerprint(
    spec: &ProxyProfileSpec,
    creds: Option<&ProxyCredentials>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(spec.protocol.as_str().as_bytes());
    hasher.update(b"|");
    hasher.update(spec.host.as_bytes());
    hasher.update(b"|");
    hasher.update(spec.port.to_be_bytes());
    hasher.update(b"|");
    hasher.update(if spec.remote_dns { b"1" } else { b"0" });
    hasher.update(if spec.fail_closed { b"1" } else { b"0" });
    if let Some(c) = creds {
        hasher.update(b"|auth|");
        hasher.update(c.username.as_bytes());
        hasher.update(b"\0");
        hasher.update(c.password.as_bytes());
    }
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

async fn write_http_error(stream: &mut TcpStream, code: u16, reason: &str) -> std::io::Result<()> {
    let msg = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(msg.as_bytes()).await?;
    stream.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Mutex as AsyncMutex;

    #[tokio::test]
    async fn local_proxy_bridge_http_connect_and_plain_http_with_407_and_shutdown() {
        // Start mock upstream HTTP proxy on 127.0.0.1 requiring Basic auth ("up_user":"up_pass").
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
        let upstream_port = upstream_listener.local_addr().unwrap().port();
        let expected_up_auth = format!(
            "Basic {}",
            BASE64_STANDARD.encode("up_user:up_pass")
        );
        let upstream_seen = Arc::new(AsyncMutex::new(Vec::<String>::new()));
        let seen_clone = Arc::clone(&upstream_seen);
        let up_auth_clone = expected_up_auth.clone();

        let upstream_task = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = upstream_listener.accept().await.expect("accept upstream");
                let (hdr, _extra) = read_bounded_http_headers(&mut sock, 16 * 1024)
                    .await
                    .expect("read upstream req");
                let head = String::from_utf8(hdr).unwrap();
                assert!(
                    head.contains(&format!("Proxy-Authorization: {up_auth_clone}")),
                    "upstream proxy must receive configured upstream Basic auth, got: {head}"
                );
                let first_line = head.lines().next().unwrap_or("").to_owned();
                seen_clone.lock().await.push(first_line.clone());
                if first_line.starts_with("CONNECT ") {
                    sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await
                        .unwrap();
                    let mut buf = [0u8; 32];
                    let n = sock.read(&mut buf).await.unwrap();
                    sock.write_all(b"ECHO:").await.unwrap();
                    sock.write_all(&buf[..n]).await.unwrap();
                } else {
                    sock.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nPLAIN-OK!",
                    )
                    .await
                    .unwrap();
                }
            }
        });

        let spec = ProxyProfileSpec {
            protocol: ProxyProtocol::Http,
            host: "127.0.0.1".to_owned(),
            port: upstream_port,
            credential_ref: Some("vault:proxy:fp_test".to_owned()),
            has_credentials: true,
            bypass_list: Vec::new(),
            remote_dns: true,
            fail_closed: true,
        };
        let bridge = LocalProxyBridge::start_for_loopback_test(
            "fp_test",
            spec,
            Some(ProxyCredentials {
                username: "up_user".to_owned(),
                password: "up_pass".to_owned(),
            }),
        )
        .await
        .expect("start local bridge");

        let cfg = bridge.remote_proxy_config();
        assert_eq!(cfg.host, "127.0.0.1");
        assert_eq!(cfg.realm.as_deref(), Some(PROXY_BRIDGE_REALM));
        validate_proxy_endpoint(
            &cfg.host,
            cfg.port,
            cfg.username.as_deref(),
            cfg.password.as_deref(),
        )
        .expect("bridge config must satisfy browser_policy::validate_proxy_endpoint");

        // 1. Unauthenticated client MUST receive 407 Proxy Authentication Required.
        {
            let mut raw = TcpStream::connect(bridge.local_addr()).await.unwrap();
            raw.write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
                .await
                .unwrap();
            let mut resp = Vec::new();
            raw.read_to_end(&mut resp).await.unwrap();
            let resp_str = String::from_utf8_lossy(&resp);
            assert!(
                resp_str.starts_with("HTTP/1.1 407 Proxy Authentication Required"),
                "expected 407, got: {resp_str}"
            );
            assert!(resp_str.contains(PROXY_BRIDGE_REALM));
        }

        let local_auth = BASE64_STANDARD.encode(format!(
            "{}:{}",
            cfg.username.as_deref().unwrap(),
            cfg.password.as_deref().unwrap()
        ));

        // 2. Authenticated CONNECT tunnels bidirectionally through upstream HTTP proxy.
        {
            let mut client = TcpStream::connect(bridge.local_addr()).await.unwrap();
            let req = format!(
                "CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\nProxy-Authorization: Basic {local_auth}\r\n\r\n"
            );
            client.write_all(req.as_bytes()).await.unwrap();
            let (hdr, _) = read_bounded_http_headers(&mut client, 4096).await.unwrap();
            assert!(String::from_utf8_lossy(&hdr).starts_with("HTTP/1.1 200"));
            client.write_all(b"hello-tls").await.unwrap();
            let mut echoed = [0u8; 14];
            client.read_exact(&mut echoed).await.unwrap();
            assert_eq!(&echoed, b"ECHO:hello-tls");
        }

        // 3. Authenticated plain HTTP forwards cleanly with upstream Basic auth.
        {
            let mut client = TcpStream::connect(bridge.local_addr()).await.unwrap();
            let req = format!(
                "GET http://example.com/hello HTTP/1.1\r\nHost: example.com\r\nProxy-Authorization: Basic {local_auth}\r\n\r\n"
            );
            client.write_all(req.as_bytes()).await.unwrap();
            let mut resp = Vec::new();
            client.read_to_end(&mut resp).await.unwrap();
            let resp_str = String::from_utf8_lossy(&resp);
            assert!(resp_str.ends_with("PLAIN-OK!"), "got: {resp_str}");
        }

        upstream_task.await.unwrap();
        let seen = upstream_seen.lock().await;
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0], "CONNECT example.com:443 HTTP/1.1");
        assert_eq!(seen[1], "GET http://example.com/hello HTTP/1.1");

        // 4. Fail-closed shutdown stops listening immediately.
        let addr = bridge.local_addr();
        bridge.shutdown();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(bridge.is_stopped());
        assert!(TcpStream::connect(addr).await.is_err());
    }

    #[tokio::test]
    async fn local_proxy_bridge_socks5_rfc1928_rfc1929_remote_dns_atyp_0x03() {
        // Mock SOCKS5 server requiring RFC 1929 auth ("s5user"/"s5pass") and asserting ATYP == 0x03.
        let s5_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock socks5");
        let s5_port = s5_listener.local_addr().unwrap().port();
        let observed_domains = Arc::new(AsyncMutex::new(Vec::<(u8, String, u16)>::new()));
        let domains_clone = Arc::clone(&observed_domains);

        let s5_task = tokio::spawn(async move {
            for idx in 0..2 {
                let (mut sock, _) = s5_listener.accept().await.expect("accept socks5");
                // Read greeting
                let mut g = [0u8; 2];
                sock.read_exact(&mut g).await.unwrap();
                assert_eq!(g[0], 0x05);
                let mut methods = vec![0u8; usize::from(g[1])];
                sock.read_exact(&mut methods).await.unwrap();
                if idx == 0 {
                    // Require RFC 1929 auth
                    assert!(methods.contains(&0x02));
                    sock.write_all(&[0x05, 0x02]).await.unwrap();
                    let mut ah = [0u8; 2];
                    sock.read_exact(&mut ah).await.unwrap();
                    assert_eq!(ah[0], 0x01);
                    let mut user = vec![0u8; usize::from(ah[1])];
                    sock.read_exact(&mut user).await.unwrap();
                    let mut plen = [0u8; 1];
                    sock.read_exact(&mut plen).await.unwrap();
                    let mut pass = vec![0u8; usize::from(plen[0])];
                    sock.read_exact(&mut pass).await.unwrap();
                    assert_eq!(user, b"s5user");
                    assert_eq!(pass, b"s5pass");
                    sock.write_all(&[0x01, 0x00]).await.unwrap();
                } else {
                    // Accept No-Auth
                    assert!(methods.contains(&0x00));
                    sock.write_all(&[0x05, 0x00]).await.unwrap();
                }

                // Read CONNECT request and strictly verify ATYP == 0x03 (remote DNS!)
                let mut req_hdr = [0u8; 4];
                sock.read_exact(&mut req_hdr).await.unwrap();
                assert_eq!(req_hdr[0], 0x05);
                assert_eq!(req_hdr[1], 0x01); // CONNECT
                assert_eq!(req_hdr[3], 0x03, "MUST use ATYP=0x03 Domain Name for remote DNS!");
                let mut dlen = [0u8; 1];
                sock.read_exact(&mut dlen).await.unwrap();
                let mut domain = vec![0u8; usize::from(dlen[0])];
                sock.read_exact(&mut domain).await.unwrap();
                let mut port_bytes = [0u8; 2];
                sock.read_exact(&mut port_bytes).await.unwrap();
                let port = u16::from_be_bytes(port_bytes);
                domains_clone.lock().await.push((
                    req_hdr[3],
                    String::from_utf8(domain).unwrap(),
                    port,
                ));

                // Reply success with 0.0.0.0:0 bound address
                sock.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await
                    .unwrap();

                if idx == 0 {
                    let mut payload = [0u8; 7];
                    sock.read_exact(&mut payload).await.unwrap();
                    assert_eq!(&payload, b"S5-PING");
                    sock.write_all(b"S5-PONG").await.unwrap();
                } else {
                    let (http_hdr, _) = read_bounded_http_headers(&mut sock, 8192).await.unwrap();
                    let head = String::from_utf8(http_hdr).unwrap();
                    assert!(
                        head.starts_with("GET /ip HTTP/1.1\r\n"),
                        "SOCKS5 plain HTTP must rewrite to origin-form, got: {head}"
                    );
                    sock.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nS5-OK",
                    )
                    .await
                    .unwrap();
                }
            }
        });

        let spec = ProxyProfileSpec {
            protocol: ProxyProtocol::Socks5,
            host: "127.0.0.1".to_owned(),
            port: s5_port,
            credential_ref: Some("vault:proxy:fp_s5".to_owned()),
            has_credentials: true,
            bypass_list: Vec::new(),
            remote_dns: true,
            fail_closed: true,
        };
        let bridge = LocalProxyBridge::start_for_loopback_test(
            "fp_s5",
            spec,
            Some(ProxyCredentials {
                username: "s5user".to_owned(),
                password: "s5pass".to_owned(),
            }),
        )
        .await
        .expect("start socks5 bridge");
        let cfg = bridge.remote_proxy_config();
        let local_auth = BASE64_STANDARD.encode(format!(
            "{}:{}",
            cfg.username.as_deref().unwrap(),
            cfg.password.as_deref().unwrap()
        ));

        // 1. HTTPS CONNECT via SOCKS5 + RFC 1929 auth to unresolvable domain (proves zero local DNS!)
        {
            let mut client = TcpStream::connect(bridge.local_addr()).await.unwrap();
            let req = format!(
                "CONNECT nonexistent.remote-dns-only.invalid:443 HTTP/1.1\r\n\
                 Host: nonexistent.remote-dns-only.invalid:443\r\n\
                 Proxy-Authorization: Basic {local_auth}\r\n\r\n"
            );
            client.write_all(req.as_bytes()).await.unwrap();
            let (hdr, _) = read_bounded_http_headers(&mut client, 4096).await.unwrap();
            assert!(String::from_utf8_lossy(&hdr).starts_with("HTTP/1.1 200"));
            client.write_all(b"S5-PING").await.unwrap();
            let mut pong = [0u8; 7];
            client.read_exact(&mut pong).await.unwrap();
            assert_eq!(&pong, b"S5-PONG");
        }

        // 2. Plain HTTP via SOCKS5 No-Auth with ATYP=0x03
        {
            let mut client = TcpStream::connect(bridge.local_addr()).await.unwrap();
            let req = format!(
                "GET http://remote-http.invalid/ip HTTP/1.1\r\n\
                 Host: remote-http.invalid\r\n\
                 Proxy-Authorization: Basic {local_auth}\r\n\r\n"
            );
            client.write_all(req.as_bytes()).await.unwrap();
            let mut resp = Vec::new();
            client.read_to_end(&mut resp).await.unwrap();
            assert!(String::from_utf8_lossy(&resp).ends_with("S5-OK"));
        }

        s5_task.await.unwrap();
        let domains = observed_domains.lock().await;
        assert_eq!(
            domains.as_slice(),
            &[
                (0x03, "nonexistent.remote-dns-only.invalid".to_owned(), 443),
                (0x03, "remote-http.invalid".to_owned(), 80),
            ]
        );
        bridge.shutdown();
    }

    #[test]
    fn parse_exit_geo_json_supports_ipwhois_and_ipapi_formats() {
        let ipwhois = serde_json::json!({
            "ip": "203.0.113.42",
            "success": true,
            "country_code": "JP",
            "latitude": 35.6895,
            "longitude": 139.6917,
            "timezone": { "id": "Asia/Tokyo" }
        });
        let parsed = parse_exit_geo_json(&ipwhois).expect("ipwho.is parse");
        assert_eq!(parsed.exit_ip.as_deref(), Some("203.0.113.42"));
        assert_eq!(parsed.country_code.as_deref(), Some("JP"));
        assert_eq!(parsed.timezone.as_deref(), Some("Asia/Tokyo"));
        assert_eq!(parsed.locale.as_deref(), Some("ja-JP"));

        let ipapi = serde_json::json!({
            "ip": "198.51.100.7",
            "country_code": "US",
            "timezone": "America/New_York",
            "latitude": 40.7128,
            "longitude": -74.0060
        });
        let parsed2 = parse_exit_geo_json(&ipapi).expect("ipapi.co parse");
        assert_eq!(parsed2.timezone.as_deref(), Some("America/New_York"));
        assert_eq!(parsed2.locale.as_deref(), Some("en-US"));

        let failed = serde_json::json!({ "success": false, "message": "rate limited" });
        assert!(parse_exit_geo_json(&failed).is_none());
    }

    #[tokio::test]
    async fn local_proxy_bridge_https_performs_tls_handshake_and_never_sends_plaintext_creds() {
        // Raw non-TLS TCP listener capturing exact first bytes sent by the bridge for ProxyProtocol::Https.
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind raw tcp");
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(AsyncMutex::new(Vec::<Vec<u8>>::new()));
        let captured_srv = Arc::clone(&captured);

        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.expect("accept raw tcp");
                let mut buf = vec![0u8; 2048];
                let n = tokio::time::timeout(Duration::from_secs(3), sock.read(&mut buf))
                    .await
                    .expect("read timeout")
                    .expect("read first bytes");
                buf.truncate(n);
                captured_srv.lock().await.push(buf);
                // Reply with non-TLS plaintext HTTP so TLS handshake must fail closed immediately.
                let _ = sock
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await;
                let _ = sock.shutdown().await;
            }
        });

        let secret_user = "tls_upstream_user_99";
        let secret_pass = "TlsUpstreamSecretPass_7788!";
        let spec = ProxyProfileSpec {
            protocol: ProxyProtocol::Https,
            host: "127.0.0.1".to_owned(),
            port,
            credential_ref: Some("vault:proxy:fp_https".to_owned()),
            has_credentials: true,
            bypass_list: Vec::new(),
            remote_dns: true,
            fail_closed: true,
        };
        let bridge = LocalProxyBridge::start_for_loopback_test(
            "fp_https",
            spec,
            Some(ProxyCredentials {
                username: secret_user.to_owned(),
                password: secret_pass.to_owned(),
            }),
        )
        .await
        .expect("start https proxy bridge");

        let cfg = bridge.remote_proxy_config();
        let local_auth = BASE64_STANDARD.encode(format!(
            "{}:{}",
            cfg.username.as_deref().unwrap(),
            cfg.password.as_deref().unwrap()
        ));

        // 1. CONNECT to HTTPS upstream proxy -> bridge MUST send TLS ClientHello and fail closed with 502 on non-TLS server.
        {
            let mut client = TcpStream::connect(bridge.local_addr()).await.unwrap();
            let req = format!(
                "CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\nProxy-Authorization: Basic {local_auth}\r\n\r\n"
            );
            client.write_all(req.as_bytes()).await.unwrap();
            let mut resp = Vec::new();
            client.read_to_end(&mut resp).await.unwrap();
            let resp_str = String::from_utf8_lossy(&resp);
            assert!(
                resp_str.starts_with("HTTP/1.1 502 Bad Gateway"),
                "non-TLS upstream on ProxyProtocol::Https must fail closed with 502, got: {resp_str}"
            );
        }

        // 2. Plain HTTP request over HTTPS upstream proxy -> likewise TLS ClientHello + 502 fail closed.
        {
            let mut client = TcpStream::connect(bridge.local_addr()).await.unwrap();
            let req = format!(
                "GET http://example.com/path HTTP/1.1\r\nHost: example.com\r\nProxy-Authorization: Basic {local_auth}\r\n\r\n"
            );
            client.write_all(req.as_bytes()).await.unwrap();
            let mut resp = Vec::new();
            client.read_to_end(&mut resp).await.unwrap();
            let resp_str = String::from_utf8_lossy(&resp);
            assert!(
                resp_str.starts_with("HTTP/1.1 502 Bad Gateway"),
                "plain HTTP to non-TLS HTTPS-proxy upstream must fail closed with 502, got: {resp_str}"
            );
        }

        srv.await.unwrap();
        let frames = captured.lock().await;
        assert_eq!(frames.len(), 2);
        let upstream_b64 = BASE64_STANDARD.encode(format!("{secret_user}:{secret_pass}"));
        for (idx, frame) in frames.iter().enumerate() {
            assert!(
                frame.len() >= 5 && frame[0] == 0x16 && frame[1] == 0x03,
                "attempt #{idx} must initiate TLS ClientHello (0x16 0x03 ...), got prefix {:?}",
                &frame[..frame.len().min(16)]
            );
            let lossy = String::from_utf8_lossy(frame);
            assert!(!lossy.contains("CONNECT "), "must never send plaintext CONNECT on ProxyProtocol::Https");
            assert!(!lossy.contains("Proxy-Authorization"), "must never leak Proxy-Authorization in cleartext");
            assert!(!lossy.contains(secret_user), "must never leak upstream username in cleartext");
            assert!(!lossy.contains(secret_pass), "must never leak upstream password in cleartext");
            assert!(!lossy.contains(&upstream_b64), "must never leak base64 upstream credentials in cleartext");
        }
        bridge.shutdown();
    }

    #[tokio::test]
    async fn probe_exit_geo_and_resolved_addrs_block_dns_rebinding_non_public_ips() {
        // Empty resolution fails closed.
        assert!(matches!(
            validate_resolved_proxy_addrs("proxy.example.com", &[]),
            Err(BotBrowserError::Unavailable(_))
        ));

        // Pure public IPs pass.
        let public_addrs: Vec<SocketAddr> = vec![
            "1.1.1.1:8080".parse().unwrap(),
            "[2606:4700:4700::1111]:8080".parse().unwrap(),
        ];
        validate_resolved_proxy_addrs("proxy.example.com", &public_addrs)
            .expect("globally routable IPs must pass");

        // Any non-public resolved IP (including mixed [public, private] DNS answers) MUST be refused!
        let blocked_cases = [
            "127.0.0.1:8080",
            "169.254.169.254:80",
            "10.0.0.1:1080",
            "172.16.0.1:1080",
            "192.168.1.1:1080",
            "100.64.0.1:1080",
            "[::1]:8080",
            "[fd00:ec2::254]:80",
            "[::ffff:127.0.0.1]:8080",
        ];
        for raw in blocked_cases {
            let bad: SocketAddr = raw.parse().unwrap();
            let mixed = vec!["1.1.1.1:8080".parse().unwrap(), bad];
            let res = validate_resolved_proxy_addrs("rebind.example.com", &mixed);
            assert!(
                matches!(res, Err(BotBrowserError::PermissionDenied(_))),
                "DNS rebinding resolution including {raw} MUST be rejected, got: {res:?}"
            );
        }

        // probe_exit_geo enforces validate_account_proxy_spec + public-IP resolution check.
        let imds_spec = ProxyProfileSpec {
            protocol: ProxyProtocol::Http,
            host: "169.254.169.254".to_owned(),
            port: 80,
            credential_ref: None,
            has_credentials: false,
            bypass_list: vec![],
            remote_dns: true,
            fail_closed: true,
        };
        assert!(matches!(
            probe_exit_geo(&imds_spec, None, Duration::from_secs(2)).await,
            Err(BotBrowserError::PermissionDenied(_))
        ));
    }
}
