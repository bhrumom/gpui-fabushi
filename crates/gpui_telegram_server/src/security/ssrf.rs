use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use url::{Host, Url};

#[derive(Debug, Clone)]
pub struct ValidatedOutboundUrl {
    pub url: Url,
    pub host: String,
    pub port: u16,
    pub resolved_addrs: Vec<SocketAddr>,
}

fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    // 0.0.0.0/8 ("this network" / unspecified)
    if o[0] == 0 {
        return true;
    }
    // 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16 (RFC 1918)
    if ip.is_private() {
        return true;
    }
    // 100.64.0.0/10 (Carrier-Grade NAT RFC 6598)
    if o[0] == 100 && (o[1] & 0xc0) == 64 {
        return true;
    }
    // 127.0.0.0/8 (loopback)
    if ip.is_loopback() {
        return true;
    }
    // 169.254.0.0/16 (link-local + cloud metadata 169.254.169.254)
    if ip.is_link_local() {
        return true;
    }
    // 192.0.0.0/24 (IETF protocol assignments) & 192.0.2.0/24 (TEST-NET-1)
    if o[0] == 192 && o[1] == 0 && (o[2] == 0 || o[2] == 2) {
        return true;
    }
    // 198.18.0.0/15 (benchmarking)
    if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        return true;
    }
    // 198.51.100.0/24 (TEST-NET-2)
    if o[0] == 198 && o[1] == 51 && o[2] == 100 {
        return true;
    }
    // 203.0.113.0/24 (TEST-NET-3)
    if o[0] == 203 && o[1] == 0 && o[2] == 113 {
        return true;
    }
    // 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved + 255.255.255.255 broadcast)
    if ip.is_multicast() || ip.is_broadcast() || o[0] >= 240 {
        return true;
    }
    false
}

fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    // Unwrap IPv4-mapped ::ffff:0:0/96
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_forbidden_ipv4(v4);
    }
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    let seg = ip.segments();
    // Unwrap IPv4-compatible ::a.b.c.d (segments[0..6] == 0)
    if seg[0..6] == [0, 0, 0, 0, 0, 0] {
        let v4 = Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            (seg[6] & 0xff) as u8,
            (seg[7] >> 8) as u8,
            (seg[7] & 0xff) as u8,
        );
        return is_forbidden_ipv4(v4);
    }
    // Unwrap NAT64 well-known prefix 64:ff9b::/96 (RFC 6052)
    if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2..6] == [0, 0, 0, 0] {
        let v4 = Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            (seg[6] & 0xff) as u8,
            (seg[7] >> 8) as u8,
            (seg[7] & 0xff) as u8,
        );
        return is_forbidden_ipv4(v4);
    }
    // fc00::/7 (Unique Local Addresses)
    if (seg[0] & 0xfe00) == 0xfc00 {
        return true;
    }
    // fe80::/10 (Link-Local)
    if (seg[0] & 0xffc0) == 0xfe80 {
        return true;
    }
    // fec0::/10 (Deprecated Site-Local)
    if (seg[0] & 0xffc0) == 0xfec0 {
        return true;
    }
    // 2001:db8::/32 (Documentation)
    if seg[0] == 0x2001 && seg[1] == 0x0db8 {
        return true;
    }
    false
}

/// Returns true if `ip` belongs to a loopback, private, link-local, metadata,
/// CGNAT, multicast, ULA, documentation, or reserved range forbidden for outbound SSRF requests.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => is_forbidden_ipv6(v6),
    }
}

/// Pure syntactic validation of an outbound URL before DNS resolution.
pub fn validate_url_syntax(raw_url: &str, allow_private_nets: bool) -> Result<(Url, String, u16), String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("URL cannot be empty".into());
    }
    let url = Url::parse(trimmed).map_err(|e| format!("Invalid URL syntax: {e}"))?;
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(format!("Disallowed URL scheme '{other}': only http and https are allowed")),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Credentials in outbound URL are forbidden".into());
    }
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "URL must specify a valid port".to_string())?;
    let host_enum = url
        .host()
        .ok_or_else(|| "URL must contain a host".to_string())?;

    let host_string = match host_enum {
        Host::Ipv4(v4) => {
            if !allow_private_nets && is_forbidden_ip(IpAddr::V4(v4)) {
                return Err(format!("Blocked forbidden IPv4 target: {v4}"));
            }
            v4.to_string()
        }
        Host::Ipv6(v6) => {
            if !allow_private_nets && is_forbidden_ip(IpAddr::V6(v6)) {
                return Err(format!("Blocked forbidden IPv6 target: {v6}"));
            }
            v6.to_string()
        }
        Host::Domain(domain) => {
            let norm = domain.trim().trim_end_matches('.').to_ascii_lowercase();
            if norm.is_empty() {
                return Err("URL host cannot be empty".into());
            }
            if !allow_private_nets {
                if norm == "localhost"
                    || norm.ends_with(".localhost")
                    || norm.ends_with(".local")
                    || norm.ends_with(".internal")
                    || norm == "metadata"
                    || norm == "metadata.google.internal"
                {
                    return Err(format!("Blocked internal hostname: {norm}"));
                }
                if let Ok(parsed_ip) = norm.parse::<IpAddr>() {
                    if is_forbidden_ip(parsed_ip) {
                        return Err(format!("Blocked forbidden IP host: {parsed_ip}"));
                    }
                }
            }
            norm
        }
    };

    Ok((url, host_string, port))
}

/// Validates URL syntax AND resolves DNS, rejecting if ANY resolved IP falls in a forbidden range.
pub async fn validate_outbound_url(
    raw_url: &str,
    allow_private_nets: bool,
) -> Result<ValidatedOutboundUrl, String> {
    let (url, host, port) = validate_url_syntax(raw_url, allow_private_nets)?;

    // Fast path for literal IP addresses (avoids unnecessary DNS lookup)
    let resolved_addrs: Vec<SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
        if !allow_private_nets && is_forbidden_ip(ip) {
            return Err(format!("Blocked forbidden IP target: {ip}"));
        }
        vec![SocketAddr::new(ip, port)]
    } else {
        let lookup = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::lookup_host((host.as_str(), port)),
        )
        .await
        .map_err(|_| format!("DNS lookup timed out for host '{host}'"))?
        .map_err(|e| format!("DNS resolution failed for host '{host}': {e}"))?;

        let addrs: Vec<SocketAddr> = lookup.collect();
        if addrs.is_empty() {
            return Err(format!("DNS returned no addresses for host '{host}'"));
        }
        if !allow_private_nets {
            for addr in &addrs {
                if is_forbidden_ip(addr.ip()) {
                    return Err(format!(
                        "Host '{host}' resolved to forbidden IP address {}",
                        addr.ip()
                    ));
                }
            }
        }
        addrs
    };

    Ok(ValidatedOutboundUrl {
        url,
        host,
        port,
        resolved_addrs,
    })
}

/// Builds a reqwest client pinned to the pre-validated DNS addresses with HTTP redirects disabled,
/// defeating both redirect-based SSRF and DNS-rebinding TOCTOU attacks.
pub fn build_ssrf_safe_http_client(
    validated: &ValidatedOutboundUrl,
    connect_timeout: Duration,
    total_timeout: Duration,
) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(total_timeout);
    if validated.host.parse::<IpAddr>().is_err() && !validated.resolved_addrs.is_empty() {
        builder = builder.resolve_to_addrs(&validated.host, &validated.resolved_addrs);
    }
    builder.build()
}
