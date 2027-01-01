#![forbid(unsafe_code)]

//! Stage 0 proxy priority evaluation (`resolve_proxy` / `resolve_proxy_with_options`),
//! strict IP-literal `LoopbackSelfProxyAllowlist` rules, and `ProxyBridgeManager` integration.
//!
//! Avoids touching PR #35's `http_client` / `default_proxy` files while exposing
//! `ProxyResolveOptions::inherited_default` as the explicit handoff slot for process/app
//! default proxy inheritance.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use browser_policy::{
    ProxyProfileSpec, ProxyProtocol, is_strict_loopback_ip, validate_account_proxy_spec,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::engine::protocol::RemoteProxyConfig;
use crate::fingerprint_profiles::ProxyCredentials;
use crate::proxy_bridge::{ProxyBridgeManager, socks5_handshake_connect};
use crate::types::BotBrowserError;

const RELAY_HEADER_LIMIT: usize = 64 * 1024;
const RELAY_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Per-managed-account proxy override evaluated above a fingerprint profile's proxy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AccountProxyOverride {
    /// Inherit proxy from the bound fingerprint profile (or inherited default when profile is `Direct`).
    #[default]
    Inherit,
    /// Explicitly force a direct connection for this account, overriding profile and inherited proxies.
    Direct,
    /// Use a dedicated per-account upstream proxy.
    Custom { spec: ProxyProfileSpec },
}

/// Winning layer in [`resolve_proxy`] / [`resolve_proxy_with_options`] priority evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyResolutionSource {
    AccountProxy,
    AccountDirectOverride,
    ProfileProxy,
    ProfileDirectOverride,
    InheritedDefaultProxy,
    DefaultDirect,
}

/// Explicit allowlist entry permitting a user-owned local proxy daemon on a strict loopback IP literal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopbackProxyAllowRule {
    pub ip: IpAddr,
    pub port: u16,
    pub allowed_protocols: Vec<ProxyProtocol>,
    pub label: String,
}

/// Deny-by-default allowlist for user-owned loopback proxies (`127.0.0.0/8` or `::1`).
///
/// Security invariants:
/// - Only strict loopback IP literals (`ip.is_loopback()`, non-IPv4-mapped) and non-zero ports may be registered.
/// - Hostnames (including `"localhost"`) NEVER match; callers must use strict IP literals to
///   eliminate DNS-rebinding TOCTOU vectors.
/// - Only non-direct proxy protocols (`Http`, `Https`, `Socks5`, `LoopbackTunnel`) may be allowlisted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopbackSelfProxyAllowlist {
    rules: Vec<LoopbackProxyAllowRule>,
}

impl LoopbackSelfProxyAllowlist {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn rules(&self) -> &[LoopbackProxyAllowRule] {
        &self.rules
    }

    /// Registers an explicit `(loopback_ip, port, protocols)` rule for a user-owned local proxy.
    pub fn allow_endpoint(
        &mut self,
        ip: IpAddr,
        port: u16,
        allowed_protocols: Vec<ProxyProtocol>,
        label: impl Into<String>,
    ) -> Result<(), BotBrowserError> {
        if !ip.is_loopback() || matches!(ip, IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some()) {
            return Err(BotBrowserError::PermissionDenied(format!(
                "loopback proxy allowlist rejected non-strict-loopback IP `{ip}`"
            )));
        }
        if port == 0 {
            return Err(BotBrowserError::PermissionDenied(
                "loopback proxy allowlist rejected port 0".to_owned(),
            ));
        }
        if allowed_protocols.is_empty()
            || allowed_protocols
                .iter()
                .any(|p| *p == ProxyProtocol::Direct)
        {
            return Err(BotBrowserError::PermissionDenied(
                "loopback proxy allowlist requires at least one non-direct ProxyProtocol"
                    .to_owned(),
            ));
        }
        self.rules.retain(|r| !(r.ip == ip && r.port == port));
        self.rules.push(LoopbackProxyAllowRule {
            ip,
            port,
            allowed_protocols,
            label: label.into(),
        });
        Ok(())
    }

    /// Checks whether `(ip, port, protocol)` is explicitly permitted by this allowlist.
    pub fn is_allowed(&self, ip: IpAddr, port: u16, protocol: ProxyProtocol) -> bool {
        if !ip.is_loopback() || port == 0 || protocol == ProxyProtocol::Direct {
            return false;
        }
        self.rules
            .iter()
            .any(|r| r.ip == ip && r.port == port && r.allowed_protocols.contains(&protocol))
    }
}

/// Evaluation options for [`resolve_proxy_with_options`].
#[derive(Debug, Clone, Default)]
pub struct ProxyResolveOptions {
    /// Optional app/process-level inherited default proxy (handoff slot for `http_client` default proxy).
    pub inherited_default: Option<ProxyProfileSpec>,
    /// Explicit allowlist of user-owned loopback proxy endpoints (`127.0.0.0/8` or `::1`).
    pub loopback_allowlist: LoopbackSelfProxyAllowlist,
    /// When `true`, an explicit `ProxyProtocol::Direct` on `profile` blocks inheriting
    /// `inherited_default`. Defaults to `false` so unproxied profiles inherit `inherited_default`.
    pub profile_direct_blocks_inherited: bool,
}

/// Resolved proxy decision produced by [`resolve_proxy`] / [`resolve_proxy_with_options`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedProxyDecision {
    pub effective_spec: ProxyProfileSpec,
    pub source: ProxyResolutionSource,
    /// Populated only when `effective_spec` targets a verified strict loopback IP literal
    /// authorized by `LoopbackSelfProxyAllowlist` (or `ProxyProtocol::LoopbackTunnel`).
    pub allowlisted_loopback_addr: Option<SocketAddr>,
}

impl ResolvedProxyDecision {
    pub fn is_direct(&self) -> bool {
        !self.effective_spec.is_proxied()
    }

    pub fn is_proxied(&self) -> bool {
        self.effective_spec.is_proxied()
    }
}

/// Stage 0 unified proxy resolver evaluating `(profile, account)` with priority:
/// `Account` explicit override (`Custom` / `Direct`) > `Profile` proxied spec > `Direct`.
pub fn resolve_proxy(
    profile: Option<&ProxyProfileSpec>,
    account: Option<&AccountProxyOverride>,
) -> Result<ResolvedProxyDecision, BotBrowserError> {
    resolve_proxy_with_options(profile, account, &ProxyResolveOptions::default())
}

/// Evaluates effective proxy configuration with priority:
/// 1. `account == Some(AccountProxyOverride::Direct)` -> direct (`AccountDirectOverride`)
/// 2. `account == Some(AccountProxyOverride::Custom { spec })` -> account proxy (`AccountProxy`)
/// 3. `profile == Some(spec)` where `spec.is_proxied()` -> profile proxy (`ProfileProxy`)
/// 4. `profile == Some(direct)` when `options.profile_direct_blocks_inherited` -> direct (`ProfileDirectOverride`)
/// 5. `options.inherited_default == Some(spec)` where `spec.is_proxied()` -> inherited (`InheritedDefaultProxy`)
/// 6. Otherwise -> direct (`DefaultDirect`)
pub fn resolve_proxy_with_options(
    profile: Option<&ProxyProfileSpec>,
    account: Option<&AccountProxyOverride>,
    options: &ProxyResolveOptions,
) -> Result<ResolvedProxyDecision, BotBrowserError> {
    match account {
        Some(AccountProxyOverride::Direct) => {
            return Ok(ResolvedProxyDecision {
                effective_spec: direct_proxy_spec(),
                source: ProxyResolutionSource::AccountDirectOverride,
                allowlisted_loopback_addr: None,
            });
        }
        Some(AccountProxyOverride::Custom { spec }) => {
            if !spec.is_proxied() {
                return Ok(ResolvedProxyDecision {
                    effective_spec: direct_proxy_spec(),
                    source: ProxyResolutionSource::AccountDirectOverride,
                    allowlisted_loopback_addr: None,
                });
            }
            let loopback_addr =
                validate_candidate_proxy_spec(spec, &options.loopback_allowlist)?;
            return Ok(ResolvedProxyDecision {
                effective_spec: spec.clone(),
                source: ProxyResolutionSource::AccountProxy,
                allowlisted_loopback_addr: loopback_addr,
            });
        }
        Some(AccountProxyOverride::Inherit) | None => {}
    }

    if let Some(p_spec) = profile {
        if p_spec.is_proxied() {
            let loopback_addr =
                validate_candidate_proxy_spec(p_spec, &options.loopback_allowlist)?;
            return Ok(ResolvedProxyDecision {
                effective_spec: p_spec.clone(),
                source: ProxyResolutionSource::ProfileProxy,
                allowlisted_loopback_addr: loopback_addr,
            });
        }
        if options.profile_direct_blocks_inherited {
            return Ok(ResolvedProxyDecision {
                effective_spec: direct_proxy_spec(),
                source: ProxyResolutionSource::ProfileDirectOverride,
                allowlisted_loopback_addr: None,
            });
        }
    }

    if let Some(inherited) = options.inherited_default.as_ref() {
        if inherited.is_proxied() {
            let loopback_addr =
                validate_candidate_proxy_spec(inherited, &options.loopback_allowlist)?;
            return Ok(ResolvedProxyDecision {
                effective_spec: inherited.clone(),
                source: ProxyResolutionSource::InheritedDefaultProxy,
                allowlisted_loopback_addr: loopback_addr,
            });
        }
    }

    Ok(ResolvedProxyDecision {
        effective_spec: direct_proxy_spec(),
        source: ProxyResolutionSource::DefaultDirect,
        allowlisted_loopback_addr: None,
    })
}

fn direct_proxy_spec() -> ProxyProfileSpec {
    ProxyProfileSpec {
        protocol: ProxyProtocol::Direct,
        host: String::new(),
        port: 0,
        credential_ref: None,
        has_credentials: false,
        bypass_list: Vec::new(),
        remote_dns: true,
        fail_closed: true,
    }
}

fn validate_candidate_proxy_spec(
    spec: &ProxyProfileSpec,
    loopback_allowlist: &LoopbackSelfProxyAllowlist,
) -> Result<Option<SocketAddr>, BotBrowserError> {
    if !spec.is_proxied() {
        return Ok(None);
    }

    if is_strict_loopback_ip(&spec.host) {
        let unbracketed = spec
            .host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']');
        let ip: IpAddr = unbracketed.parse().map_err(|_| {
            BotBrowserError::PermissionDenied("invalid strict loopback IP literal".to_owned())
        })?;
        if spec.port == 0 {
            return Err(BotBrowserError::PermissionDenied(
                "loopback proxy port cannot be 0".to_owned(),
            ));
        }
        if !spec.fail_closed {
            return Err(BotBrowserError::PermissionDenied(
                "loopback self-owned proxy must enforce fail_closed = true".to_owned(),
            ));
        }
        if spec.protocol == ProxyProtocol::Socks5 && !spec.remote_dns {
            return Err(BotBrowserError::PermissionDenied(
                "loopback SOCKS5 self-owned proxy must enforce remote_dns = true".to_owned(),
            ));
        }
        if spec.has_credentials
            && spec
                .credential_ref
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
        {
            return Err(BotBrowserError::PermissionDenied(
                "loopback proxy with has_credentials=true requires non-empty credential_ref"
                    .to_owned(),
            ));
        }

        if spec.protocol == ProxyProtocol::LoopbackTunnel {
            validate_account_proxy_spec(spec).map_err(|e| {
                BotBrowserError::PermissionDenied(format!(
                    "loopback_tunnel proxy spec failed validation ({}): {e}",
                    e.code()
                ))
            })?;
            return Ok(Some(SocketAddr::new(ip, spec.port)));
        }

        if !loopback_allowlist.is_allowed(ip, spec.port, spec.protocol) {
            return Err(BotBrowserError::PermissionDenied(format!(
                "loopback proxy {}:{} ({}) is not authorized in LoopbackSelfProxyAllowlist",
                ip,
                spec.port,
                spec.protocol.as_str()
            )));
        }
        return Ok(Some(SocketAddr::new(ip, spec.port)));
    }

    validate_account_proxy_spec(spec).map_err(|e| {
        BotBrowserError::PermissionDenied(format!(
            "proxy spec failed validation ({}): {e}",
            e.code()
        ))
    })?;
    Ok(None)
}

/// Internal loopback HTTP-to-SOCKS5 adapter used only when an allowlisted loopback self-proxy
/// speaks SOCKS5, allowing `ProxyBridgeManager::ensure_bridge` (`LoopbackTunnel`) to provide
/// unified 128-bit Basic-auth CEF bridging without duplicating `LocalProxyBridge`.
struct LoopbackSocks5TunnelAdapter {
    listen_addr: SocketAddr,
    target_socks5: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for LoopbackSocks5TunnelAdapter {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(h) = self.task.lock().take() {
            h.abort();
        }
    }
}

static LOOPBACK_SOCKS5_ADAPTERS: std::sync::OnceLock<
    Mutex<HashMap<String, Arc<LoopbackSocks5TunnelAdapter>>>,
> = std::sync::OnceLock::new();

fn socks5_adapters() -> &'static Mutex<HashMap<String, Arc<LoopbackSocks5TunnelAdapter>>> {
    LOOPBACK_SOCKS5_ADAPTERS.get_or_init(|| Mutex::new(HashMap::new()))
}

impl ProxyBridgeManager {
    /// Ensures a live [`crate::proxy_bridge::LocalProxyBridge`] matches a Stage 0
    /// [`ResolvedProxyDecision`], reusing `ProxyBridgeManager::ensure_bridge` for both
    /// public upstream proxies and allowlisted loopback self-owned proxies.
    pub async fn ensure_resolved_bridge(
        &self,
        scope_id: &str,
        resolved: &ResolvedProxyDecision,
        creds: Option<&ProxyCredentials>,
    ) -> Result<Option<RemoteProxyConfig>, BotBrowserError> {
        let sid = scope_id.trim();
        if sid.is_empty() {
            return Err(BotBrowserError::Storage(
                "scope_id cannot be empty for resolved proxy bridge".to_owned(),
            ));
        }

        if resolved.is_direct() {
            socks5_adapters().lock().remove(sid);
            self.stop_bridge(sid);
            return Ok(None);
        }

        let Some(loop_addr) = resolved.allowlisted_loopback_addr else {
            socks5_adapters().lock().remove(sid);
            return self.ensure_bridge(sid, &resolved.effective_spec, creds).await;
        };

        if !loop_addr.ip().is_loopback()
            || !is_strict_loopback_ip(&resolved.effective_spec.host)
            || loop_addr.port() == 0
            || loop_addr.port() != resolved.effective_spec.port
        {
            return Err(BotBrowserError::PermissionDenied(
                "resolved loopback proxy address mismatch or non-strict loopback host".to_owned(),
            ));
        }

        match resolved.effective_spec.protocol {
            ProxyProtocol::Http | ProxyProtocol::LoopbackTunnel => {
                socks5_adapters().lock().remove(sid);
                let mut tunnel_spec = resolved.effective_spec.clone();
                tunnel_spec.protocol = ProxyProtocol::LoopbackTunnel;
                tunnel_spec.host = loop_addr.ip().to_string();
                tunnel_spec.port = loop_addr.port();
                self.ensure_bridge(sid, &tunnel_spec, creds).await
            }
            ProxyProtocol::Socks5 => {
                if !resolved.effective_spec.remote_dns {
                    return Err(BotBrowserError::PermissionDenied(
                        "allowlisted loopback SOCKS5 proxy must enforce remote_dns = true"
                            .to_owned(),
                    ));
                }
                let adapter = ensure_socks5_tunnel_adapter(sid, loop_addr, creds.cloned()).await?;
                let tunnel_spec = ProxyProfileSpec {
                    protocol: ProxyProtocol::LoopbackTunnel,
                    host: "127.0.0.1".to_owned(),
                    port: adapter.listen_addr.port(),
                    credential_ref: None,
                    has_credentials: false,
                    bypass_list: resolved.effective_spec.bypass_list.clone(),
                    remote_dns: true,
                    fail_closed: true,
                };
                self.ensure_bridge(sid, &tunnel_spec, None).await
            }
            ProxyProtocol::Https => Err(BotBrowserError::PermissionDenied(
                "TLS-wrapped HTTPS proxy listener on loopback is unsupported; use HTTP or SOCKS5 local listener"
                    .to_owned(),
            )),
            ProxyProtocol::Direct => Ok(None),
        }
    }
}

async fn ensure_socks5_tunnel_adapter(
    scope_id: &str,
    target_socks5: SocketAddr,
    creds: Option<ProxyCredentials>,
) -> Result<Arc<LoopbackSocks5TunnelAdapter>, BotBrowserError> {
    if creds.is_none() {
        if let Some(existing) = socks5_adapters().lock().get(scope_id) {
            if existing.target_socks5 == target_socks5 {
                return Ok(Arc::clone(existing));
            }
        }
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
        BotBrowserError::Io(format!("bind loopback socks5 adapter: {e}"))
    })?;
    let listen_addr = listener.local_addr().map_err(|e| {
        BotBrowserError::Io(format!("read loopback socks5 adapter addr: {e}"))
    })?;
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let shared_creds = creds.map(Arc::new);

    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    if let Ok((stream, _)) = accepted {
                        let c = shared_creds.clone();
                        tokio::spawn(async move {
                            let _ = handle_http_to_socks5_conn(stream, target_socks5, c.as_deref()).await;
                        });
                    }
                }
            }
        }
    });

    let adapter = Arc::new(LoopbackSocks5TunnelAdapter {
        listen_addr,
        target_socks5,
        shutdown_tx,
        task: Mutex::new(Some(task)),
    });
    socks5_adapters()
        .lock()
        .insert(scope_id.to_owned(), Arc::clone(&adapter));
    Ok(adapter)
}

async fn handle_http_to_socks5_conn(
    mut client: TcpStream,
    target_socks5: SocketAddr,
    creds: Option<&ProxyCredentials>,
) -> Result<(), BotBrowserError> {
    let (head_bytes, leftover) = read_headers_bounded(&mut client).await?;
    let text = std::str::from_utf8(&head_bytes)
        .map_err(|_| BotBrowserError::PermissionDenied("non-utf8 relay head".to_owned()))?;
    let mut lines = text.split("\r\n");
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("HTTP/1.1");

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host_port(target)?;
        let mut upstream = TcpStream::connect(target_socks5)
            .await
            .map_err(|e| BotBrowserError::Unavailable(format!("connect local socks5: {e}")))?;
        socks5_handshake_connect(&mut upstream, &host, port, creds).await?;
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .map_err(|e| BotBrowserError::Io(e.to_string()))?;
        if !leftover.is_empty() {
            upstream
                .write_all(&leftover)
                .await
                .map_err(|e| BotBrowserError::Io(e.to_string()))?;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        Ok(())
    } else {
        let parsed = url::Url::parse(target)
            .map_err(|e| BotBrowserError::PermissionDenied(format!("relay url: {e}")))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| BotBrowserError::PermissionDenied("missing url host".to_owned()))?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let port = parsed.port_or_known_default().unwrap_or(80);
        let mut path = parsed.path().to_owned();
        if path.is_empty() {
            path.push('/');
        }
        if let Some(q) = parsed.query() {
            path.push('?');
            path.push_str(q);
        }
        let mut upstream = TcpStream::connect(target_socks5)
            .await
            .map_err(|e| BotBrowserError::Unavailable(format!("connect local socks5: {e}")))?;
        socks5_handshake_connect(&mut upstream, &host, port, creds).await?;
        let mut rebuilt = Zeroizing::new(format!("{method} {path} {version}\r\n"));
        for line in lines {
            if line.is_empty() {
                break;
            }
            rebuilt.push_str(line);
            rebuilt.push_str("\r\n");
        }
        rebuilt.push_str("\r\n");
        upstream
            .write_all(rebuilt.as_bytes())
            .await
            .map_err(|e| BotBrowserError::Io(e.to_string()))?;
        if !leftover.is_empty() {
            upstream
                .write_all(&leftover)
                .await
                .map_err(|e| BotBrowserError::Io(e.to_string()))?;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        Ok(())
    }
}

fn split_host_port(authority: &str) -> Result<(String, u16), BotBrowserError> {
    let trimmed = authority.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((h, p)) = rest.split_once("]:") else {
            return Err(BotBrowserError::PermissionDenied("bad ipv6 authority".to_owned()));
        };
        let port: u16 = p
            .parse()
            .map_err(|_| BotBrowserError::PermissionDenied("bad port".to_owned()))?;
        return Ok((h.to_owned(), port));
    }
    let Some((h, p)) = trimmed.rsplit_once(':') else {
        return Err(BotBrowserError::PermissionDenied("missing port".to_owned()));
    };
    let port: u16 = p
        .parse()
        .map_err(|_| BotBrowserError::PermissionDenied("bad port".to_owned()))?;
    Ok((h.to_owned(), port))
}

async fn read_headers_bounded<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<(Vec<u8>, Vec<u8>), BotBrowserError> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let deadline = Instant::now() + RELAY_READ_TIMEOUT;
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let leftover = buf.split_off(pos + 4);
            return Ok((buf, leftover));
        }
        if buf.len() >= RELAY_HEADER_LIMIT {
            return Err(BotBrowserError::PermissionDenied(
                "relay header limit exceeded".to_owned(),
            ));
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        let to_read = chunk.len().min(RELAY_HEADER_LIMIT - buf.len());
        let n = tokio::time::timeout(rem, stream.read(&mut chunk[..to_read]))
            .await
            .map_err(|_| BotBrowserError::Unavailable("relay read timeout".to_owned()))?
            .map_err(|e| BotBrowserError::Io(e.to_string()))?;
        if n == 0 {
            return Err(BotBrowserError::Io("eof before headers".to_owned()));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

    fn proxy_spec(host: &str, port: u16, protocol: ProxyProtocol) -> ProxyProfileSpec {
        ProxyProfileSpec {
            protocol,
            host: host.to_owned(),
            port,
            credential_ref: None,
            has_credentials: false,
            bypass_list: Vec::new(),
            remote_dns: true,
            fail_closed: true,
        }
    }

    #[test]
    fn stage0_resolve_proxy_priority_and_loopback_allowlist_enforcement() {
        let profile_proxy = proxy_spec("198.51.100.10", 1080, ProxyProtocol::Socks5);
        let account_proxy = proxy_spec("203.0.113.20", 8443, ProxyProtocol::Https);
        let inherited_proxy = proxy_spec("198.51.100.99", 8080, ProxyProtocol::Http);

        let opts = ProxyResolveOptions {
            inherited_default: Some(inherited_proxy),
            ..Default::default()
        };

        // 1. Account::Custom > Profile > InheritedDefault > Direct
        let dec_acc = resolve_proxy_with_options(
            Some(&profile_proxy),
            Some(&AccountProxyOverride::Custom {
                spec: account_proxy,
            }),
            &opts,
        )
        .expect("account custom wins");
        assert_eq!(dec_acc.source, ProxyResolutionSource::AccountProxy);
        assert_eq!(dec_acc.effective_spec.host, "203.0.113.20");

        // 2. Account::Inherit -> ProfileProxy
        let dec_prof = resolve_proxy_with_options(
            Some(&profile_proxy),
            Some(&AccountProxyOverride::Inherit),
            &opts,
        )
        .expect("profile wins");
        assert_eq!(dec_prof.source, ProxyResolutionSource::ProfileProxy);
        assert_eq!(dec_prof.effective_spec.host, "198.51.100.10");

        // 3. Direct profile -> InheritedDefaultProxy (PR #35 alignment)
        let dec_inh = resolve_proxy_with_options(Some(&direct_proxy_spec()), None, &opts)
            .expect("inherits default");
        assert_eq!(dec_inh.source, ProxyResolutionSource::InheritedDefaultProxy);
        assert_eq!(dec_inh.effective_spec.host, "198.51.100.99");

        // 4. Account::Direct overrides both Profile and InheritedDefault!
        let dec_direct = resolve_proxy_with_options(
            Some(&profile_proxy),
            Some(&AccountProxyOverride::Direct),
            &opts,
        )
        .expect("account direct override");
        assert!(dec_direct.is_direct());
        assert_eq!(
            dec_direct.source,
            ProxyResolutionSource::AccountDirectOverride
        );

        // 5. Loopback allowlist deny-by-default & strict IP literal enforcement.
        let local_socks = proxy_spec("127.0.0.1", 7890, ProxyProtocol::Socks5);
        assert!(resolve_proxy(Some(&local_socks), None).is_err());

        let mut allowlist = LoopbackSelfProxyAllowlist::new();
        assert!(
            allowlist
                .allow_endpoint(
                    "10.0.0.1".parse().unwrap(),
                    7890,
                    vec![ProxyProtocol::Socks5],
                    "rfc1918"
                )
                .is_err()
        );
        assert!(
            allowlist
                .allow_endpoint(
                    "::ffff:127.0.0.1".parse().unwrap(),
                    7890,
                    vec![ProxyProtocol::Socks5],
                    "mapped"
                )
                .is_err()
        );
        allowlist
            .allow_endpoint(
                "127.0.0.1".parse().unwrap(),
                7890,
                vec![ProxyProtocol::Socks5],
                "local-mihomo",
            )
            .expect("allow 127.0.0.1:7890");

        let allow_opts = ProxyResolveOptions {
            loopback_allowlist: allowlist,
            ..Default::default()
        };
        let ok_dec = resolve_proxy_with_options(Some(&local_socks), None, &allow_opts)
            .expect("allowlisted loopback socks5 succeeds");
        assert_eq!(
            ok_dec.allowlisted_loopback_addr,
            Some("127.0.0.1:7890".parse().unwrap())
        );

        assert!(
            resolve_proxy_with_options(
                Some(&proxy_spec("127.0.0.1", 7890, ProxyProtocol::Http)),
                None,
                &allow_opts
            )
            .is_err(),
            "unallowlisted protocol on allowed port MUST fail"
        );
        assert!(
            resolve_proxy_with_options(
                Some(&proxy_spec("127.0.0.1", 7891, ProxyProtocol::Socks5)),
                None,
                &allow_opts
            )
            .is_err(),
            "unallowlisted port MUST fail"
        );
        assert!(
            resolve_proxy_with_options(
                Some(&proxy_spec("localhost", 7890, ProxyProtocol::Socks5)),
                None,
                &allow_opts
            )
            .is_err(),
            "DNS hostname `localhost` MUST NEVER match strict IP-literal allowlist"
        );
    }

    #[tokio::test]
    async fn stage0_ensure_resolved_bridge_reuses_proxy_bridge_for_http_and_socks5_loopback() {
        // 1. Allowlisted HTTP self-proxy bridged via ProxyBridgeManager
        let http_up = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_port = http_up.local_addr().unwrap().port();
        let http_srv = tokio::spawn(async move {
            let (mut s, _) = http_up.accept().await.unwrap();
            let (hdr, _) = read_headers_bounded(&mut s).await.unwrap();
            assert!(
                String::from_utf8_lossy(&hdr).starts_with("GET http://example.com/h HTTP/1.1")
            );
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nH-OK!")
                .await
                .unwrap();
        });

        // 2. Allowlisted SOCKS5 self-proxy bridged via ProxyBridgeManager (verifies ATYP=0x03 remote DNS!)
        let s5_up = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let s5_port = s5_up.local_addr().unwrap().port();
        let s5_srv = tokio::spawn(async move {
            let (mut s, _) = s5_up.accept().await.unwrap();
            let mut g = [0u8; 3];
            s.read_exact(&mut g).await.unwrap();
            assert_eq!(&g, &[0x05, 0x01, 0x00]);
            s.write_all(&[0x05, 0x00]).await.unwrap();
            let mut rh = [0u8; 4];
            s.read_exact(&mut rh).await.unwrap();
            assert_eq!(rh[3], 0x03, "MUST preserve ATYP=0x03 remote DNS!");
            let mut dl = [0u8; 1];
            s.read_exact(&mut dl).await.unwrap();
            let mut dom = vec![0u8; usize::from(dl[0]) + 2];
            s.read_exact(&mut dom).await.unwrap();
            s.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
            let (hdr, _) = read_headers_bounded(&mut s).await.unwrap();
            assert!(String::from_utf8_lossy(&hdr).starts_with("GET /s5 HTTP/1.1"));
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nS5-OK!")
                .await
                .unwrap();
        });

        let mut allowlist = LoopbackSelfProxyAllowlist::new();
        allowlist
            .allow_endpoint(
                "127.0.0.1".parse().unwrap(),
                http_port,
                vec![ProxyProtocol::Http],
                "http-self",
            )
            .unwrap();
        allowlist
            .allow_endpoint(
                "127.0.0.1".parse().unwrap(),
                s5_port,
                vec![ProxyProtocol::Socks5],
                "s5-self",
            )
            .unwrap();
        let opts = ProxyResolveOptions {
            loopback_allowlist: allowlist,
            ..Default::default()
        };
        let mgr = ProxyBridgeManager::new();

        // Test HTTP bridge
        let dec_h = resolve_proxy_with_options(
            Some(&proxy_spec("127.0.0.1", http_port, ProxyProtocol::Http)),
            None,
            &opts,
        )
        .unwrap();
        let cfg_h = mgr
            .ensure_resolved_bridge("scope_h", &dec_h, None)
            .await
            .unwrap()
            .unwrap();
        let auth_h = BASE64_STANDARD.encode(format!(
            "{}:{}",
            cfg_h.username.unwrap(),
            cfg_h.password.unwrap()
        ));
        let mut c1 = TcpStream::connect(("127.0.0.1", cfg_h.port)).await.unwrap();
        c1.write_all(
            format!(
                "GET http://example.com/h HTTP/1.1\r\nHost: example.com\r\nProxy-Authorization: Basic {auth_h}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut r1 = Vec::new();
        c1.read_to_end(&mut r1).await.unwrap();
        assert!(String::from_utf8_lossy(&r1).ends_with("H-OK!"));

        // Test SOCKS5 bridge
        let dec_s5 = resolve_proxy_with_options(
            None,
            Some(&AccountProxyOverride::Custom {
                spec: proxy_spec("127.0.0.1", s5_port, ProxyProtocol::Socks5),
            }),
            &opts,
        )
        .unwrap();
        let cfg_s5 = mgr
            .ensure_resolved_bridge("scope_s5", &dec_s5, None)
            .await
            .unwrap()
            .unwrap();
        let auth_s5 = BASE64_STANDARD.encode(format!(
            "{}:{}",
            cfg_s5.username.unwrap(),
            cfg_s5.password.unwrap()
        ));
        let mut c2 = TcpStream::connect(("127.0.0.1", cfg_s5.port)).await.unwrap();
        c2.write_all(
            format!(
                "GET http://remote-only.invalid/s5 HTTP/1.1\r\nHost: remote-only.invalid\r\nProxy-Authorization: Basic {auth_s5}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut r2 = Vec::new();
        c2.read_to_end(&mut r2).await.unwrap();
        assert!(String::from_utf8_lossy(&r2).ends_with("S5-OK!"));

        http_srv.await.unwrap();
        s5_srv.await.unwrap();
        mgr.stop_all();
    }
}
