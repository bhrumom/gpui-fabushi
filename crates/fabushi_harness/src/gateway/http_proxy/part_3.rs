use super::*;

#[cfg(target_os = "macos")]
pub(super) fn read_os_origin_routes_cached(
    target: &reqwest::Url,
) -> Option<Vec<ProxyRouteCandidate>> {
    if std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return None;
    }
    let key = origin_cache_key(target)?;
    if let Ok(guard) = OS_ORIGIN_ROUTES_CACHE.lock() {
        if let Some((fetched_at, cands)) = guard.get(&key) {
            if fetched_at.elapsed() < SYSTEM_PROXY_CACHE_TTL {
                return Some(cands.clone());
            }
        }
    }
    let probe_url = format!("{}://{}/", target.scheme(), target.host_str()?,);
    let fresh = macos_cfnetwork::resolve_candidates_for_url(&probe_url)?;
    if let Ok(mut guard) = OS_ORIGIN_ROUTES_CACHE.lock() {
        if guard.len() > 128 {
            guard.clear();
        }
        guard.insert(key, (Instant::now(), fresh.clone()));
    }
    Some(fresh)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn read_os_origin_routes_cached(
    _target: &reqwest::Url,
) -> Option<Vec<ProxyRouteCandidate>> {
    None
}

pub(super) fn merge_proxy_configs(
    base: SystemProxyConfig,
    overlay: SystemProxyConfig,
) -> SystemProxyConfig {
    let mut no_proxy = base.no_proxy;
    for entry in overlay.no_proxy {
        if !no_proxy.iter().any(|e| e.eq_ignore_ascii_case(&entry)) {
            no_proxy.push(entry);
        }
    }
    SystemProxyConfig {
        http_proxy: overlay.http_proxy.or(base.http_proxy),
        https_proxy: overlay.https_proxy.or(base.https_proxy),
        all_proxy: overlay.all_proxy.or(base.all_proxy),
        pac_url: overlay.pac_url.or(base.pac_url),
        no_proxy,
        exclude_simple_hostnames: base.exclude_simple_hostnames || overlay.exclude_simple_hostnames,
    }
}

/// Returns the currently active merged proxy configuration:
/// `OS system proxy` < `in-app proxy override` < `process env vars`.
pub fn current_effective_proxy_config() -> SystemProxyConfig {
    let mut cfg = read_os_system_proxy_cached();
    if let Ok(guard) = APP_PROXY_OVERRIDE.lock() {
        if let Some(ref app_override) = *guard {
            cfg = merge_proxy_configs(cfg, app_override.clone());
        }
    }
    let env_cfg = parse_proxy_config_from_env();
    merge_proxy_configs(cfg, env_cfg)
}

/// Returns a compact fingerprint of the active proxy configuration (OS + app override + process
/// env + login-shell env) so long-lived HTTP clients can automatically flush stale connection
/// pools whenever the user switches Clash/V2Ray/Surge/VPN settings at runtime.
pub fn current_proxy_fingerprint() -> String {
    let eff = current_effective_proxy_config();
    let shell = read_shell_env_proxy_config();
    format!("{}||shell:{}", eff.fingerprint(), shell.fingerprint())
}

pub(super) fn is_loopback_host(host: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") || h == "0.0.0.0" {
        return true;
    }
    h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

pub(super) fn parse_ipv4_cidr_rule(rule: &str) -> Option<(u32, u32)> {
    // Supports standard CIDR (`10.0.0.0/8`, `192.168.0.0/16`), macOS shorthand CIDR
    // (`169.254/16`, `10/8`, `192.168.1/24`), and Windows IPv4 wildcards (`127.*`, `192.168.*`).
    if let Some((ip_part, prefix_str)) = rule.split_once('/') {
        let prefix: u32 = prefix_str.parse().ok()?;
        if prefix > 32 {
            return None;
        }
        let octets_str: Vec<&str> = ip_part.split('.').collect();
        if octets_str.is_empty() || octets_str.len() > 4 {
            return None;
        }
        let mut octets = [0u8; 4];
        for (idx, seg) in octets_str.iter().enumerate() {
            octets[idx] = seg.parse::<u8>().ok()?;
        }
        let net = u32::from(Ipv4Addr::from(octets));
        let mask = if prefix == 0 {
            0u32
        } else {
            !0u32 << (32 - prefix)
        };
        return Some((net & mask, mask));
    }

    if rule.contains('*') {
        let parts: Vec<&str> = rule.split('.').collect();
        let first_wild = parts.iter().position(|p| *p == "*")?;
        if first_wild == 0 || first_wild > 3 || parts[first_wild..].iter().any(|p| *p != "*") {
            return None;
        }
        let mut octets = [0u8; 4];
        for (idx, seg) in parts[..first_wild].iter().enumerate() {
            octets[idx] = seg.parse::<u8>().ok()?;
        }
        let prefix = (first_wild as u32) * 8;
        let net = u32::from(Ipv4Addr::from(octets));
        let mask = !0u32 << (32 - prefix);
        return Some((net & mask, mask));
    }

    None
}

pub(super) fn parse_ipv6_cidr_rule(rule: &str) -> Option<(u128, u128)> {
    let (ip_part, prefix_str) = rule.split_once('/')?;
    let prefix: u32 = prefix_str.parse().ok()?;
    if prefix > 128 {
        return None;
    }
    let ip: Ipv6Addr = ip_part
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse()
        .ok()?;
    let net = u128::from(ip);
    let mask = if prefix == 0 {
        0u128
    } else {
        !0u128 << (128 - prefix)
    };
    Some((net & mask, mask))
}

/// Checks whether `host` should bypass proxying given `no_proxy` rules, `exclude_simple_hostnames`,
/// and `bypass_loopback`.
pub fn host_matches_no_proxy(
    host: &str,
    no_proxy: &[String],
    exclude_simple_hostnames: bool,
    bypass_loopback: bool,
) -> bool {
    let clean_host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if clean_host.is_empty() {
        return true;
    }
    if bypass_loopback && is_loopback_host(clean_host) {
        return true;
    }
    let host_ip = clean_host.parse::<IpAddr>().ok();
    if exclude_simple_hostnames && host_ip.is_none() && !clean_host.contains('.') {
        return true;
    }

    for raw_rule in no_proxy {
        let rule = raw_rule.trim();
        if rule.is_empty() {
            continue;
        }
        if rule == "*" {
            return true;
        }
        if let Some(ip) = host_ip {
            match ip {
                IpAddr::V4(v4) => {
                    if let Some((net, mask)) = parse_ipv4_cidr_rule(rule) {
                        if (u32::from(v4) & mask) == net {
                            return true;
                        }
                        continue;
                    }
                    if let Ok(IpAddr::V4(rule_v4)) = rule.parse::<IpAddr>() {
                        if v4 == rule_v4 {
                            return true;
                        }
                    }
                }
                IpAddr::V6(v6) => {
                    if let Some((net, mask)) = parse_ipv6_cidr_rule(rule) {
                        if (u128::from(v6) & mask) == net {
                            return true;
                        }
                        continue;
                    }
                    let bare = rule.trim_start_matches('[').trim_end_matches(']');
                    if let Ok(IpAddr::V6(rule_v6)) = bare.parse::<IpAddr>() {
                        if v6 == rule_v6 {
                            return true;
                        }
                    }
                }
            }
            continue;
        }

        // Domain suffix rule (supports `*.example.com`, `.example.com`, `example.com`)
        let suffix = rule
            .strip_prefix("*.")
            .or_else(|| rule.strip_prefix('.'))
            .unwrap_or(rule);
        if suffix.is_empty() {
            continue;
        }
        if clean_host.eq_ignore_ascii_case(suffix) {
            return true;
        }
        if clean_host.len() > suffix.len() {
            let split_idx = clean_host.len() - suffix.len();
            if clean_host.as_bytes().get(split_idx - 1) == Some(&b'.')
                && clean_host[split_idx..].eq_ignore_ascii_case(suffix)
            {
                return true;
            }
        }
    }

    false
}

/// Resolves the primary proxy URL (if any) that should be used for `target` under `cfg`.
pub fn resolve_proxy_url_for_target(
    cfg: &SystemProxyConfig,
    target: &reqwest::Url,
    bypass_loopback: bool,
) -> Option<String> {
    if cfg.is_empty() {
        return None;
    }
    let host = target.host_str()?;
    if host_matches_no_proxy(
        host,
        &cfg.no_proxy,
        cfg.exclude_simple_hostnames,
        bypass_loopback,
    ) {
        return None;
    }
    match target.scheme() {
        "https" => cfg.https_proxy.clone().or_else(|| cfg.all_proxy.clone()),
        "http" => cfg.http_proxy.clone().or_else(|| cfg.all_proxy.clone()),
        _ => None,
    }
}

pub(super) fn collect_config_proxy_candidates(
    cfg: &SystemProxyConfig,
    target: &reqwest::Url,
    bypass_loopback: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    let Some(host) = target.host_str() else {
        return out;
    };
    if host_matches_no_proxy(
        host,
        &cfg.no_proxy,
        cfg.exclude_simple_hostnames,
        bypass_loopback,
    ) {
        return out;
    }
    let ordered: [Option<&String>; 3] = match target.scheme() {
        "https" => [
            cfg.https_proxy.as_ref(),
            cfg.all_proxy.as_ref(),
            cfg.http_proxy.as_ref(),
        ],
        "http" => [
            cfg.http_proxy.as_ref(),
            cfg.all_proxy.as_ref(),
            cfg.https_proxy.as_ref(),
        ],
        _ => [None, None, None],
    };
    for opt in ordered.into_iter().flatten() {
        if !out.iter().any(|existing| existing == opt) {
            out.push(opt.clone());
        }
    }
    out
}

/// Builds the ordered, deduplicated list of outbound transport route candidates for `target`:
/// 1. Loopback hosts & `GPUI_OFFLINE_TEST` -> `[Direct]` only.
/// 2. Recently verified sticky working route (if still valid under current proxy fingerprint).
/// 3. Process env vars (`HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`).
/// 4. Explicit in-app Fabushi proxy override.
/// 5. Live OS per-URL proxy resolution (macOS `CFNetwork` + PAC + Scoped proxies, plus in-process
///    `SCDynamicStoreCopyProxies` / Windows Registry HTTP/HTTPS/SOCKS5h + loopback PAC fallback).
/// 6. Login-shell proxy env vars (`~/.zshrc` `HTTPS_PROXY`/`ALL_PROXY`): active listening loopback
///    proxies are promoted cleanly when OS proxy is empty, while stale/closed loopback ports are
///    skipped in <1ms so TUN/Direct stays fast.
/// 7. `Direct` as the final resilient fallback (heals stale OS proxy when TUN/direct works).
pub fn resolve_proxy_route_candidates(target: &reqwest::Url) -> Vec<ProxyRouteCandidate> {
    let Some(host) = target.host_str() else {
        return vec![ProxyRouteCandidate::Direct];
    };
    if is_loopback_host(host) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return vec![ProxyRouteCandidate::Direct];
    }

    let mut out: Vec<ProxyRouteCandidate> = Vec::new();
    let push_unique = |list: &mut Vec<ProxyRouteCandidate>, cand: ProxyRouteCandidate| {
        if !list.contains(&cand) {
            list.push(cand);
        }
    };

    let os_cfg = read_os_system_proxy_cached();
    let app_cfg_opt = APP_PROXY_OVERRIDE.lock().ok().and_then(|g| g.clone());
    let env_cfg = parse_proxy_config_from_env();
    let shell_cfg = read_shell_env_proxy_config();

    let mut eff_cfg = os_cfg.clone();
    if let Some(ref app_cfg) = app_cfg_opt {
        eff_cfg = merge_proxy_configs(eff_cfg, app_cfg.clone());
    }
    eff_cfg = merge_proxy_configs(eff_cfg, env_cfg.clone());
    let current_fp = format!("{}||shell:{}", eff_cfg.fingerprint(), shell_cfg.fingerprint());
    if let Some(sticky) = read_sticky_working_route(target, &current_fp) {
        push_unique(&mut out, sticky);
    }

    // 1. Explicit process environment variables
    for proxy_url in collect_config_proxy_candidates(&env_cfg, target, true) {
        push_unique(&mut out, ProxyRouteCandidate::Proxy(proxy_url));
    }

    // 2. Explicit in-app proxy override
    if let Some(ref app_cfg) = app_cfg_opt {
        for proxy_url in collect_config_proxy_candidates(app_cfg, target, true) {
            push_unique(&mut out, ProxyRouteCandidate::Proxy(proxy_url));
        }
    }

    // 3. Live OS per-URL resolution (macOS CFNetwork + PAC + Scoped VPN proxies)
    let mut os_explicit_direct = false;
    if let Some(os_routes) = read_os_origin_routes_cached(target) {
        for cand in os_routes {
            match cand {
                ProxyRouteCandidate::Proxy(u) => {
                    push_unique(&mut out, ProxyRouteCandidate::Proxy(u))
                }
                ProxyRouteCandidate::Direct => {
                    os_explicit_direct = true;
                }
            }
        }
    }

    // 4. OS static config (in-process macOS `SCDynamicStoreCopyProxies` / Windows Registry)
    //    + loopback PAC fallback
    for proxy_url in collect_config_proxy_candidates(&os_cfg, target, true) {
        push_unique(&mut out, ProxyRouteCandidate::Proxy(proxy_url));
    }
    if let Some(ref pac_url) = os_cfg.pac_url {
        let already_has_proxy = out
            .iter()
            .any(|c| matches!(c, ProxyRouteCandidate::Proxy(_)));
        if !already_has_proxy && !os_explicit_direct {
            for cand in fetch_loopback_pac_candidates_cached(pac_url) {
                if matches!(cand, ProxyRouteCandidate::Proxy(_)) {
                    push_unique(&mut out, cand);
                }
            }
        }
    }

    // 5. Login-shell proxy env vars (e.g. `~/.zshrc` on macOS GUI launch)
    if !shell_cfg.is_empty() {
        let shell_proxies = collect_config_proxy_candidates(&shell_cfg, target, true);
        let has_higher_proxy = out
            .iter()
            .any(|c| matches!(c, ProxyRouteCandidate::Proxy(_)));
        for proxy_url in shell_proxies {
            let is_local = reqwest::Url::parse(&proxy_url)
                .ok()
                .and_then(|u| u.host_str().map(is_loopback_host))
                .unwrap_or(false);
            if is_local {
                // Only include a loopback shell proxy if its port is actually listening right now;
                // stale `~/.zshrc` exports with closed ports are skipped in <1ms!
                if is_loopback_proxy_listening(&proxy_url) {
                    push_unique(&mut out, ProxyRouteCandidate::Proxy(proxy_url));
                }
            } else if !has_higher_proxy {
                push_unique(&mut out, ProxyRouteCandidate::Proxy(proxy_url));
            }
        }
    }

    // 6. Direct connection is always available as final fallback (heals stale/dead OS proxies when
    // TUN mode or direct internet is working).
    push_unique(&mut out, ProxyRouteCandidate::Direct);
    out
}

pub(super) fn resolve_dynamic_proxy_for_url(target: &reqwest::Url) -> Option<String> {
    let candidates = resolve_proxy_route_candidates(target);
    match candidates.into_iter().next() {
        Some(ProxyRouteCandidate::Proxy(url)) => Some(url),
        _ => None,
    }
}

/// Address-family ordering policy for DNS resolution on dual-stack hosts.
///
/// Many desktop users run IPv4-only TUN proxies/VPNs (e.g. v2rayN/sing-box, Clash, Surge,
/// corporate VPNs) on dual-stack ISPs without enabling OS HTTP/SOCKS system proxies. When
/// OS DNS returns IPv6 (AAAA) ahead of IPv4 (A), TCP connects directly over the physical
/// interface's IPv6 address (bypassing the IPv4 TUN) and then resets during TLS handshake,
/// preventing Happy Eyeballs from falling back to IPv4. Preferring IPv4 while keeping all
/// IPv6 addresses as fallback solves IPv4-only TUN escape without breaking IPv6-only hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpPreference {
    /// Order IPv4 addresses ahead of IPv6 addresses while keeping all IPv6 addresses as fallback.
    Ipv4First,
    /// Prefer IPv4 exclusively whenever any IPv4 address is resolved (prevents Happy Eyeballs
    /// from escaping an IPv4-only TUN onto physical IPv6); falls back to original addresses on
    /// IPv6-only domains where no A records exist.
    Ipv4Only,
    /// Order IPv6 addresses ahead of IPv4 addresses while keeping all IPv4 addresses as fallback.
    Ipv6First,
    /// Prefer IPv6 exclusively whenever any IPv6 address is resolved (clean probe for IPv6-only /
    /// IPv4-blocked networks); falls back to original addresses on IPv4-only domains.
    Ipv6Only,
    /// Keep the exact address order returned by the OS resolver.
    System,
}

impl IpPreference {
    /// Parses `FABUSHI_IP_PREFERENCE` values (`ipv4`, `ipv4-only`, `ipv6`, `ipv6-only`, `system`),
    /// defaulting to `Ipv4First`.
    pub fn parse_env_value(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ipv4_only" | "ipv4-only" | "v4only" | "v4-only" | "4only" => Self::Ipv4Only,
            "ipv6_only" | "ipv6-only" | "v6only" | "v6-only" | "6only" => Self::Ipv6Only,
            "ipv6" | "v6" | "ipv6_first" | "ipv6-first" => Self::Ipv6First,
            "system" | "default" | "os" | "auto" => Self::System,
            _ => Self::Ipv4First,
        }
    }

    /// Short diagnostic label for transport route logs and user-facing error details.
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Ipv4First => "ipv4",
            Self::Ipv4Only => "ipv4-only",
            Self::Ipv6First => "ipv6",
            Self::Ipv6Only => "ipv6-only",
            Self::System => "system",
        }
    }
}

/// Returns the default IP address-family preference (reads `FABUSHI_IP_PREFERENCE`, defaulting
/// to [`IpPreference::Ipv4First`]).
pub fn default_ip_preference() -> IpPreference {
    std::env::var("FABUSHI_IP_PREFERENCE")
        .ok()
        .map(|v| IpPreference::parse_env_value(&v))
        .unwrap_or(IpPreference::Ipv4First)
}

/// Stably reorders (or family-filters for `*Only` modes when the requested family is present)
/// resolved socket addresses according to `pref`. Never returns an empty list when `addrs` is
/// non-empty, so IPv6-only and IPv4-only hosts remain reachable.
pub fn order_socket_addrs(mut addrs: Vec<SocketAddr>, pref: IpPreference) -> Vec<SocketAddr> {
    match pref {
        IpPreference::Ipv4First => {
            addrs.sort_by_key(|addr| addr.is_ipv6());
        }
        IpPreference::Ipv4Only => {
            if addrs.iter().any(|addr| addr.is_ipv4()) {
                addrs.retain(|addr| addr.is_ipv4());
            }
        }
        IpPreference::Ipv6First => {
            addrs.sort_by_key(|addr| addr.is_ipv4());
        }
        IpPreference::Ipv6Only => {
            if addrs.iter().any(|addr| addr.is_ipv6()) {
                addrs.retain(|addr| addr.is_ipv6());
            }
        }
        IpPreference::System => {}
    }
    addrs
}

/// Dual-stack aware `reqwest` DNS resolver that orders or family-isolates addresses according to
/// [`IpPreference`], optionally honoring per-host sticky verified IP preferences when no explicit
/// `FABUSHI_IP_PREFERENCE` override is set.
#[derive(Debug, Clone, Copy)]
pub struct PreferredIpDnsResolver {
    pub(super) preference: IpPreference,
    pub(super) honor_sticky_host: bool,
}

impl PreferredIpDnsResolver {
    pub const fn new(preference: IpPreference) -> Self {
        Self {
            preference,
            honor_sticky_host: false,
        }
    }

    pub const fn with_sticky_host_override(preference: IpPreference) -> Self {
        Self {
            preference,
            honor_sticky_host: true,
        }
    }
}

impl reqwest::dns::Resolve for PreferredIpDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        let pref = if self.honor_sticky_host
            && std::env::var_os("FABUSHI_IP_PREFERENCE").is_none()
            && matches!(
                self.preference,
                IpPreference::Ipv4First | IpPreference::Ipv6First
            ) {
            sticky_ip_preference_for_host(&host).unwrap_or(self.preference)
        } else {
            self.preference
        };
        Box::pin(async move {
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0u16))
                .await
                .map_err(|err| -> Box<dyn std::error::Error + Send + Sync> { Box::new(err) })?
                .collect();
            let ordered = order_socket_addrs(resolved, pref);
            let addrs: reqwest::dns::Addrs = Box::new(ordered.into_iter());
            Ok(addrs)
        })
    }
}

/// Returns a shared [`PreferredIpDnsResolver`] for the given [`IpPreference`].
pub fn preferred_dns_resolver(pref: IpPreference) -> Arc<PreferredIpDnsResolver> {
    Arc::new(PreferredIpDnsResolver::new(pref))
}

/// Returns a shared IPv4-first [`PreferredIpDnsResolver`] (keeps all IPv6 addresses as fallback).
pub fn ipv4_preferred_dns_resolver() -> Arc<PreferredIpDnsResolver> {
    preferred_dns_resolver(IpPreference::Ipv4First)
}

/// Redacts sensitive query parameter values (`key`, `api_key`, `token`, `access_token`, `secret`,
/// `password`) inside URL strings embedded in error messages.
pub fn redact_url_query_secrets(text: &str) -> String {
    if !text.contains('?') || !text.contains('=') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(q_idx) = rest.find('?') {
        out.push_str(&rest[..=q_idx]);
        let after_q = &rest[q_idx + 1..];
        let end_idx = after_q
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\'' | '>'))
            .unwrap_or(after_q.len());
        let query = &after_q[..end_idx];
        let mut first = true;
        for pair in query.split('&') {
            if !first {
                out.push('&');
            }
            first = false;
            if let Some((k, v)) = pair.split_once('=') {
                let kl = k.to_ascii_lowercase();
                let is_sensitive = matches!(
                    kl.as_str(),
                    "key"
                        | "api_key"
                        | "apikey"
                        | "token"
                        | "access_token"
                        | "refresh_token"
                        | "secret"
                        | "client_secret"
                        | "password"
                        | "auth"
                ) || kl.ends_with("_key")
                    || kl.ends_with("_token")
                    || kl.ends_with("_secret");
                out.push_str(k);
                out.push('=');
                if is_sensitive && !v.is_empty() {
                    out.push_str("[REDACTED]");
                } else {
                    out.push_str(v);
                }
            } else {
                out.push_str(pair);
            }
        }
        rest = &after_q[end_idx..];
    }
    out.push_str(rest);
    out
}

/// Loads any custom root CA certificates configured via standard environment variables
/// (`CODEX_CA_CERTIFICATE`, `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `NODE_EXTRA_CA_CERTS`).
/// Best-effort and non-fatal so an unreadable or missing path never breaks client construction.
pub(super) fn load_custom_ca_certificates_from_env() -> Vec<reqwest::Certificate> {
    let mut certs = Vec::new();
    let mut seen_paths = Vec::<String>::new();
    for var in [
        "CODEX_CA_CERTIFICATE",
        "SSL_CERT_FILE",
        "REQUESTS_CA_BUNDLE",
        "NODE_EXTRA_CA_CERTS",
    ] {
        let Ok(raw_path) = std::env::var(var) else {
            continue;
        };
        let path = raw_path.trim().to_string();
        if path.is_empty() || seen_paths.contains(&path) {
            continue;
        }
        seen_paths.push(path.clone());
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if let Ok(bundle) = reqwest::Certificate::from_pem_bundle(&bytes) {
            certs.extend(bundle);
        } else if let Ok(single) = reqwest::Certificate::from_pem(&bytes) {
            certs.push(single);
        }
    }
    certs
}

pub(super) fn apply_common_transport_tuning(
    mut builder: reqwest::ClientBuilder,
) -> reqwest::ClientBuilder {
    builder = builder
        .pool_idle_timeout(Duration::from_secs(30))
        .tcp_keepalive(Duration::from_secs(15))
        .tcp_nodelay(true)
        .http2_keep_alive_interval(Duration::from_secs(20))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(true);
    for cert in load_custom_ca_certificates_from_env() {
        builder = builder.add_root_certificate(cert);
    }
    builder
}

pub(super) fn build_client_with_native_roots_fallback(
    make_builder: impl Fn(bool) -> reqwest::ClientBuilder,
) -> reqwest::Client {
    match make_builder(true).build() {
        Ok(client) => client,
        Err(native_err) => {
            tracing::warn!(
                phase = "http_client_build",
                error_code = "http_client_native_roots_failed",
                error = %native_err,
                "Failed building proxy-aware HTTP client with native roots; retrying with bundled WebPKI roots"
            );
            match make_builder(false).build() {
                Ok(client) => client,
                Err(fallback_err) => {
                    tracing::error!(
                        phase = "http_client_build",
                        error_code = "http_client_builder_failed",
                        error = %fallback_err,
                        "Failed building proxy-aware HTTP client; falling back to minimal timed reqwest client"
                    );
                    reqwest::Client::builder()
                        .connect_timeout(Duration::from_secs(15))
                        .timeout(Duration::from_secs(60))
                        .build()
                        .unwrap_or_else(|_| reqwest::Client::new())
                }
            }
        }
    }
}

/// Returns a [`reqwest::ClientBuilder`] pre-configured with our dynamic, loopback-safe,
/// cross-platform (macOS CFNetwork + PAC + HTTP/HTTPS/SOCKS5h + `ExceptionsList`, Windows
/// Registry + PAC, login-shell fallback, Linux env vars) proxy resolver, TCP/HTTP2 keepalives,
/// custom CA support, and the requested IP address-family preference.
pub fn build_proxy_aware_http_client_builder_with_ip_preference(
    pref: IpPreference,
) -> reqwest::ClientBuilder {
    let builder = apply_common_transport_tuning(
        reqwest::Client::builder()
            .no_proxy()
            .proxy(reqwest::Proxy::custom(resolve_dynamic_proxy_for_url)),
    );
    match pref {
        IpPreference::System => builder,
        IpPreference::Ipv4First | IpPreference::Ipv6First => {
            builder.dns_resolver(Arc::new(PreferredIpDnsResolver::with_sticky_host_override(pref)))
        }
        IpPreference::Ipv4Only | IpPreference::Ipv6Only => {
            builder.dns_resolver(preferred_dns_resolver(pref))
        }
    }
}

/// Returns a [`reqwest::ClientBuilder`] pre-configured with our dynamic, loopback-safe,
/// cross-platform proxy resolver and IPv4-first dual-stack DNS ordering (with IPv6 Happy Eyeballs
/// fallback).
pub fn build_proxy_aware_http_client_builder() -> reqwest::ClientBuilder {
    build_proxy_aware_http_client_builder_with_ip_preference(default_ip_preference())
}

/// Builds a proxy-aware [`reqwest::Client`] with an explicit IP preference and optional timeouts,
/// automatically falling back to bundled WebPKI roots if OS native root store loading ever fails.
pub fn build_proxy_aware_http_client_with_ip_preference(
    pref: IpPreference,
    connect_timeout: Option<Duration>,
    timeout: Option<Duration>,
) -> reqwest::Client {
    build_client_with_native_roots_fallback(|use_native_certs| {
        let mut builder = build_proxy_aware_http_client_builder_with_ip_preference(pref)
            .tls_built_in_native_certs(use_native_certs);
        if let Some(ct) = connect_timeout {
            builder = builder.connect_timeout(ct);
        }
        if let Some(t) = timeout {
            builder = builder.timeout(t);
        }
        builder
    })
}

/// Builds a proxy-aware [`reqwest::Client`] with optional connect and overall request timeouts,
/// automatically falling back to bundled WebPKI roots if OS native root store loading ever fails.
pub fn build_proxy_aware_http_client(
    connect_timeout: Option<Duration>,
    timeout: Option<Duration>,
) -> reqwest::Client {
    build_proxy_aware_http_client_with_ip_preference(
        default_ip_preference(),
        connect_timeout,
        timeout,
    )
}
