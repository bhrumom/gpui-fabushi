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
            IpPreference::Ipv4First | IpPreference::Ipv6First => {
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
