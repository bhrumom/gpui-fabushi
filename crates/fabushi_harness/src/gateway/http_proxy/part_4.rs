use super::*;

/// Builds an isolated, fresh [`reqwest::Client`] pinned to a specific [`ProxyRouteCandidate`]
/// and [`IpPreference`] (used for automatic transport-error recovery, HTTP/1.1 fallback,
/// dual-stack IPv4/IPv6 failover, and proxy-to-SOCKS/Direct failover).
pub fn build_http_client_for_route_with_ip_preference(
    route: &ProxyRouteCandidate,
    pref: IpPreference,
    connect_timeout: Option<Duration>,
    timeout: Option<Duration>,
    http1_only: bool,
    user_agent: Option<&str>,
) -> reqwest::Client {
    build_client_with_native_roots_fallback(|use_native_certs| {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .tls_built_in_native_certs(use_native_certs);
        builder = apply_common_transport_tuning(builder);
        if let ProxyRouteCandidate::Proxy(ref proxy_url) = *route {
            if let Ok(proxy) = reqwest::Proxy::all(proxy_url) {
                builder = builder.proxy(proxy);
            }
        }
        if let Some(ct) = connect_timeout {
            builder = builder.connect_timeout(ct);
        }
        if let Some(t) = timeout {
            builder = builder.timeout(t);
        }
        if http1_only {
            builder = builder.http1_only();
        }
        match pref {
            IpPreference::System => {}
            IpPreference::Ipv4First
            | IpPreference::Ipv4Only
            | IpPreference::Ipv6First
            | IpPreference::Ipv6Only => {
                builder = builder.dns_resolver(preferred_dns_resolver(pref));
            }
        }
        if let Some(ua) = user_agent.map(str::trim).filter(|s| !s.is_empty()) {
            builder = builder.user_agent(ua);
        }
        builder
    })
}

/// Builds an isolated, fresh [`reqwest::Client`] pinned to a specific [`ProxyRouteCandidate`]
/// (used for automatic transport-error recovery, HTTP/1.1 fallback, IPv4-first DNS fallback,
/// and proxy-to-SOCKS/Direct failover).
pub fn build_http_client_for_route(
    route: &ProxyRouteCandidate,
    connect_timeout: Option<Duration>,
    timeout: Option<Duration>,
    http1_only: bool,
    prefer_ipv4: bool,
    user_agent: Option<&str>,
) -> reqwest::Client {
    let pref = if prefer_ipv4 {
        IpPreference::Ipv4First
    } else {
        default_ip_preference()
    };
    build_http_client_for_route_with_ip_preference(
        route,
        pref,
        connect_timeout,
        timeout,
        http1_only,
        user_agent,
    )
}

/// Formats a `reqwest::Error` together with its deduplicated underlying `Error::source()` chain
/// (e.g. `connection reset by peer (os error 54)`, DNS lookup failures, TLS errors) with
/// sensitive query parameters redacted so transport failures surface actionable root causes
/// instead of stopping at `error sending request for url`.
pub fn format_reqwest_error_chain(err: &reqwest::Error) -> String {
    let mut parts = vec![redact_url_query_secrets(&err.to_string())];
    let mut src = std::error::Error::source(err);
    while let Some(cause) = src {
        let msg = redact_url_query_secrets(&cause.to_string());
        let trimmed = msg.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing| existing.contains(trimmed)) {
            parts.push(trimmed.to_string());
        }
        src = cause.source();
    }
    if err.is_timeout()
        && !parts
            .iter()
            .any(|p| p.to_ascii_lowercase().contains("timed out"))
    {
        parts.push("operation timed out".to_string());
    }
    if err.is_connect()
        && !parts
            .iter()
            .any(|p| p.to_ascii_lowercase().contains("connect"))
    {
        parts.push("connection failed".to_string());
    }
    parts.join(": ")
}

#[cfg(test)]
mod ip_isolation_and_sticky_tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[test]
    fn order_socket_addrs_supports_strict_single_family_with_single_stack_fallback() {
        let v6_a = SocketAddr::new(IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0, 0, 0, 0, 0, 1)), 443);
        let v6_b = SocketAddr::new(IpAddr::V6(Ipv6Addr::new(0x2a06, 0x98c1, 0, 0, 0, 0, 0, 2)), 443);
        let v4_a = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(104, 18, 32, 47)), 443);
        let v4_b = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 64, 155, 209)), 443);

        // Dual-stack: Ipv4Only drops IPv6 so IPv4-only TUN never leaks into Happy Eyeballs IPv6
        let v4_only = order_socket_addrs(vec![v6_a, v4_a, v6_b, v4_b], IpPreference::Ipv4Only);
        assert_eq!(v4_only, vec![v4_a, v4_b]);

        // Dual-stack: Ipv6Only drops IPv4 for clean reverse-network probe
        let v6_only = order_socket_addrs(vec![v4_a, v6_a, v4_b, v6_b], IpPreference::Ipv6Only);
        assert_eq!(v6_only, vec![v6_a, v6_b]);

        // IPv6-only host: Ipv4Only preserves IPv6 addresses so IPv6-only hosts stay reachable
        let v6_host = order_socket_addrs(vec![v6_a, v6_b], IpPreference::Ipv4Only);
        assert_eq!(v6_host, vec![v6_a, v6_b]);

        // IPv4-only host: Ipv6Only preserves IPv4 addresses
        let v4_host = order_socket_addrs(vec![v4_a, v4_b], IpPreference::Ipv6Only);
        assert_eq!(v4_host, vec![v4_a, v4_b]);

        // Env parsing & short labels
        assert_eq!(IpPreference::parse_env_value("ipv4-only"), IpPreference::Ipv4Only);
        assert_eq!(IpPreference::parse_env_value("v6only"), IpPreference::Ipv6Only);
        assert_eq!(IpPreference::Ipv4Only.short_label(), "ipv4-only");
        assert_eq!(IpPreference::Ipv6Only.short_label(), "ipv6-only");
    }

    #[test]
    fn sticky_working_ip_preference_records_reads_and_clears_on_invalidation() {
        invalidate_system_proxy_cache();
        let url = reqwest::Url::parse("https://chatgpt.com/backend-api/codex/responses").unwrap();
        assert_eq!(sticky_ip_preference_for_host("chatgpt.com"), None);

        note_working_route_and_ip_preference_for_url(
            &url,
            &ProxyRouteCandidate::Direct,
            Some(IpPreference::Ipv4Only),
        );
        assert_eq!(
            sticky_ip_preference_for_host("CHATGPT.COM"),
            Some(IpPreference::Ipv4Only)
        );
        // Loopback hosts are never polluted by sticky prefs
        assert_eq!(sticky_ip_preference_for_host("127.0.0.1"), None);

        invalidate_system_proxy_cache();
        assert_eq!(sticky_ip_preference_for_host("chatgpt.com"), None);
    }
}
