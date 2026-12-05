//! Pooled SSRF-hardened HTTP client (`SafeHttpClient`) with connect-time DNS validation,
//! connection/TLS/HTTP2 reuse, explicit timeouts, per-hop redirect validation, and bounded
//! streaming body collection (`read_body_bounded`).

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use reqwest::header::{HeaderMap, LOCATION, USER_AGENT};
use reqwest::redirect::Policy as RedirectPolicy;
use reqwest::{Client, Method, Response, StatusCode};
use url::Url;

use crate::security::policy::{HttpPolicyError, SafeHttpConfig, SafeHttpPolicy, SafeHttpResponse};

const DEFAULT_CONNECT_TIMEOUT_CAP: Duration = Duration::from_secs(10);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const POOL_MAX_IDLE_PER_HOST: usize = 16;
const TCP_KEEPALIVE: Duration = Duration::from_secs(15);
const HTTP2_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
const HTTP2_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(10);

static DEFAULT_POOLED_CLIENT: OnceLock<Result<SafeHttpClient, String>> = OnceLock::new();

/// Custom `reqwest::dns::Resolve` validating every resolved IP via `browser_policy::is_public_ip`
/// right before socket connect, closing DNS-rebinding TOCTOU windows while preserving full
/// connection/TLS/HTTP2 pooling across requests.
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
                if !browser_policy::is_public_ip(addr.ip()) {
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
            let addrs: reqwest::dns::Addrs = Box::new(resolved.into_iter());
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
        if content_len > max_bytes as u64 {
            return Err(HttpPolicyError::ResponseTooLarge { max_bytes });
        }
    }
    let initial_cap = resp
        .content_length()
        .map(|n| (n as usize).min(max_bytes).min(64 * 1024))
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

/// Shared, connection-pooled SSRF-hardened HTTP client backed by a single `reqwest::Client`.
///
/// Cheap to clone (`Arc`-backed inside `reqwest::Client`) and safe to share across concurrent tasks.
#[derive(Debug, Clone)]
pub struct SafeHttpClient {
    config: SafeHttpConfig,
    client: Client,
}

impl SafeHttpClient {
    /// Builds a single pooled `reqwest::Client` configured with `SafePublicDnsResolver`,
    /// disabled automatic redirects, connect + request timeouts, and HTTP/2 + TCP keep-alives.
    pub fn new(config: SafeHttpConfig) -> Result<Self, HttpPolicyError> {
        let mut default_headers = HeaderMap::new();
        if let Ok(ua) = config.user_agent.parse() {
            default_headers.insert(USER_AGENT, ua);
        }
        let connect_timeout = config.timeout.min(DEFAULT_CONNECT_TIMEOUT_CAP);
        let client = Client::builder()
            .redirect(RedirectPolicy::none())
            .dns_resolver(Arc::new(SafePublicDnsResolver))
            .connect_timeout(connect_timeout)
            .timeout(config.timeout)
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .pool_max_idle_per_host(POOL_MAX_IDLE_PER_HOST)
            .tcp_keepalive(TCP_KEEPALIVE)
            .tcp_nodelay(true)
            .http2_keep_alive_interval(HTTP2_KEEPALIVE_INTERVAL)
            .http2_keep_alive_timeout(HTTP2_KEEPALIVE_TIMEOUT)
            .http2_keep_alive_while_idle(true)
            .default_headers(default_headers)
            .build()
            .map_err(|e| HttpPolicyError::ClientBuild(e.to_string()))?;
        Ok(Self { config, client })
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
    fn validate_target_url(raw_url: &str) -> Result<Url, HttpPolicyError> {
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

    /// Performs an SSRF-safe pooled HTTP request following up to `max_redirects` safe hops.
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
            let mut req = self.client.request(current_method.clone(), url.clone());
            if let Some(ref hdrs) = headers {
                if redirects_followed == 0 {
                    req = req.headers(hdrs.clone());
                } else {
                    // Strip sensitive auth/cookie headers on cross-hop redirects.
                    for (k, v) in hdrs {
                        let lower = k.as_str();
                        if lower.eq_ignore_ascii_case("authorization")
                            || lower.eq_ignore_ascii_case("cookie")
                            || lower.eq_ignore_ascii_case("proxy-authorization")
                        {
                            continue;
                        }
                        req = req.header(k, v);
                    }
                }
            }
            if let Some(ref payload) = current_body {
                req = req.body(payload.clone());
            }

            let mut resp = req
                .send()
                .await
                .map_err(|e| map_reqwest_send_error(&url, e))?;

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
                if status == StatusCode::SEE_OTHER {
                    current_method = Method::GET;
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

fn map_reqwest_send_error(url: &Url, err: reqwest::Error) -> HttpPolicyError {
    let msg = err.to_string();
    if msg.contains("DNS rebinding / SSRF blocked") {
        let host = url.host_str().unwrap_or_default().to_string();
        // Surface SSRF block deterministically without losing diagnostic context.
        return HttpPolicyError::RequestFailed(format!("SSRF blocked for `{host}`: {msg}"));
    }
    HttpPolicyError::RequestFailed(msg)
}

fn is_redirect_status(status: StatusCode) -> bool {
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
}
