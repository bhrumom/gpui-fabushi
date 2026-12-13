//! Dedicated streaming-to-file SSRF-hardened HTTP download support for `SafeHttpClient`.
//!
//! Separated from `http_client.rs` to keep every file under `crates/fabushi_harness/src/`
//! well below the 800-line governance ceiling (Guardrail H1).

use std::future::Future;
use std::io::Write;
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::header::{HeaderMap, LOCATION};
use reqwest::{Method, Response, StatusCode};
use sha2::{Digest, Sha256};
use url::Url;

use crate::security::http_client::{
    SafeHttpClient, apply_redirect_method_transition, filter_redirect_headers, is_redirect_status,
};
use crate::security::policy::{HttpPolicyError, SafeHttpConfig, SafeHttpPolicy};

/// Default transfer timeout for large browser file downloads (180 seconds).
pub const DEFAULT_DOWNLOAD_HTTP_TIMEOUT_SECS: u64 = 180;

static DOWNLOAD_POOLED_CLIENT: OnceLock<Result<SafeHttpClient, String>> = OnceLock::new();

/// Result returned by [`SafeHttpClient::download_to_file_with_redirects`].
#[derive(Debug, Clone)]
pub struct SafeDownloadFileResult {
    pub final_url: Url,
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub size_bytes: u64,
    pub sha256: String,
    pub redirects_followed: usize,
}

/// Streams a `reqwest::Response` body directly into `writer` while computing SHA-256 and enforcing
/// a strict upper bound (`max_bytes`) without buffering the full payload in RAM.
pub async fn stream_response_to_writer_bounded<W: Write>(
    resp: &mut Response,
    writer: &mut W,
    max_bytes: u64,
) -> Result<(u64, String), HttpPolicyError> {
    if let Some(content_len) = resp.content_length() {
        if content_len > max_bytes {
            return Err(HttpPolicyError::ResponseTooLarge {
                max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
            });
        }
    }
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| HttpPolicyError::RequestFailed(e.to_string()))?
    {
        let next = written.saturating_add(chunk.len() as u64);
        if next > max_bytes {
            return Err(HttpPolicyError::ResponseTooLarge {
                max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
            });
        }
        writer
            .write_all(&chunk)
            .map_err(|e| HttpPolicyError::RequestFailed(format!("failed writing download chunk: {e}")))?;
        hasher.update(&chunk);
        written = next;
    }
    writer
        .flush()
        .map_err(|e| HttpPolicyError::RequestFailed(format!("failed flushing download file: {e}")))?;
    Ok((written, hex::encode(hasher.finalize())))
}

impl SafeHttpClient {
    /// Returns a process-wide shared pooled [`SafeHttpClient`] tuned for large file downloads
    /// (`timeout = 180s`, connect timeout capped safely, SSRF/DNS rebinding protection intact).
    pub fn download_pooled() -> Result<&'static Self, HttpPolicyError> {
        match DOWNLOAD_POOLED_CLIENT.get_or_init(|| {
            let cfg = SafeHttpConfig {
                timeout: Duration::from_secs(DEFAULT_DOWNLOAD_HTTP_TIMEOUT_SECS),
                ..SafeHttpConfig::default()
            };
            Self::new(cfg).map_err(|e| e.to_string())
        }) {
            Ok(client) => Ok(client),
            Err(reason) => Err(HttpPolicyError::ClientBuild(reason.clone())),
        }
    }

    /// Performs an SSRF-safe GET download following up to `max_redirects` validated hops, invoking
    /// `on_hop(&url, redirects_followed)` **before** issuing each hop (including cross-origin
    /// redirects BEFORE streaming response bytes), and streaming the body directly into `writer`
    /// up to `max_bytes` while computing its SHA-256 digest.
    pub async fn download_to_file_with_redirects<W, F, Fut>(
        &self,
        raw_url: &str,
        headers: Option<HeaderMap>,
        max_redirects: usize,
        max_bytes: u64,
        writer: &mut W,
        mut on_hop: F,
    ) -> Result<SafeDownloadFileResult, HttpPolicyError>
    where
        W: Write,
        F: FnMut(Url, usize) -> Fut,
        Fut: Future<Output = Result<(), HttpPolicyError>>,
    {
        let mut current_url = raw_url.trim().to_string();
        let mut current_method = Method::GET;
        let mut redirects_followed = 0usize;

        loop {
            let url = Self::validate_target_url(&current_url)?;
            on_hop(url.clone(), redirects_followed).await?;

            let hop_headers = headers.as_ref().map(|hdrs| {
                if redirects_followed == 0 {
                    hdrs.clone()
                } else {
                    filter_redirect_headers(hdrs, false)
                }
            });

            let mut resp = self
                .send_hop_across_routes(&current_method, &url, hop_headers.as_ref(), None)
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
                let (next_method, _) = apply_redirect_method_transition(status, &current_method);
                current_method = next_method;
                current_url = next_url.into();
                redirects_followed += 1;
                continue;
            }

            let resp_headers = resp.headers().clone();
            if !status.is_success() {
                return Ok(SafeDownloadFileResult {
                    final_url: url,
                    status,
                    headers: resp_headers,
                    size_bytes: 0,
                    sha256: String::new(),
                    redirects_followed,
                });
            }

            let (size_bytes, sha256) =
                stream_response_to_writer_bounded(&mut resp, writer, max_bytes).await?;

            return Ok(SafeDownloadFileResult {
                final_url: url,
                status,
                headers: resp_headers,
                size_bytes,
                sha256,
                redirects_followed,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_pooled_uses_180s_transfer_timeout() {
        let client = SafeHttpClient::download_pooled().expect("download pooled client");
        assert_eq!(
            client.config().timeout,
            Duration::from_secs(DEFAULT_DOWNLOAD_HTTP_TIMEOUT_SECS)
        );
        let second = SafeHttpClient::download_pooled().expect("singleton reuse");
        assert!(std::ptr::eq(client, second));
    }

    #[tokio::test]
    async fn download_to_file_blocks_private_and_imds_urls_before_connecting() {
        let client = SafeHttpClient::download_pooled().expect("download client");
        for blocked in [
            "http://127.0.0.1:9/video.mp4",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.2/archive.zip",
            "http://localhost:3000/file.zip",
        ] {
            let mut sink = Vec::new();
            let err = client
                .download_to_file_with_redirects(
                    blocked,
                    None,
                    5,
                    256 * 1024 * 1024,
                    &mut sink,
                    |_, _| async { Ok(()) },
                )
                .await
                .expect_err("non-public download URL must be blocked");
            assert!(matches!(err, HttpPolicyError::UrlNotPublic { .. }));
            assert!(sink.is_empty());
        }
    }

    #[tokio::test]
    async fn download_to_file_aborts_when_on_hop_policy_rejects() {
        let client = SafeHttpClient::download_pooled().expect("download client");
        let mut sink = Vec::new();
        let err = client
            .download_to_file_with_redirects(
                "https://example.com/archive.zip",
                None,
                5,
                1024 * 1024,
                &mut sink,
                |url, _| {
                    let u = url.to_string();
                    async move {
                        Err(HttpPolicyError::RequestFailed(format!(
                            "denied by policy: {u}"
                        )))
                    }
                },
            )
            .await
            .expect_err("on_hop denial must abort before network I/O");
        assert!(err.to_string().contains("denied by policy"));
        assert!(sink.is_empty());
    }
}
