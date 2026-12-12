//! SSRF-hardened, remote-DNS, fail-closed account proxy validation for Layer 0 (`browser-policy`).

use std::error::Error;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::fingerprint::{ProxyProfileSpec, ProxyProtocol};
use crate::network::{
    is_local_or_loopback_host, is_public_ipv4, is_public_ipv6, is_strict_loopback_ip,
    is_valid_dns_label, looks_like_ipv4_number, parse_ipv4_permissive,
};

/// Structured validation errors returned by [`validate_account_proxy_spec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProxyValidationError {
    DirectProfileHasEndpoint,
    InvalidPort,
    EmptyHost,
    InvalidHostSyntax,
    NonPublicHostBlocked,
    LoopbackTunnelRequiresStrictLoopbackIp,
    RemoteDnsRequired,
    FailClosedRequired,
    MissingCredentialRef,
    InvalidCredentialRef,
    InvalidBypassEntry,
}

impl ProxyValidationError {
    /// Stable machine-readable error code for audit reports, RPC errors, and CLI diagnostics.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::DirectProfileHasEndpoint => "FP_PROXY_DIRECT_HAS_ENDPOINT",
            Self::InvalidPort => "FP_PROXY_INVALID_PORT",
            Self::EmptyHost => "FP_PROXY_EMPTY_HOST",
            Self::InvalidHostSyntax => "FP_PROXY_INVALID_HOST_SYNTAX",
            Self::NonPublicHostBlocked => "FP_PROXY_NON_PUBLIC_HOST",
            Self::LoopbackTunnelRequiresStrictLoopbackIp => "FP_PROXY_TUNNEL_NON_LOOPBACK",
            Self::RemoteDnsRequired => "FP_PROXY_REMOTE_DNS_DISABLED",
            Self::FailClosedRequired => "FP_PROXY_NOT_FAIL_CLOSED",
            Self::MissingCredentialRef => "FP_PROXY_MISSING_CREDENTIAL_REF",
            Self::InvalidCredentialRef => "FP_PROXY_INVALID_CREDENTIAL_REF",
            Self::InvalidBypassEntry => "FP_PROXY_INVALID_BYPASS_ENTRY",
        }
    }
}

impl fmt::Display for ProxyValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DirectProfileHasEndpoint => {
                f.write_str("direct proxy profile must not configure a host or non-zero port")
            }
            Self::InvalidPort => f.write_str("proxied profile requires a non-zero TCP port"),
            Self::EmptyHost => f.write_str("proxied profile requires a non-empty proxy host"),
            Self::InvalidHostSyntax => f.write_str(
                "proxy host contains invalid syntax, scheme, credentials, or control characters",
            ),
            Self::NonPublicHostBlocked => f.write_str(
                "public proxy protocol refuses loopback, private RFC1918, CGNAT, link-local/IMDS, or internal hosts",
            ),
            Self::LoopbackTunnelRequiresStrictLoopbackIp => f.write_str(
                "loopback_tunnel protocol requires a strict loopback IP literal (127.0.0.0/8 or ::1)",
            ),
            Self::RemoteDnsRequired => {
                f.write_str("proxied profile must enable remote_dns=true to prevent local DNS leaks")
            }
            Self::FailClosedRequired => {
                f.write_str("proxied profile must enable fail_closed=true to prevent direct-IP fallback")
            }
            Self::MissingCredentialRef => {
                f.write_str("proxy has_credentials=true requires a vault credential_ref")
            }
            Self::InvalidCredentialRef => f.write_str(
                "proxy credential_ref must be an opaque vault key without whitespace, control chars, '@' or '://'",
            ),
            Self::InvalidBypassEntry => f.write_str(
                "proxy bypass_list entry is empty, overlong, or contains control/delimiter characters",
            ),
        }
    }
}

impl Error for ProxyValidationError {}

/// Validates an account [`ProxyProfileSpec`] against SSRF, DNS-leak, fail-closed, and credential
/// hygiene invariants.
pub fn validate_account_proxy_spec(spec: &ProxyProfileSpec) -> Result<(), ProxyValidationError> {
    if let Some(ref cred_ref) = spec.credential_ref {
        let trimmed = cred_ref.trim();
        if trimmed.is_empty()
            || trimmed.len() > 256
            || cred_ref != trimmed
            || trimmed.contains("://")
            || trimmed.contains('@')
            || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(ProxyValidationError::InvalidCredentialRef);
        }
    }
    if spec.has_credentials && spec.credential_ref.is_none() {
        return Err(ProxyValidationError::MissingCredentialRef);
    }

    for entry in &spec.bypass_list {
        if entry.is_empty()
            || entry.len() > 255
            || entry
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | ','))
        {
            return Err(ProxyValidationError::InvalidBypassEntry);
        }
    }

    match spec.protocol {
        ProxyProtocol::Direct => {
            if !spec.host.trim().is_empty() || spec.port != 0 {
                return Err(ProxyValidationError::DirectProfileHasEndpoint);
            }
            Ok(())
        }
        ProxyProtocol::LoopbackTunnel => {
            if spec.port == 0 {
                return Err(ProxyValidationError::InvalidPort);
            }
            if !is_strict_loopback_ip(&spec.host) {
                return Err(ProxyValidationError::LoopbackTunnelRequiresStrictLoopbackIp);
            }
            if !spec.fail_closed {
                return Err(ProxyValidationError::FailClosedRequired);
            }
            Ok(())
        }
        ProxyProtocol::Http | ProxyProtocol::Https | ProxyProtocol::Socks5 => {
            if spec.port == 0 {
                return Err(ProxyValidationError::InvalidPort);
            }
            let host = spec.host.trim();
            if host.is_empty() {
                return Err(ProxyValidationError::EmptyHost);
            }
            if host != spec.host
                || host.len() > 253
                || !host.is_ascii()
                || host.contains("://")
                || host.contains('@')
                || host.contains('/')
                || host.contains('\\')
                || host.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(ProxyValidationError::InvalidHostSyntax);
            }
            if !is_valid_public_proxy_host(host) {
                return Err(ProxyValidationError::NonPublicHostBlocked);
            }
            if !spec.remote_dns {
                return Err(ProxyValidationError::RemoteDnsRequired);
            }
            if !spec.fail_closed {
                return Err(ProxyValidationError::FailClosedRequired);
            }
            Ok(())
        }
    }
}

fn is_valid_public_proxy_host(host: &str) -> bool {
    if is_local_or_loopback_host(host) {
        return false;
    }
    if host.starts_with('[') || host.ends_with(']') {
        let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
            return false;
        };
        if inner.contains('%') {
            return false;
        }
        return inner.parse::<std::net::Ipv6Addr>().is_ok_and(|v6| {
            v6.to_ipv4_mapped().is_none()
                && v6.segments()[..6] != [0; 6]
                && is_public_ipv6(v6)
        });
    }
    if host.contains(':') {
        if host.contains('%') {
            return false;
        }
        return host.parse::<std::net::Ipv6Addr>().is_ok_and(|v6| {
            v6.to_ipv4_mapped().is_none()
                && v6.segments()[..6] != [0; 6]
                && is_public_ipv6(v6)
        });
    }
    if host.contains('%') || host.starts_with('.') || host.contains("..") {
        return false;
    }
    let trimmed = host.strip_suffix('.').unwrap_or(host);
    if trimmed.is_empty() || trimmed.ends_with('.') {
        return false;
    }
    if parse_ipv4_permissive(trimmed).is_some() {
        return trimmed
            .parse::<std::net::Ipv4Addr>()
            .ok()
            .filter(|v4| v4.to_string() == trimmed)
            .is_some_and(is_public_ipv4);
    }
    let labels: Vec<&str> = trimmed.split('.').collect();
    if let Some(last) = labels.last()
        && looks_like_ipv4_number(last)
    {
        return false;
    }
    if labels.len() < 2 || !labels.iter().all(|l| is_valid_dns_label(l)) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "metadata.goog" || lower.ends_with(".metadata.goog") {
        return false;
    }
    let tld = labels.last().copied().unwrap_or("").to_ascii_lowercase();
    !matches!(
        tld.as_str(),
        "localhost"
            | "local"
            | "localdomain"
            | "internal"
            | "arpa"
            | "lan"
            | "home"
            | "corp"
            | "intranet"
            | "private"
            | "localnet"
    )
}
