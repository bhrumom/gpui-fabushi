//! Pooled SSRF-hardened HTTP client (`SafeHttpClient`) with connect-time DNS validation,
//! dynamic OS/PAC/SOCKS5/shell proxy route failover, IPv4-first TUN DNS ordering, explicit
//! timeouts, per-hop redirect validation, and bounded streaming body collection
//! (`read_body_bounded`).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub use bot_browser::{
    is_desktop_tun_fake_ip_allowed, is_safe_resolved_ip_for_host, is_tun_fake_ip_v4,
    set_desktop_tun_fake_ip_allowed,
};
use reqwest::header::{HeaderMap, LOCATION, USER_AGENT};
use reqwest::redirect::Policy as RedirectPolicy;
use reqwest::{Client, Method, Response, StatusCode};
use url::Url;

use crate::gateway::http_proxy::{
    ProxyRouteCandidate, current_proxy_fingerprint, default_ip_preference, note_proxy_connect_error,
    note_working_route_for_url, order_socket_addrs, resolve_proxy_route_candidates,
    sticky_ip_preference_for_host,
};
use crate::security::policy::{HttpPolicyError, SafeHttpConfig, SafeHttpPolicy, SafeHttpResponse};

const DEFAULT_CONNECT_TIMEOUT_CAP: Duration = Duration::from_secs(15);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const POOL_MAX_IDLE_PER_HOST: usize = 16;
const TCP_KEEPALIVE: Duration = Duration::from_secs(15);
const HTTP2_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
const HTTP2_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CACHED_PROXY_CLIENTS: usize = 16;
const PRE_PROXY_DNS_CHECK_TIMEOUT: Duration = Duration::from_millis(400);

static DEFAULT_POOLED_CLIENT: OnceLock<Result<SafeHttpClient, String>> = OnceLock::new();

/// Custom `reqwest::dns::Resolve` validating every resolved IP via [`is_safe_resolved_ip_for_host`]
/// right before socket connect (closing DNS-rebinding TOCTOU windows while applying IPv4-first TUN
/// address ordering and preserving full connection/TLS/HTTP2 pooling across requests).
#[derive(Debug, Default)]
pub struct SafePublicDnsResolver;

impl reqwest::dns::Resolve for SafePublicDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0u16))
                .await
                .map_err(|err| -> Box<dyn std::error::Error + Send + Sync> { Box::new(err) })?
                .collect();
            if resolved.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("DNS resolution for `{host}` returned no addresses"),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &resolved {
                if !is_safe_resolved_ip_for_host(&host, addr.ip()) {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!(
                            "DNS rebinding / SSRF blocked: `{host}` resolved to non-public IP `{}`",
                            addr.ip()
                        ),
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            let ip_pref = sticky_ip_preference_for_host(&host).unwrap_or_else(default_ip_preference);
            let ordered = order_socket_addrs(resolved, ip_pref);
            let addrs: reqwest::dns::Addrs = Box::new(ordered.into_iter());
            Ok::<reqwest::dns::Addrs, Box<dyn std::error::Error + Send + Sync>>(addrs)
        })
    }
}

/// Streams a `reqwest::Response` body into memory with a strict upper bound (`max_bytes`),
/// aborting immediately before allocating past the cap.
pub async fn read_body_bounded(
    resp: &mut Response,
    max_bytes: usize,
) -> Result<Vec<u8>, HttpPolicyError> {
    if let Some(content_len) = resp.content_length() {
        if content_len > u64::try_from(max_bytes).unwrap_or(u64::MAX) {
            return Err(HttpPolicyError::ResponseTooLarge { max_bytes });
        }
    }
    let initial_cap = resp
        .content_length()
        .map(|n| usize::try_from(n).unwrap_or(usize::MAX).min(max_bytes).min(64 * 1024))
        .unwrap_or(0);
    let mut body = Vec::with_capacity(initial_cap);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| HttpPolicyError::RequestFailed(e.to_string()))?
    {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(HttpPolicyError::ResponseTooLarge { max_bytes });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Shared, connection-pooled SSRF-hardened HTTP client backed by a pooled direct `reqwest::Client`
/// plus a live-refreshed dynamic proxy route client pool (for OS/PAC/SOCKS5/shell proxies).
///
/// Cheap to clone (`Arc`-backed) and safe to share across concurrent tasks.
#[derive(Debug, Clone)]
pub struct SafeHttpClient {
    config: SafeHttpConfig,
    client: Client,
    proxy_clients: Arc<Mutex<(String, HashMap<String, Client>)>>,
}

impl SafeHttpClient {
    fn build_base_builder(
        config: &SafeHttpConfig,
        with_safe_dns: bool,
    ) -> Result<reqwest::ClientBuilder, HttpPolicyError> {
        if config.timeout.is_zero() {
            return Err(HttpPolicyError::ClientBuild(
                "HTTP timeout must be greater than zero".to_string(),
            ));
        }
        let mut default_headers = HeaderMap::new();
        let ua = config.user_agent.parse().map_err(|e| {
            HttpPolicyError::ClientBuild(format!("invalid User-Agent header: {e}"))
        })?;
        default_headers.insert(USER_AGENT, ua);
        let connect_timeout = config.timeout.min(DEFAULT_CONNECT_TIMEOUT_CAP);
        let mut builder = Client::builder()
            .no_proxy()
            .redirect(RedirectPolicy::none())
            .connect_timeout(connect_timeout)
            .timeout(config.timeout)
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .pool_max_idle_per_host(POOL_MAX_IDLE_PER_HOST)
            .tcp_keepalive(TCP_KEEPALIVE)
            .tcp_nodelay(true)
            .http2_keep_alive_interval(HTTP2_KEEPALIVE_INTERVAL)
            .http2_keep_alive_timeout(HTTP2_KEEPALIVE_TIMEOUT)
            .http2_keep_alive_while_idle(true)
            .default_headers(default_headers);
        if with_safe_dns {
            builder = builder.dns_resolver(Arc::new(SafePublicDnsResolver));
        }
        Ok(builder)
    }

    /// Builds a single pooled `reqwest::Client` configured with `SafePublicDnsResolver`,
    /// disabled automatic redirects, connect + request timeouts, and HTTP/2 + TCP keep-alives.
    pub fn new(config: SafeHttpConfig) -> Result<Self, HttpPolicyError> {
        let client = Self::build_base_builder(&config, true)?
            .build()
            .map_err(|e| HttpPolicyError::ClientBuild(e.to_string()))?;
        Ok(Self {
            config,
            client,
            proxy_clients: Arc::new(Mutex::new((String::new(), HashMap::new()))),
        })
    }

    fn proxy_client_for(&self, proxy_url: &str) -> Result<Client, HttpPolicyError> {
        let fp = current_proxy_fingerprint();
        if let Ok(mut guard) = self.proxy_clients.lock() {
            if guard.0 != fp {
                guard.0 = fp.clone();
                guard.1.clear();
            }
            if let Some(existing) = guard.1.get(proxy_url) {
                return Ok(existing.clone());
            }
        }
        let proxy = reqwest::Proxy::all(proxy_url).map_err(|e| {
            HttpPolicyError::ClientBuild(format!("invalid proxy URL `{proxy_url}`: {e}"))
        })?;
        // Proxy connections connect to the user's trusted OS/env proxy socket (often loopback
        // `127.0.0.1` or `localhost`); target URL syntax and local DNS SSRF guards run separately
        // before every hop via `validate_target_url` and `precheck_dns_before_proxy`.
        let built = Self::build_base_builder(&self.config, false)?
            .proxy(proxy)
            .build()
            .map_err(|e| HttpPolicyError::ClientBuild(e.to_string()))?;
        if let Ok(mut guard) = self.proxy_clients.lock() {
            if guard.0 != fp {
                guard.0 = fp;
                guard.1.clear();
            }
            if guard.1.len() >= MAX_CACHED_PROXY_CLIENTS {
                guard.1.clear();
            }
            guard.1.insert(proxy_url.to_string(), built.clone());
        }
        Ok(built)
    }

    /// Returns a process-wide shared pooled [`SafeHttpClient`] using [`SafeHttpConfig::default()`].
    pub fn default_pooled() -> Result<&'static Self, HttpPolicyError> {
        match DEFAULT_POOLED_CLIENT
            .get_or_init(|| Self::new(SafeHttpConfig::default()).map_err(|e| e.to_string()))
        {
            Ok(client) => Ok(client),
            Err(reason) => Err(HttpPolicyError::ClientBuild(reason.clone())),
        }
    }

    pub fn config(&self) -> &SafeHttpConfig {
        &self.config
    }

    pub fn inner_client(&self) -> &Client {
        &self.client
    }

    /// Validates URL syntax and literal-IP public routability before issuing a request.
    pub(crate) fn validate_target_url(raw_url: &str) -> Result<Url, HttpPolicyError> {
        let url = SafeHttpPolicy::validate_url_syntax(raw_url)?;
        let raw_host = url
            .host_str()
            .ok_or_else(|| HttpPolicyError::MissingHostOrPort {
                url: url.to_string(),
            })?;
        let host = raw_host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(raw_host);
        if let Ok(ip) = host.parse::<IpAddr>() {
            SafeHttpPolicy::validate_resolved_ips(host, &[ip])?;
        }
        Ok(url)
    }

    /// Best-effort pre-proxy DNS SSRF check: if local DNS resolves `url`'s host to a non-public
    /// internal/loopback/IMDS IP, refuse immediately before handing the request to a local proxy.
    /// If local DNS fails or times out (e.g. a domain blocked locally that the proxy resolves
    /// remotely via HTTP CONNECT / `socks5h://`), allow proceeding since `validate_target_url`
    /// already verified public domain syntax.
    async fn precheck_dns_before_proxy(url: &Url) -> Result<(), HttpPolicyError> {
        let Some(raw_host) = url.host_str() else {
            return Ok(());
        };
        let host = raw_host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(raw_host);
        if host.parse::<IpAddr>().is_ok() {
            return Ok(());
        }
        let port = url.port_or_known_default().unwrap_or(443);
        let Ok(Ok(addrs)) =
            tokio::time::timeout(PRE_PROXY_DNS_CHECK_TIMEOUT, tokio::net::lookup_host((host, port)))
                .await
        else {
            return Ok(());
        };
        for addr in addrs {
            if !is_safe_resolved_ip_for_host(host, addr.ip()) {
                return Err(HttpPolicyError::NonPublicResolvedIp {
                    host: host.to_string(),
                    ip: addr.ip(),
                });
            }
        }
        Ok(())
    }

    /// Performs an SSRF-safe pooled HTTP GET with per-hop URL/DNS validation on 3xx redirects
    /// and bounded streaming body reading.
    pub async fn get(&self, raw_url: &str) -> Result<SafeHttpResponse, HttpPolicyError> {
        self.send_with_redirects(
            Method::GET,
            raw_url,
            None,
            None,
            self.config.max_redirects,
            self.config.max_response_bytes,
        )
        .await
    }

    /// Performs a single SSRF-safe pooled HTTP request (no redirect following) with optional
    /// headers/body and a bounded streaming response read capped at `max_response_bytes`.
    pub async fn send_once(
        &self,
        method: Method,
        raw_url: &str,
        headers: Option<HeaderMap>,
        body: Option<Vec<u8>>,
        max_response_bytes: usize,
    ) -> Result<SafeHttpResponse, HttpPolicyError> {
        self.send_with_redirects(method, raw_url, headers, body, 0, max_response_bytes)
            .await
    }

    pub(crate) async fn send_hop_across_routes(
        &self,
        method: &Method,
        url: &Url,
        hop_headers: Option<&HeaderMap>,
        payload: Option<&Vec<u8>>,
    ) -> Result<Response, HttpPolicyError> {
        let routes = resolve_proxy_route_candidates(url);
        let multi_route = routes.len() > 1;
        let mut last_err: Option<HttpPolicyError> = None;

        for (idx, route) in routes.iter().enumerate() {
            let has_more = idx + 1 < routes.len();
            let client = match route {
                ProxyRouteCandidate::Direct => self.client.clone(),
                ProxyRouteCandidate::Proxy(proxy_url) => {
                    Self::precheck_dns_before_proxy(url).await?;
                    match self.proxy_client_for(proxy_url) {
                        Ok(c) => c,
                        Err(e) => {
                            note_proxy_connect_error(Some(url));
                            last_err = Some(e);
                            if has_more {
                                continue;
                            }
                            return Err(last_err.unwrap());
                        }
                    }
                }
            };

            let mut req = client.request(method.clone(), url.clone());
            if let Some(hdrs) = hop_headers {
                req = req.headers(hdrs.clone());
            }
            if let Some(body_bytes) = payload {
                req = req.body(body_bytes.clone());
            }

            match req.send().await {
                Ok(resp) => {
                    if multi_route || matches!(route, ProxyRouteCandidate::Proxy(_)) {
                        note_working_route_for_url(url, route);
                    }
                    return Ok(resp);
                }
                Err(err) => {
                    let mapped = map_reqwest_send_error(url, err);
                    let is_ssrf = matches!(
                        &mapped,
                        HttpPolicyError::NonPublicResolvedIp { .. }
                            | HttpPolicyError::UrlNotPublic { .. }
                    ) || mapped.to_string().contains("SSRF blocked");
                    if is_ssrf {
                        return Err(mapped);
                    }
                    if matches!(route, ProxyRouteCandidate::Proxy(_)) {
                        note_proxy_connect_error(Some(url));
                    }
                    last_err = Some(mapped);
                    if !has_more {
                        break;
                    }
                }
            }
        }

        Err(last_err.unwrap_or_else(|| {
            HttpPolicyError::RequestFailed(format!("all outbound routes failed for `{url}`"))
        }))
    }

    /// Performs an SSRF-safe pooled HTTP request following up to `max_redirects` safe hops,
    /// using live OS/PAC/SOCKS5/shell proxy route failover on desktop hosts and direct
    /// `SafePublicDnsResolver` connections on servers.
    pub async fn send_with_redirects(
        &self,
        method: Method,
        raw_url: &str,
        headers: Option<HeaderMap>,
        body: Option<Vec<u8>>,
        max_redirects: usize,
        max_response_bytes: usize,
    ) -> Result<SafeHttpResponse, HttpPolicyError> {
        let mut current_url = raw_url.trim().to_string();
        let mut current_method = method;
        let mut current_body = body;
        let mut redirects_followed = 0usize;

        loop {
            let url = Self::validate_target_url(&current_url)?;
            let hop_headers = headers.as_ref().map(|hdrs| {
                if redirects_followed == 0 {
                    hdrs.clone()
                } else {
                    filter_redirect_headers(hdrs, current_body.is_some())
                }
            });

            let mut resp = self
                .send_hop_across_routes(
                    &current_method,
                    &url,
                    hop_headers.as_ref(),
                    current_body.as_ref(),
                )
                .await?;

            let status = resp.status();
            if is_redirect_status(status) && max_redirects > 0 {
                if redirects_followed >= max_redirects {
                    return Err(HttpPolicyError::TooManyRedirects { max_redirects });
                }
                let location = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or(HttpPolicyError::InvalidRedirectLocation {
                        status: status.as_u16(),
                    })?;
                let next_url = SafeHttpPolicy::resolve_and_validate_redirect(&url, location)?;
                let (next_method, drop_body) =
                    apply_redirect_method_transition(status, &current_method);
                current_method = next_method;
                if drop_body {
                    current_body = None;
                }
                current_url = next_url.into();
                redirects_followed += 1;
                continue;
            }

            let resp_headers = resp.headers().clone();
            let resp_body = read_body_bounded(&mut resp, max_response_bytes).await?;

            return Ok(SafeHttpResponse {
                final_url: url,
                status,
                headers: resp_headers,
                body: resp_body,
                redirects_followed,
            });
        }
    }
}

pub(crate) fn filter_redirect_headers(hdrs: &HeaderMap, has_body: bool) -> HeaderMap {
    let mut filtered = HeaderMap::new();
    for (k, v) in hdrs {
        let lower = k.as_str();
        if lower.eq_ignore_ascii_case("authorization")
            || lower.eq_ignore_ascii_case("cookie")
            || lower.eq_ignore_ascii_case("proxy-authorization")
            || lower.eq_ignore_ascii_case("host")
            || lower.eq_ignore_ascii_case("x-api-key")
            || lower.eq_ignore_ascii_case("x-auth-token")
        {
            continue;
        }
        if !has_body
            && (lower.eq_ignore_ascii_case("content-length")
                || lower.eq_ignore_ascii_case("content-type"))
        {
            continue;
        }
        filtered.append(k, v.clone());
    }
    filtered
}

pub(crate) fn apply_redirect_method_transition(status: StatusCode, current: &Method) -> (Method, bool) {
    match status {
        StatusCode::SEE_OTHER if *current != Method::GET && *current != Method::HEAD => {
            (Method::GET, true)
        }
        StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND if *current == Method::POST => {
            (Method::GET, true)
        }
        _ => (current.clone(), false),
    }
}

fn map_reqwest_send_error(url: &Url, err: reqwest::Error) -> HttpPolicyError {
    let msg = err.to_string();
    if msg.contains("DNS rebinding / SSRF blocked") {
        let host = url.host_str().unwrap_or_default().to_string();
        // Surface SSRF block deterministically without losing diagnostic context.
        return HttpPolicyError::RequestFailed(format!("SSRF blocked for `{host}`: {msg}"));
    }
    HttpPolicyError::RequestFailed(msg)
}

pub(crate) fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn safe_http_client_blocks_loopback_and_private_targets_before_connecting() {
        let client = SafeHttpClient::new(SafeHttpConfig::default()).expect("build pooled client");
        for blocked in [
            "http://127.0.0.1:9/health",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/internal",
            "http://localhost:8080/",
        ] {
            let err = client
                .get(blocked)
                .await
                .expect_err("non-public URL must be rejected");
            assert!(matches!(err, HttpPolicyError::UrlNotPublic { .. }));
        }
    }

    #[test]
    fn default_pooled_singleton_reuses_same_instance() {
        let a = SafeHttpClient::default_pooled().expect("first pooled");
        let b = SafeHttpClient::default_pooled().expect("second pooled");
        assert!(std::ptr::eq(a, b));
    }

    #[test]
    fn rejects_zero_timeout_and_invalid_user_agent_and_strips_redirect_secrets() {
        let zero_cfg = SafeHttpConfig {
            timeout: Duration::ZERO,
            ..Default::default()
        };
        assert!(matches!(
            SafeHttpClient::new(zero_cfg),
            Err(HttpPolicyError::ClientBuild(_))
        ));

        let bad_ua = SafeHttpConfig {
            user_agent: "Bad\r\nX-Injected: 1".to_string(),
            ..Default::default()
        };
        assert!(matches!(
            SafeHttpClient::new(bad_ua),
            Err(HttpPolicyError::ClientBuild(_))
        ));

        let mut hdrs = HeaderMap::new();
        hdrs.insert("authorization", "Bearer secret".parse().unwrap());
        hdrs.insert("cookie", "sid=secret".parse().unwrap());
        hdrs.insert("x-api-key", "sk-secret".parse().unwrap());
        hdrs.insert("host", "old.example.com".parse().unwrap());
        hdrs.insert("content-type", "application/json".parse().unwrap());
        hdrs.insert("x-trace-id", "trace-123".parse().unwrap());

        let filtered = filter_redirect_headers(&hdrs, false);
        assert!(!filtered.contains_key("authorization"));
        assert!(!filtered.contains_key("cookie"));
        assert!(!filtered.contains_key("x-api-key"));
        assert!(!filtered.contains_key("host"));
        assert!(!filtered.contains_key("content-type"));
        assert_eq!(filtered.get("x-trace-id").unwrap(), "trace-123");

        assert_eq!(
            apply_redirect_method_transition(StatusCode::FOUND, &Method::POST),
            (Method::GET, true)
        );
        assert_eq!(
            apply_redirect_method_transition(StatusCode::TEMPORARY_REDIRECT, &Method::POST),
            (Method::POST, false)
        );
    }

    #[test]
    fn desktop_tun_fake_ip_opt_in_is_strictly_scoped_to_public_domains() {
        use std::net::{Ipv4Addr, Ipv6Addr};

        struct ResetGuard(bool);
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                set_desktop_tun_fake_ip_allowed(self.0);
            }
        }
        let _guard = ResetGuard(is_desktop_tun_fake_ip_allowed());

        let fake_ip = IpAddr::V4(Ipv4Addr::new(198, 18, 0, 42));
        let fake_ip_hi = IpAddr::V4(Ipv4Addr::new(198, 19, 255, 1));
        let public_ip = IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1));

        // Server default (`false`): Fake-IP is rejected even for public domains.
        set_desktop_tun_fake_ip_allowed(false);
        assert!(is_safe_resolved_ip_for_host("zh.wikisource.org", public_ip));
        assert!(!is_safe_resolved_ip_for_host("zh.wikisource.org", fake_ip));
        assert!(!is_safe_resolved_ip_for_host("zh.wikisource.org", fake_ip_hi));

        // Desktop opt-in (`true`): Fake-IP tolerated strictly for validated multi-label public domains.
        set_desktop_tun_fake_ip_allowed(true);
        assert!(is_safe_resolved_ip_for_host("zh.wikisource.org", fake_ip));
        assert!(is_safe_resolved_ip_for_host("raw.githubusercontent.com", fake_ip_hi));

        // Literal IP, localhost, .local, .internal MUST remain rejected even when opt-in is enabled.
        for bad_host in ["198.18.0.42", "localhost", "printer.local", "metadata.google.internal"] {
            assert!(
                !is_safe_resolved_ip_for_host(bad_host, fake_ip),
                "Fake-IP must never be accepted for host '{bad_host}'"
            );
        }

        // Loopback, RFC 1918, CGNAT, IMDS, and ULA MUST ALWAYS remain rejected for every host.
        for private_ip in [
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6("fd00:ec2::254".parse().unwrap()),
        ] {
            assert!(
                !is_safe_resolved_ip_for_host("zh.wikisource.org", private_ip),
                "non-public IP '{private_ip}' must always be blocked"
            );
        }

        // Literal Fake-IP URLs remain statically blocked by validate_target_url.
        assert!(matches!(
            SafeHttpClient::validate_target_url("http://198.18.0.42/test"),
            Err(HttpPolicyError::UrlNotPublic { .. })
        ));
    }

    #[test]
    fn proxy_client_pool_caches_and_validates_proxy_urls() {
        let client = SafeHttpClient::new(SafeHttpConfig::default()).expect("build client");
        let _c1 = client
            .proxy_client_for("http://127.0.0.1:7890")
            .expect("valid http proxy");
        let _c2 = client
            .proxy_client_for("socks5h://127.0.0.1:7891")
            .expect("valid socks5h proxy");
        assert_eq!(client.proxy_clients.lock().unwrap().1.len(), 2);
    }
}
