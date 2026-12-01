//! SSRF unicast/HTTPS guards, hostname authority normalization, domain ban matching,
//! and constant-time Admin HTTP Basic authentication.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use subtle::ConstantTimeEq;
use url::{Host, Url};

use crate::error::{RelayError, RelayResult};

/// Returns `true` if `ip` is a globally routable public unicast IP address.
pub fn is_public_unicast_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_unicast_v4(v4),
        IpAddr::V6(v6) => is_public_unicast_v6(v6),
    }
}

fn is_public_unicast_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    let is_this_network = octets[0] == 0;
    let is_benchmark = octets[0] == 198 && (octets[1] == 18 || octets[1] == 19);
    let is_reserved = octets[0] >= 240;
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_documentation()
        || is_cgnat
        || is_this_network
        || is_benchmark
        || is_reserved)
}

fn is_public_unicast_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_unicast_v4(v4);
    }
    let segs = ip.segments();
    let is_ula = (segs[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
    let is_documentation = segs[0] == 0x2001 && segs[1] == 0x0db8;
    !(ip.is_loopback()
        || ip.is_multicast()
        || ip.is_unspecified()
        || is_ula
        || is_link_local
        || is_documentation)
}

fn is_disallowed_prod_domain(domain: &str) -> bool {
    let lower = domain.trim_end_matches('.').to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower.ends_with(".arpa")
        || lower.ends_with(".onion")
}

/// Validates and normalizes an upstream PDS host (`hostname` or `hostname:port` in `dev_mode`).
///
/// Rejects URL schemes/paths/credentials, empty hosts, and when `!dev_mode`, strictly rejects
/// non-unicast IP literals, bare localhost/internal domains, and non-443 ports if invalid.
pub fn validate_pds_host(raw: &str, dev_mode: bool) -> RelayResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RelayError::InvalidRequest("hostname must not be empty".to_owned()));
    }
    if trimmed.contains("://")
        || trimmed.contains('/')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('@')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(RelayError::InvalidRequest(format!(
            "invalid PDS hostname '{trimmed}': must be host[:port] without scheme, path, or credentials"
        )));
    }

    let probe_scheme = if dev_mode { "http" } else { "https" };
    let parsed = Url::parse(&format!("{probe_scheme}://{trimmed}")).map_err(|e| {
        RelayError::InvalidRequest(format!("invalid PDS hostname '{trimmed}': {e}"))
    })?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(RelayError::InvalidRequest(
            "PDS hostname must not contain userinfo".to_owned(),
        ));
    }

    let host = parsed
        .host()
        .ok_or_else(|| RelayError::InvalidRequest("PDS hostname missing host".to_owned()))?;
    if !dev_mode {
        validate_prod_host(&host)?;
    }

    Ok(format_normalized_authority(&parsed))
}

/// Extracts and normalizes `host[:non-default-port]` from an HTTP/HTTPS/WS/WSS URL.
pub fn extract_url_host_authority(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url.trim()).ok()?;
    Some(format_normalized_authority(&parsed))
}

fn format_normalized_authority(parsed: &Url) -> String {
    let host_str = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    match parsed.port() {
        Some(port) => format!("{host_str}:{port}"),
        None => host_str,
    }
}

fn validate_prod_host(host: &Host<&str>) -> RelayResult<()> {
    match host {
        Host::Ipv4(v4) => {
            if !is_public_unicast_v4(*v4) {
                return Err(RelayError::InvalidRequest(format!(
                    "SSRF blocked non-unicast IPv4 host '{v4}'"
                )));
            }
        }
        Host::Ipv6(v6) => {
            if !is_public_unicast_v6(*v6) {
                return Err(RelayError::InvalidRequest(format!(
                    "SSRF blocked non-unicast IPv6 host '{v6}'"
                )));
            }
        }
        Host::Domain(domain) => {
            if is_disallowed_prod_domain(domain) || !domain.contains('.') {
                return Err(RelayError::InvalidRequest(format!(
                    "SSRF blocked local or non-FQDN host '{domain}'"
                )));
            }
        }
    }
    Ok(())
}

/// Validates an outbound HTTP(S) or WS(S) URL against SSRF rules.
///
/// When `dev_mode == false`, strictly requires `https` or `wss` and blocks non-unicast IPs
/// and local/internal domain suffixes.
pub fn validate_outbound_url(raw: &str, dev_mode: bool) -> RelayResult<Url> {
    let parsed = Url::parse(raw.trim())
        .map_err(|e| RelayError::InvalidRequest(format!("invalid outbound URL '{raw}': {e}")))?;
    let scheme = parsed.scheme();
    if dev_mode {
        if !matches!(scheme, "http" | "https" | "ws" | "wss") {
            return Err(RelayError::InvalidRequest(format!(
                "unsupported outbound URL scheme '{scheme}'"
            )));
        }
    } else if !matches!(scheme, "https" | "wss") {
        return Err(RelayError::InvalidRequest(format!(
            "outbound URL must use https or wss when dev_mode is disabled (got '{scheme}')"
        )));
    }

    let host = parsed
        .host()
        .ok_or_else(|| RelayError::InvalidRequest("outbound URL missing host".to_owned()))?;
    if !dev_mode {
        validate_prod_host(&host)?;
    }
    Ok(parsed)
}

/// Validates an outbound URL AND resolves its DNS records when `!dev_mode` to block DNS-rebinding SSRF.
pub async fn validate_outbound_url_with_dns(raw: &str, dev_mode: bool) -> RelayResult<Url> {
    let parsed = validate_outbound_url(raw, dev_mode)?;
    if !dev_mode
        && let Some(host_str) = parsed.host_str()
    {
        let port = parsed.port_or_known_default().unwrap_or(443);
        let addrs = tokio::net::lookup_host((host_str, port))
            .await
            .map_err(|e| {
                RelayError::Upstream(format!("DNS resolution failed for '{host_str}': {e}"))
            })?;
        for addr in addrs {
            if !is_public_unicast_ip(addr.ip()) {
                return Err(RelayError::InvalidRequest(format!(
                    "SSRF blocked non-unicast resolved IP '{}' for '{host_str}'",
                    addr.ip()
                )));
            }
        }
    }
    Ok(parsed)
}

/// Returns `true` if `host` (ignoring any `:port`) matches or is a subdomain of any banned domain.
pub fn is_domain_banned(host: &str, banned_domains: &[String]) -> bool {
    let clean = strip_port_lowercase(host);
    banned_domains.iter().any(|banned| {
        let b = strip_port_lowercase(banned);
        !b.is_empty() && (clean == b || clean.ends_with(&format!(".{b}")))
    })
}

/// Strips optional `:port` (preserving IPv6 literals) and lowercases a domain/host string.
pub fn strip_port_lowercase(host: &str) -> String {
    let trimmed = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if let Some(rest) = trimmed.strip_prefix('[') {
        return rest
            .split(']')
            .next()
            .unwrap_or(&trimmed)
            .to_owned();
    }
    trimmed.split(':').next().unwrap_or(&trimmed).to_owned()
}

/// Verifies HTTP Basic Auth `Authorization: Basic base64("admin:<expected_password>")` in constant time.
pub fn verify_admin_basic_auth(
    auth_header: Option<&str>,
    expected_password: &str,
) -> RelayResult<()> {
    let header = auth_header
        .ok_or_else(|| RelayError::Unauthorized("missing Authorization header".to_owned()))?;
    let encoded = header
        .strip_prefix("Basic ")
        .or_else(|| header.strip_prefix("basic "))
        .ok_or_else(|| RelayError::Unauthorized("expected HTTP Basic auth".to_owned()))?
        .trim();

    let decoded = BASE64_STD
        .decode(encoded)
        .map_err(|_| RelayError::Unauthorized("invalid base64 in Basic auth header".to_owned()))?;
    let expected = format!("admin:{expected_password}");
    if decoded.len() == expected.len() && bool::from(decoded.as_slice().ct_eq(expected.as_bytes()))
    {
        Ok(())
    } else {
        Err(RelayError::Unauthorized("invalid admin credentials".to_owned()))
    }
}
